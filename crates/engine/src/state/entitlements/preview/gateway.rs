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
type Read = Box<dyn FnOnce() -> BoxFuture<'static, Result<Vec<u8>, Stop>> + Send>;
pub(super) type Plan = (Vec<String>, Result<Read, Stop>);
pub(super) type Planner = fn(Operation, Session, Session) -> Plan;

/// G5 must prove the intersection before returning a deferred read.
pub(super) fn unavailable(_: Operation, _: Session, _: Session) -> Plan {
    (vec![], Err(Stop::Denied(Reason::Policy)))
}

struct Authenticated {
    operator: Operator,
    operation: Operation,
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
    current: watch::Sender<Option<Arc<Generation>>>,
    pub grants: Mutex<OperatorGrants>,
    lookup: IssuerLookup,
    journal: Journal,
    /// Exact leaf digest to operator subject, bounded by the 64 KiB deployment file.
    certificates: BTreeMap<[u8; 32], String>,
    client: reqwest::Client,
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
    ) -> Result<Self, Refused> {
        let gateway = Self {
            slots: Semaphore::new(2),
            starts: Mutex::new(VecDeque::with_capacity(10)),
            current: watch::Sender::new(None),
            lookup,
            journal,
            grants: Mutex::new(grants),
            certificates,
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| Refused)?,
        };
        gateway.publish(generation)?;
        Ok(gateway)
    }

    fn verifier<'a>(&'a self, generation: &'a Generation) -> Result<Verifier<'a>, Refused> {
        let issuer = generation.auth.entitlement_issuer().map_err(|_| Refused)?;
        let resource = self
            .lookup
            .resource_for(&issuer, generation.api.as_ref())
            .ok_or(Refused)?;
        Verifier::new(&generation.auth, resource)
    }

    pub fn publish(&self, generation: Generation) -> Result<(), Refused> {
        self.verifier(&generation)?;
        self.current.send_replace(Some(Arc::new(generation)));
        Ok(())
    }

    pub fn retire(&self) {
        if let Some(old) = self.current.send_replace(None) {
            old.target.retire();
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
        generation: &Generation,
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
        let operator = self
            .verifier(generation)?
            .verify(&self.client, token)
            .await?;
        if operator.principal.subject() != expected
            || !self.lookup.permits(&operator.role, &operator.scope)
            || !operator::frontend_allows(
                &generation.auth,
                operation,
                &operator.role,
                &operator.scope,
            )
        {
            return Err(Refused);
        }
        let bytes = to_bytes(body, MAX_BYTES).await.map_err(|_| Refused)?;
        let input = mokeql_metadata::entitlements::source_json(&bytes).ok_or(Refused)?;
        let target = input["target"]
            .as_str()
            .filter(|_| input.as_object().is_some_and(|o| o.len() == 1))
            .ok_or(Refused)?;
        operator.check_time()?;
        Ok(Authenticated {
            operator,
            operation,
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
        let Some(generation) = version.borrow().clone() else {
            let _ = self.journal.refuse(Early::Policy, None, None).await;
            return Err(deny);
        };
        let mut pending = Pending(Some(&self.journal));
        let Ok(input) = self.authenticate(&generation, certificate, request).await else {
            pending.0 = None;
            let _ = self.journal.refuse(Early::Policy, None, None).await;
            return Err(deny);
        };
        let operator = &input.operator;
        let target = &input.target;
        let frontend = match input.operation {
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
            result = self.run(&generation, &fence, &grant, pending, plan) => result.map_err(|_| deny)?,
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
        let operation = fence.input.operation;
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
                        operation,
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
    version: &'a watch::Receiver<Option<Arc<Generation>>>,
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
