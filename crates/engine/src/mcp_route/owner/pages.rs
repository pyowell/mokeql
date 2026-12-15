//! Single writer for the single-node HTTP route. Only this mount accepts
//! private operations. The default router has no classifier or store.
use super::super::auth_core::{Identity, Session};
use super::store::{Error, cursor::Selection};
use super::{
    Authority, Credential, EngineState,
    store::{Generation, Limits, Store},
};
use crate::routes::access;
use crate::write_journal::access::WorkingSet;
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    handler::Handler as _,
    http::{
        Method, StatusCode,
        header::{CACHE_CONTROL, HeaderValue},
    },
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
};
use execute::ndc::client::leases;
use mcp::working_sets::{Action, Discovery, Refusal, Request as Operation, Snapshot};
use serde_json::json;
use std::sync::{Arc, Mutex, Weak};
use tower::ServiceExt as _;
use tracing_util::FutureExt as _;

// A stale router must not allow another publisher to create a second budget.
static PUBLISHER: Mutex<Weak<()>> = Mutex::new(Weak::new());

pub struct Node {
    id: u64,
    publisher: Arc<()>,
    authority: Arc<dyn Authority>,
    version: u64,
    store: Option<Arc<Store>>,
    #[cfg(all(unix, feature = "postgres-leases"))]
    postgres: Option<Arc<Postgres>>,
}

impl Node {
    /// Membership and lifetime signals must come from the trusted host.
    pub fn new(id: u64, members: &[u64], authority: Arc<dyn Authority>) -> Option<Self> {
        let mut slot = PUBLISHER.lock().ok()?;
        if members != [id] || slot.upgrade().is_some() {
            return None;
        }
        let publisher = Arc::new(());
        *slot = Arc::downgrade(&publisher);
        Some(Self {
            id,
            publisher,
            authority,
            version: 0,
            store: None,
            #[cfg(all(unix, feature = "postgres-leases"))]
            postgres: None,
        })
    }

    /// Call only on successful publication, including identical reloads.
    /// The old generation is fenced before the replacement can run. No
    /// intervening request can obtain an epoch from a different publication.
    pub fn publish(&mut self, state: EngineState, origins: &[String], limit: usize) -> Router {
        let regular = crate::get_mcp_route(state.clone(), origins, limit);
        let Some(version) = self.version.checked_add(1) else {
            self.drain();
            return regular;
        };
        self.version = version;
        if let Some(store) = &self.store {
            store.invalidate(version, &[self.id], state.auth_config.entitlement_source());
        }
        let Some((private, pages)) = self.bind(state) else {
            return regular;
        };
        let private = super::mount::<_, true>(
            private,
            origins,
            limit,
            self.authority.clone(),
            handle.layer(Extension(Arc::new(pages))),
        );
        let origins = Arc::new(mcp::OriginPolicy::new(origins));
        regular.layer(from_fn_with_state((private, limit, origins), classify))
    }

    fn bind(&mut self, mut state: EngineState) -> Option<(EngineState, Pages)> {
        let config = state.mcp_catalog.working_sets.as_ref()?;
        let limits = Limits {
            set_rows: config.set_rows?,
            set_bytes: config.set_bytes?,
            memory_threshold: config.memory_threshold?,
            max_leases: config.max_leases?,
            principal_sets: config.principal_sets?,
            principal_rows: config.principal_rows?,
            principal_bytes: config.principal_bytes?,
            node_bytes: config.node_bytes?,
        };
        let lists = Discovery::build(&state.mcp_catalog)?;
        state.auth_config = Arc::new(state.auth_config.working_set_policy()?);
        if let Some(store) = &self.store {
            if store.limits != limits {
                return None;
            }
        } else {
            // Reserve separately for the bounded NDC input and its decoded
            // rows, projection, model tags and escaped resource text. A slow
            // response or cancelled query keeps its own permit across reload.
            let scratch = limits.source_bytes()?.checked_mul(32)?;
            self.store = Some(Arc::new(Store::reserve(
                self.id,
                &[self.id],
                self.version,
                Some(limits),
                state.auth_config.entitlement_source(),
                scratch,
            )?));
        }
        let store = self.store.clone()?;
        let generation = store.generation(self.id, self.version).ok()?;
        Some((
            state,
            Pages {
                store,
                generation,
                lists,
                _publisher: self.publisher.clone(),
                #[cfg(all(unix, feature = "postgres-leases"))]
                postgres: self.postgres.clone(),
            },
        ))
    }

    /// Permanent for a membership change or shutdown.
    pub fn drain(&mut self) {
        self.version = u64::MAX;
        if let Some(store) = &self.store {
            store.drain();
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.drain();
    }
}

struct Pages {
    store: Arc<Store>,
    generation: Generation,
    lists: Discovery,
    _publisher: Arc<()>,
    #[cfg(all(unix, feature = "postgres-leases"))]
    postgres: Option<Arc<Postgres>>,
}

async fn classify(
    State((private, limit, origins)): State<(Router, usize, Arc<mcp::OriginPolicy>)>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::POST
        || request.uri().path() != crate::mcp_route::PATH
        || mcp::check_origin(&origins, request.headers()).is_err()
    {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, limit).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let op = Operation::parse(&parts.headers, &bytes);
    let mut request = Request::from_parts(parts, Body::from(bytes));
    let Some(op) = op else {
        return next.run(request).await;
    };
    let operation = match op.action {
        Action::Create => Some(WorkingSet::Create),
        Action::Read(_) => Some(WorkingSet::Read),
        Action::Drop => Some(WorkingSet::Drop),
        Action::List => None,
    };
    request.extensions_mut().insert(Arc::new(op));
    let mut response = access::PRIVATE_OPERATION
        .scope(operation, private.oneshot(request))
        .await
        .expect("infallible router");
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

impl Limits {
    fn source_bytes(&self) -> Option<usize> {
        self.set_bytes.checked_mul(2)?.checked_add(4096)
    }
}

/// Operator pairing is independent of model metadata. Keep the raw capability
/// response because standard NDC metadata discards the lease extension.
#[cfg(all(unix, feature = "postgres-leases"))]
struct Postgres {
    name: String,
    base: reqwest::Url,
    directory: std::path::PathBuf,
    capabilities: serde_json::Value,
}

impl Node {
    #[cfg(all(unix, feature = "postgres-leases"))]
    pub fn pair_postgres(
        &mut self,
        name: String,
        base: reqwest::Url,
        directory: std::path::PathBuf,
        capabilities: serde_json::Value,
    ) {
        self.postgres = Some(Arc::new(Postgres {
            name,
            base,
            directory,
            capabilities,
        }));
    }
}

impl Pages {
    #[cfg(all(unix, feature = "postgres-leases"))]
    fn qualify(&self, snapshot: &Snapshot) -> Option<leases::Qualified> {
        let pair = self.postgres.as_ref()?;
        let link = &snapshot.source;
        let base = link
            .url
            .get_url(lang_graphql::ast::common::OperationType::Query);
        if self.store.limits.max_leases == 0
            || base != &pair.base
            || pair.name != format!("{}:{}", link.name.subgraph, link.name.name)
        {
            return None;
        }
        leases::qualify(
            &[leases::Client::Postgres {
                base,
                directory: &pair.directory,
            }],
            link.capabilities.supported_ndc_version,
            &pair.capabilities,
        )
    }

    #[cfg(not(all(unix, feature = "postgres-leases")))]
    fn qualify(&self, _: &Snapshot) -> Option<leases::Qualified> {
        None
    }
}

enum Authorized {
    Save(Box<mcp::DecodedCall>, usize),
    Page(Selection),
    Drop(Selection),
}

impl Pages {
    fn authorize(
        &self,
        state: &EngineState,
        op: &Operation,
        session: &Session,
        owner: &Credential,
    ) -> Result<Authorized, Refusal> {
        if !self.lists.eligible(&session.role) || owner.lifetime().while_live(|| ()).is_none() {
            return Err(if matches!(op.action, Action::Create) {
                Refusal::Lifetime
            } else {
                Refusal::Missing
            });
        }
        let select = |uri: &str, drop_set| {
            self.store
                .select(self.generation, owner, session, uri, drop_set)
                .map_err(Refusal::from)
        };
        match &op.action {
            Action::Create => {
                let (call, size) = op.query(&state.mcp_catalog, &session.role)?;
                Ok(Authorized::Save(Box::new(call), size))
            }
            Action::Read(uri) => select(uri, false).map(Authorized::Page),
            Action::Drop => select(&op.original()?, true).map(Authorized::Drop),
            Action::List => Err(Refusal::Unavailable),
        }
    }

    async fn serve(
        &self,
        state: &EngineState,
        op: &Operation,
        session: &Session,
        owner: &Credential,
        headers: &axum::http::HeaderMap,
        action: Authorized,
        tags: &[String],
    ) -> Result<Response, Refusal> {
        let store = &self.store;
        let generation = self.generation;
        match action {
            Authorized::Save(call, size) => {
                let budget = store.limits.source_bytes().ok_or(Refusal::Capacity)?;
                if tags
                    .iter()
                    .try_fold(budget, |left, tag| {
                        left.checked_sub(tag.len() + size_of::<String>())
                    })
                    .is_none()
                {
                    return Err(Refusal::Capacity);
                }
                let _permit = store
                    .sources
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Refusal::Capacity)?;
                let create = store.begin(generation, owner, session)?;
                let engine = mcp::EngineContext {
                    metadata: &state.resolved_metadata,
                    http_context: &state.http_context,
                    expose_internal_errors: state.expose_internal_errors,
                };
                let snapshot = tokio::select! {
                    biased;
                    ()=owner.lifetime().ended()=>return Err(Refusal::Lifetime),
                    result=Snapshot::execute(engine,session,headers,*call,store.limits.set_rows,budget)
                        .with_context(tracing_util::Context::new().with_telemetry_suppressed())=>result?,
                };
                let mut create = create.with_source(self.qualify(&snapshot));
                for row in snapshot.rows() {
                    create.push(&row?).await?;
                }
                let handle = create.publish_with(size, tags.to_vec())?;
                Ok(op.success(&json!({"uri":handle.uri()})))
            }
            Authorized::Drop(selection) => {
                store.remove(generation, owner, session, selection.handle)?;
                Ok(op.success(&json!({"dropped":true})))
            }
            Authorized::Page(selection) => {
                let Action::Read(uri) = &op.action else {
                    return Err(Refusal::Missing);
                };
                let page = store
                    .read_page(
                        generation,
                        owner,
                        session,
                        selection.handle,
                        selection.range,
                    )
                    .await?;
                let encoded = op.page(uri, page.as_ref(), selection.next.as_deref());
                let length = encoded.len();
                Ok((
                    [
                        (
                            axum::http::header::CONTENT_TYPE,
                            "application/json".to_owned(),
                        ),
                        (axum::http::header::CONTENT_LENGTH, length.to_string()),
                    ],
                    page.deliver(encoded),
                )
                    .into_response())
            }
        }
    }
}

impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::Missing,
            Error::Unavailable => Self::Unavailable,
            Error::Quota => Self::Quota,
            Error::TooLarge => Self::TooLarge,
            Error::Capacity => Self::Capacity,
            Error::TempUnsupported => Self::TempUnsupported,
        }
    }
}

async fn handle(
    State(state): State<EngineState>,
    Extension(pages): Extension<Arc<Pages>>,
    Extension(op): Extension<Arc<Operation>>,
    Extension(session): Extension<Session>,
    Extension(identity): Extension<Identity>,
    owner: Option<Extension<Credential>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let audited = state.auth_config.audits_access();
    if matches!(op.action, Action::List) {
        if audited && access::finish(Vec::new()).await.is_err() {
            return access::denial(true);
        }
        let live = owner
            .is_some_and(|Extension(owner)| owner.lifetime().while_live(|| ()).is_some())
            && pages.store.current(pages.generation);
        return pages
            .lists
            .list(&state.mcp_catalog, &session.role, live, &op);
    }
    let action = owner
        .as_ref()
        .ok_or_else(|| match op.action {
            Action::Create if identity.principal().is_none() => Refusal::Principal,
            Action::Create => Refusal::Lifetime,
            _ => Refusal::Missing,
        })
        .and_then(|Extension(owner)| pages.authorize(&state, &op, &session, owner));
    let tags = match &action {
        Ok(Authorized::Save(call, _)) => {
            let metadata = &state.resolved_metadata;
            mcp::Catalog::access_tags(
                metadata,
                &session,
                mcp::Catalog::query_models(metadata, &call.request),
            )
        }
        Ok(Authorized::Page(page) | Authorized::Drop(page)) => page.tags.to_vec(),
        Err(_) => Vec::new(),
    };
    let admission = if audited {
        let operation = access::PRIVATE_OPERATION.get().expect("private operation");
        let decision = if action.is_ok() {
            operation
        } else {
            operation.refused()
        };
        let Ok(record) = access::working_set(decision, tags.clone()).await else {
            return access::denial(true);
        };
        action.is_ok().then_some(record)
    } else {
        None
    };
    let reply = match action {
        Err(reason) => Err(reason),
        Ok(action) => {
            let Extension(owner) = owner.expect("authorized credential");
            let saving = matches!(action, Authorized::Save(..));
            let serve = pages.serve(&state, &op, &session, &owner, &headers, action, &tags);
            if saving {
                tokio::time::timeout(super::store::IDLE, serve)
                    .await
                    .unwrap_or(Err(Refusal::Unavailable))
            } else {
                serve.await
            }
        }
    };
    if reply.is_err()
        && let Some((journal, record)) = admission
        && journal.refusal(record, tags).await.is_err()
    {
        return access::denial(true);
    }
    reply.unwrap_or_else(|error| {
        use tracing_util::audit::{Failure, failure};
        failure(if matches!(op.action, Action::Read(_)) {
            Failure::JsonRpc
        } else {
            Failure::Tool
        });
        op.refuse(error)
    })
}
