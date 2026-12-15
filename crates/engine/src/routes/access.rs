//! Resolve model tags only on audited routes, after session selection and
//! pre-parse plugins, before the result store or connector can serve data.
use super::{EngineState, Router, auth_core::Session};
use crate::write_journal::access::{Journal, Record};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{Next, from_fn, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::MethodRouter,
};
use plan_types::UsagesCounts;
use std::{cell::RefCell, io, sync::Arc};
use tier1_cache::persisted;

#[derive(Default)]
enum Pending {
    #[default]
    Empty,
    Decision(Arc<Journal>, Record),
    Failed,
}

tokio::task_local! {
    static PENDING: RefCell<Pending>;
}

pub(crate) async fn resolved(journal: Arc<Journal>, record: Record) -> io::Result<()> {
    if PENDING.try_with(|_| ()).is_ok() {
        PENDING.with(|slot| slot.replace(Pending::Decision(journal, record)));
        return Ok(());
    }
    if let Err(append) = graphql_ws::access::defer(Box::new(move |operation| {
        let tags = operation
            .and_then(|op| {
                let usage = graphql(
                    op.schema,
                    op.metadata,
                    op.session,
                    op.headers,
                    op.request,
                    None,
                    None,
                )
                .ok()?;
                Some(mcp::Catalog::access_tags(op.metadata, op.session, usage))
            })
            .unwrap_or_default();
        Box::pin(async move { journal.append(record, tags).await.is_ok() })
    })) && !append(None).await
    {
        return Err(io::ErrorKind::Other.into());
    }
    Ok(())
}

use crate::write_journal::access::WorkingSet;

tokio::task_local! {
    pub(crate) static PRIVATE_OPERATION: Option<WorkingSet>;
}

pub(crate) fn mark_private_refusal(record: &mut Record) {
    record.working_set = PRIVATE_OPERATION
        .try_with(|op| op.map(WorkingSet::refused))
        .ok()
        .flatten();
}

pub(crate) async fn working_set(
    operation: WorkingSet,
    models: Vec<String>,
) -> io::Result<(Arc<Journal>, Record)> {
    let decision = PENDING.with(|slot| {
        let Pending::Decision(journal, record) = &mut *slot.borrow_mut() else {
            return Err(io::ErrorKind::Other);
        };
        record.working_set = Some(operation);
        Ok((journal.clone(), record.clone()))
    })?;
    finish(models).await?;
    Ok(decision)
}

pub(crate) async fn finish(models: Vec<String>) -> io::Result<()> {
    match PENDING.with(RefCell::take) {
        Pending::Empty => Ok(()),
        Pending::Failed => Err(io::ErrorKind::Other.into()),
        Pending::Decision(journal, record) => {
            let result = journal.append(record, models).await;
            if result.is_err() {
                // A response plugin must not be able to replace this denial.
                PENDING.with(|slot| slot.replace(Pending::Failed));
            }
            result
        }
    }
}

async fn scope(request: Request, next: Next) -> Response {
    PENDING
        .scope(RefCell::default(), async move {
            let response = next.run(request).await;
            // Also finish requests rejected by session selection or a plugin.
            if finish(Vec::new()).await.is_err() && response.status() != StatusCode::FORBIDDEN {
                return denial(false);
            }
            response
        })
        .await
}

pub(crate) fn mount(state: &EngineState, router: Router<EngineState>) -> Router<EngineState> {
    if state.auth_config.audits_access() {
        router.layer(from_fn(scope))
    } else {
        router
    }
}

pub(super) fn before_dispatch(
    state: &EngineState,
    method: MethodRouter<EngineState>,
) -> MethodRouter<EngineState> {
    if state.auth_config.audits_access() {
        method.route_layer(from_fn_with_state(state.clone(), dispatch))
    } else {
        method
    }
}

async fn dispatch(State(state): State<EngineState>, request: Request, next: Next) -> Response {
    use axum::RequestExt as _;
    let (parts, body) = request.with_limited_body().into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let session = parts
        .extensions
        .get::<Session>()
        .expect("session middleware");
    let mcp = parts.uri.path() == crate::mcp_route::PATH;
    let mut miss = false;
    let models = if parts.method == axum::http::Method::GET
        || parts.method == axum::http::Method::HEAD
    {
        state
            .jsonapi_catalog
            .access_query(session, &parts.method, &parts.uri)
            .map(|query| mcp::Catalog::query_models(&state.resolved_metadata, &query))
            .unwrap_or_default()
    } else if mcp {
        state
            .mcp_catalog
            .access_models(&state.resolved_metadata, session, &parts.headers, &bytes)
    } else {
        let resolved = if parts.uri.path() == "/v1/explain" {
            serde_json::from_slice(&bytes)
                .ok()
                .map(|request| persisted::Resolved {
                    request,
                    persisted: None,
                })
        } else {
            serde_json::from_slice(&bytes)
                .ok()
                .and_then(|body| persisted::resolve(body).ok())
        };
        resolved
            .map(|op| {
                graphql(
                    &state.graphql_state,
                    &state.resolved_metadata,
                    session,
                    &parts.headers,
                    &op.request,
                    state.tier1.as_deref(),
                    op.persisted,
                )
                .unwrap_or_else(|_| {
                    miss = true;
                    UsagesCounts::new()
                })
            })
            .unwrap_or_default()
    };
    let tags = mcp::Catalog::access_tags(&state.resolved_metadata, session, models);
    if finish(tags).await.is_err() {
        return denial(mcp);
    }
    if miss {
        return crate::middleware::persisted_rejection(persisted::Rejection::NotFound);
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

pub(crate) fn denial(mcp: bool) -> Response {
    if mcp {
        return mcp::middleware_error_response(engine_types::MiddlewareError {
            status: StatusCode::FORBIDDEN,
            is_internal: false,
            message: "Entitlement resolution denied".into(),
        });
    }
    (
        StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({"errors":[{"message":"Entitlement resolution denied"}]})),
    )
        .into_response()
}

// An unknown ID must stay a miss. It could be registered by another
// request while this request is waiting for the durable acknowledgement.
fn graphql(
    schema: &lang_graphql::schema::Schema<graphql_schema::GDS>,
    metadata: &metadata_resolve::Metadata,
    session: &Session,
    headers: &HeaderMap,
    request: &lang_graphql::http::RawRequest,
    caches: Option<&tier1_cache::Tier1Caches>,
    persisted: Option<persisted::Persisted>,
) -> Result<UsagesCounts, persisted::Rejection> {
    let Ok(normalized) = graphql_frontend::parse_and_normalize_request(
        caches,
        schema,
        session,
        request,
        persisted,
        &metadata.runtime_flags,
    ) else {
        return Ok(UsagesCounts::new());
    };
    let normalized = normalized.map_err(|_| persisted::Rejection::NotFound)?;
    Ok(
        graphql_frontend::build_ir(schema, metadata, session, headers, normalized.operation())
            .map(|ir| graphql_ir::get_all_usage_counts_in_query(&ir))
            .unwrap_or_default(),
    )
}
