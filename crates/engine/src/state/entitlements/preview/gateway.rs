//! One node-wide authority. Only the approved resolver and authentication
//! policy turn over on metadata publication.
use super::super::release::operator_grants::{
    Frontend,
    runtime::{Attempt, OperatorGrants},
};
use super::{
    Generation, Journal, Operation, Reason, Refused, Request, Stop,
    operator::{self, Operator, Session, Verifier},
};
use crate::{issuer_lookup::IssuerLookup, write_journal::access::preview::Early};
use axum::{
    body::to_bytes,
    extract::Request as HttpRequest,
    http::{Method, StatusCode, header},
    response::{IntoResponse as _, Response},
};
use futures_util::future::BoxFuture;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{Semaphore, watch},
    time::{Duration, Instant, timeout_at},
};

pub(super) const MAX_BYTES: usize = 65_536;
const WORK: Duration = Duration::from_secs(5);
pub(super) type Read = Box<dyn FnOnce() -> BoxFuture<'static, Result<Vec<u8>, Stop>> + Send>;
pub(super) type Plan = (Vec<String>, Result<Read, Stop>);
pub(super) type Planner = fn(&Generation, &Selection, Session, Session) -> Plan;

#[cfg(feature = "private-preview")]
#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ReadOnly {
    pub release_digest: String,
    pub models: std::collections::BTreeSet<String>,
}

struct Published {
    generation: Generation,
    verifier: Verifier,
}

pub(super) enum Selection {
    Missing(Operation),
    #[cfg(feature = "private-preview")]
    Tools {
        modern: bool,
    },
    #[cfg(feature = "private-preview")]
    Query {
        query: String,
        approval: Option<Arc<ReadOnly>>,
    },
}

impl Selection {
    pub(super) fn operation(&self) -> Operation {
        match self {
            Self::Missing(operation) => *operation,
            #[cfg(feature = "private-preview")]
            Self::Tools { .. } => Operation::McpToolsList,
            #[cfg(feature = "private-preview")]
            Self::Query { .. } => Operation::GraphqlQuery,
        }
    }
    fn parse(
        gateway: &Gateway,
        operation: Operation,
        headers: &axum::http::HeaderMap,
        input: &serde_json::Value,
    ) -> Result<Self, Refused> {
        let count = input.as_object().ok_or(Refused)?.len();
        // Keep G4's target-only diagnostic. It always ends in a protected denial.
        if count == 1 {
            return Ok(Self::Missing(operation));
        }
        #[cfg(feature = "private-preview")]
        if count == 2 && matches!(operation, Operation::GraphqlQuery) {
            let query = input["query"].as_str().ok_or(Refused)?.to_owned();
            return Ok(Self::Query {
                query,
                approval: gateway.read_only.clone(),
            });
        }
        #[cfg(feature = "private-preview")]
        if count == 2
            && matches!(operation, Operation::McpToolsList)
            && input["method"] == "tools/list"
        {
            let single = |name: &'static str| {
                let mut entries = headers.get_all(name).iter();
                let value = entries
                    .next()
                    .map(|v| v.to_str())
                    .transpose()
                    .map_err(|_| Refused)?;
                if entries.next().is_some() {
                    return Err(Refused);
                }
                Ok(value)
            };
            let method = single("mcp-method")?;
            let modern = match (single("mcp-protocol-version")?, method) {
                (Some("2026-07-28"), Some("tools/list")) => true,
                (Some("2025-11-25"), None | Some("tools/list")) | (None, None) => false,
                _ => return Err(Refused),
            };
            if !headers.contains_key("mcp-name") {
                return Ok(Self::Tools { modern });
            }
        }
        #[cfg(not(feature = "private-preview"))]
        let _ = (gateway, headers);
        Err(Refused)
    }
}

#[cfg(not(feature = "private-preview"))]
pub(super) fn plan(_: &Generation, _: &Selection, _: Session, _: Session) -> Plan {
    (vec![], Err(Stop::Denied(Reason::Policy)))
}
#[cfg(feature = "private-preview")]
pub(super) use super::read::plan;

struct Authenticated {
    selection: Selection,
    operator: Operator,
    target: String,
    certificate: [u8; 32],
}

// Cover disconnect, deadline and publication changes from admission until
// G3 takes ownership. Normal refusals still await the writer explicitly.
struct Pending<'a>(Option<&'a Journal>);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(journal) = self.0.take() {
            use futures_util::FutureExt as _;
            // The first poll charges the node budget and submits synchronously.
            // A cancelled request cannot wait for the acknowledgement.
            let _ = journal.refuse(Early::Policy, None, None).now_or_never();
        }
    }
}

pub(super) struct Gateway {
    slots: Semaphore,
    /// The last ten admitted starts across both paths and all generations.
    starts: Mutex<VecDeque<Instant>>,
    current: watch::Sender<Option<Arc<Published>>>,
    pub grants: Mutex<OperatorGrants>,
    lookup: IssuerLookup,
    journal: Journal,
    /// Exact leaf digest to operator subject, bounded by the 64 KiB deployment file.
    certificates: BTreeMap<[u8; 32], String>,
    client: reqwest::Client,
    #[cfg(feature = "private-preview")]
    read_only: Option<Arc<ReadOnly>>,
}

pub(super) fn digest(hex: &str) -> Result<[u8; 32], Refused> {
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(Refused);
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| Refused)?;
    }
    Ok(bytes)
}

impl Gateway {
    pub fn new(
        generation: Generation,
        lookup: IssuerLookup,
        journal: Journal,
        grants: OperatorGrants,
        certificates: BTreeMap<[u8; 32], String>,
        #[cfg(feature = "private-preview")] read_only: Option<ReadOnly>,
    ) -> Result<Self, Refused> {
        let gateway = Self {
            slots: Semaphore::new(2),
            starts: Mutex::new(VecDeque::with_capacity(10)),
            current: watch::Sender::new(None),
            lookup,
            journal,
            grants: Mutex::new(grants),
            certificates,
            #[cfg(feature = "private-preview")]
            read_only: read_only.map(Arc::new),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| Refused)?,
        };
        gateway.publish(generation)?;
        Ok(gateway)
    }

    fn verifier(&self, generation: &Generation) -> Result<Verifier, Refused> {
        let issuer = generation.auth.entitlement_issuer().map_err(|_| Refused)?;
        let resource = self
            .lookup
            .resource_for(&issuer, generation.api.as_ref())
            .ok_or(Refused)?;
        Verifier::new(&generation.auth, resource)
    }

    pub fn publish(&self, generation: Generation) -> Result<(), Refused> {
        let verifier = self.verifier(&generation)?;
        self.current.send_replace(Some(Arc::new(Published {
            generation,
            verifier,
        })));
        Ok(())
    }

    pub fn retire(&self) {
        if let Some(old) = self.current.send_replace(None) {
            old.generation.auth.retire_entitlements();
            old.generation.target.retire();
        }
    }

    pub async fn handle(
        &self,
        certificate: [u8; 32],
        request: HttpRequest,
        plan: Planner,
    ) -> Response {
        let deadline = Instant::now() + WORK;
        let result = timeout_at(
            deadline,
            self.authorize(certificate, request, deadline, plan),
        )
        .await;
        let mut response = match result {
            Ok(Ok(response)) => response,
            Ok(Err(status)) => status.into_response(),
            Err(_) => StatusCode::FORBIDDEN.into_response(),
        };
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("private, no-store"),
        );
        response
    }

    async fn authenticate(
        &self,
        published: &Published,
        certificate: [u8; 32],
        request: HttpRequest,
    ) -> Result<Authenticated, Refused> {
        let (parts, body) = request.into_parts();
        let operation = match parts.uri.path() {
            "/graphql" => Operation::GraphqlQuery,
            "/mcp" => Operation::McpToolsList,
            _ => return Err(Refused),
        };
        if parts.method != Method::POST
            || parts.uri.query().is_some()
            || parts.headers.contains_key(header::ORIGIN)
            || parts.headers.keys().any(|key| {
                key.as_str().starts_with("x-mokeql-")
                    || key.as_str().starts_with("x-forwarded-")
                    || key == "forwarded"
            })
        {
            return Err(Refused);
        }
        let mut authorization = parts.headers.get_all(header::AUTHORIZATION).iter();
        let token = authorization
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(Refused)?;
        if authorization.next().is_some() {
            return Err(Refused);
        }
        let expected = self.certificates.get(&certificate).ok_or(Refused)?;
        let operator = published.verifier.verify(&self.client, token).await?;
        if operator.principal.subject() != expected
            || !self.lookup.permits(&operator.role, &operator.scope)
            || !operator::frontend_allows(
                &published.generation.auth,
                operation,
                &operator.role,
                &operator.scope,
            )
        {
            return Err(Refused);
        }
        let bytes = to_bytes(body, MAX_BYTES).await.map_err(|_| Refused)?;
        let input = mokeql_metadata::entitlements::source_json(&bytes).ok_or(Refused)?;
        let target = input["target"].as_str().ok_or(Refused)?;
        let selection = Selection::parse(self, operation, &parts.headers, &input)?;
        operator.check_time()?;
        Ok(Authenticated {
            selection,
            operator,
            target: target.to_owned(),
            certificate,
        })
    }

    fn admit(&self) -> bool {
        let Ok(mut starts) = self.starts.lock() else {
            return false;
        };
        let now = Instant::now();
        if starts.len() == 10 {
            if now.duration_since(starts[0]) < Duration::from_secs(60) {
                return false;
            }
            starts.pop_front();
        }
        starts.push_back(now);
        true
    }

    async fn authorize(
        &self,
        certificate: [u8; 32],
        request: HttpRequest,
        deadline: Instant,
        plan: Planner,
    ) -> Result<Response, StatusCode> {
        let deny = StatusCode::FORBIDDEN;
        let Ok(_permit) = self.slots.try_acquire() else {
            let _ = self.journal.refuse(Early::Throttled, None, None).await;
            return Err(StatusCode::TOO_MANY_REQUESTS);
        };
        let version = self.current.subscribe();
        let Some(published) = version.borrow().clone() else {
            let _ = self.journal.refuse(Early::Policy, None, None).await;
            return Err(deny);
        };
        let mut pending = Pending(Some(&self.journal));
        let Ok(input) = self.authenticate(&published, certificate, request).await else {
            pending.0 = None;
            let _ = self.journal.refuse(Early::Policy, None, None).await;
            return Err(deny);
        };
        let operator = &input.operator;
        let target = &input.target;
        let frontend = match input.selection.operation() {
            Operation::GraphqlQuery => Frontend::Graphql,
            Operation::McpToolsList => Frontend::Mcp,
        };
        let grant = self
            .grants
            .try_lock()
            .ok()
            .and_then(|grants| grants.begin(&operator.principal, frontend, target).ok());
        let Some(grant) = grant else {
            pending.0 = None;
            let _ = self
                .journal
                .refuse(
                    Early::MissingGrant,
                    Some((&operator.principal, &operator.role.0)),
                    Some(target),
                )
                .await;
            return Err(deny);
        };
        if !self.admit() {
            pending.0 = None;
            let _ = self
                .journal
                .refuse(
                    Early::Throttled,
                    Some((&operator.principal, &operator.role.0)),
                    Some(target),
                )
                .await;
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let fence = Fence {
            version: &version,
            input: &input,
            deadline,
        };
        let mut changed = version.clone();
        let bytes = tokio::select! {
            biased;
            _ = changed.changed() => return Err(deny),
            () = grant.cancelled() => return Err(deny),
            result = self.run(&published.generation, &fence, &grant, pending, plan) => result.map_err(|_| deny)?,
        };
        grant
            .release(|| {
                fence.handoff(|| {
                    ([(header::CONTENT_TYPE, "application/json")], bytes).into_response()
                })
            })
            .map_err(|_| deny)?
            .map_err(|_| deny)
    }

    async fn run(
        &self,
        generation: &Generation,
        fence: &Fence<'_>,
        grant: &Attempt,
        mut pending: Pending<'_>,
        plan: Planner,
    ) -> Result<Vec<u8>, Refused> {
        let operator = &fence.input.operator;
        let operation = fence.input.selection.operation();
        let target = fence.input.target.as_str();
        let evidence = grant.evidence();
        let request = Request {
            operator: &operator.principal,
            role: &operator.role.0,
            target,
            operation,
            certificate_sha256: fence.input.certificate,
            deadline: fence.deadline,
            grant_id: &evidence.id,
            grant_digest: digest(&evidence.digest)?,
            expires_at_ms: evidence.expires_at_ms,
            ticket: &evidence.ticket,
            metadata_version: generation.target.generation,
            release_digest: digest(generation.digest())?,
        };
        pending.0 = None;
        generation
            .target
            .run(
                &self.journal,
                request,
                || async {
                    let issuer = || Stop::Denied(Reason::Issuer);
                    let verify = |name| {
                        self.lookup
                            .verify_timed(name, &evidence.tenant, fence.deadline)
                    };
                    let failure = |reason| {
                        move |error| {
                            if error == super::super::Denied::Timeout {
                                Stop::Timeout
                            } else {
                                Stop::Denied(reason)
                            }
                        }
                    };
                    let own = verify(operator.principal.subject())
                        .await
                        .map_err(failure(Reason::Issuer))?;
                    let other = verify(target).await.map_err(failure(Reason::Issuer))?;
                    for identity in [&own, &other] {
                        if !operator::frontend_allows(
                            &generation.auth,
                            operation,
                            &identity.role,
                            &identity.scopes.join(" "),
                        ) {
                            return Err(issuer());
                        }
                    }
                    let session = operator
                        .session(&generation.auth, &own)
                        .await
                        .map_err(failure(Reason::Operator))?;
                    Ok((own, other, session))
                },
                |session, identity, values| {
                    let (models, read) = plan(
                        generation,
                        &fence.input.selection,
                        session,
                        operator::target_session(identity, values),
                    );
                    (
                        models,
                        read.map(|read| {
                            move || async move {
                                let future = grant
                                    .dispatch(|| fence.handoff(read))
                                    .map_err(|_| Stop::Denied(Reason::Policy))?
                                    .map_err(|_| Stop::Denied(Reason::Reload))?;
                                let bytes = future.await?;
                                if bytes.len() > MAX_BYTES {
                                    return Err(Stop::Denied(Reason::TooLarge));
                                }
                                Ok(bytes)
                            }
                        }),
                    )
                },
            )
            .await
    }
}

// Hold both publication read locks through the synchronous handoff only.
// Never advance the receiver: reapproving identical bytes also fences old work.
struct Fence<'a> {
    version: &'a watch::Receiver<Option<Arc<Published>>>,
    input: &'a Authenticated,
    deadline: Instant,
}

impl Fence<'_> {
    fn handoff<T>(&self, send: impl FnOnce() -> T) -> Result<T, Refused> {
        let current = self.version.borrow();
        if current.has_changed() || current.is_none() {
            return Err(Refused);
        }
        self.input.operator.check_time()?;
        if Instant::now() >= self.deadline {
            return Err(Refused);
        }
        Ok(send())
    }
}
