//! Resolve model tags only on audited routes, after session selection and
//! pre-parse plugins, before the result store or connector can serve data.
use super::{EngineState, Router, auth_core::Session};
use crate::write_journal::access;
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{Next, from_fn, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::MethodRouter,
};
use tier1_cache::persisted;

pub(crate) fn mount(state: &EngineState, router: Router<EngineState>) -> Router<EngineState> {
    if state.auth_config.audits_access() {
        router.layer(from_fn(|request: Request, next: Next| {
            access::scope(next.run(request))
        }))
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
        graphql(&state, session, &parts.headers, &bytes).unwrap_or_default()
    };
    let tags = mcp::Catalog::access_tags(&state.resolved_metadata, session, models);
    if access::finish(tags).await.is_err() {
        if mcp {
            return mcp::middleware_error_response(engine_types::MiddlewareError {
                status: StatusCode::FORBIDDEN,
                is_internal: false,
                message: "Entitlement resolution denied".into(),
            });
        }
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({"errors":[{"message":"Entitlement resolution denied"}]})),
        )
            .into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

fn graphql(
    state: &EngineState,
    session: &Session,
    headers: &HeaderMap,
    body: &Bytes,
) -> Option<Vec<metadata_resolve::Qualified<open_dds::models::ModelName>>> {
    let persisted::Resolved { request, persisted } =
        persisted::resolve(serde_json::from_slice(body).ok()?).ok()?;
    let metadata = &state.resolved_metadata;
    let schema = &state.graphql_state;
    let normalized = graphql_frontend::parse_and_normalize_request(
        state.tier1.as_deref(),
        schema,
        session,
        &request,
        persisted,
        &metadata.runtime_flags,
    )
    .ok()?
    .ok()?;
    let ir = graphql_frontend::build_ir(schema, metadata, session, headers, normalized.operation())
        .ok()?;
    Some(
        graphql_ir::get_all_usage_counts_in_query(&ir)
            .models_used
            .into_iter()
            .map(|m| m.model)
            .collect(),
    )
}
