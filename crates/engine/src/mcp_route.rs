//! The `/mcp` route: MokeQL's MCP frontend, a thin adapter of `crates/mcp`
//! (`docs/adr/0016-crates-mcp-shape.md`, "The interface with the engine").
//!
//! The request path's first three steps happen here: axum routes `POST /mcp` (GET
//! and DELETE get `405`), the `Origin` check (`403`), then the engine's own
//! authentication and session middleware, whose errors `mcp::middleware_error_response`
//! shapes. `mcp::handle` does the rest, inside the `mcp` span. `/mcp` does not run
//! `plugins_middleware` (ADR 0016, "Middleware").

use std::sync::Arc;

use axum::{
    Extension, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, Request},
    middleware::{Next, from_fn, from_fn_with_state},
    response::Response,
    routing::{MethodRouter, post},
};
use engine_types::WithMiddlewareErrorConverter;
use hasura_authn_core::{self as auth_core, Session, resolve_session};
use tower_http::trace::TraceLayer;
use tracing_util::{SpanVisibility, TraceableHttpResponse, with_server_timing};

use crate::middleware::keep_open_until_written;
use crate::{EngineState, authentication_middleware};

mod oauth;
pub mod owner;

pub(crate) const PATH: &str = "/mcp";

/// The `/mcp` router. It sets its own body limit: a router merged into the app
/// after `get_base_routes` would otherwise get axum's 2 MB default instead of
/// `--request-body-limit`.
pub fn get_mcp_route(
    state: EngineState,
    cors_allow_origin: &[String],
    request_body_limit: usize,
) -> Router {
    mount::<false, false>(
        state,
        cors_allow_origin,
        request_body_limit,
        post(handle_mcp),
    )
}

fn mount<const OWNER: bool, const PRIVATE: bool>(
    state: EngineState,
    cors_allow_origin: &[String],
    request_body_limit: usize,
    method: MethodRouter<EngineState>,
) -> Router {
    let origins = Arc::new(mcp::OriginPolicy::new(cors_allow_origin));
    // Layered on the POST method router only, so GET and DELETE get axum's 405
    // before any of them (a `Router::route_layer` would wrap the 405 too). The
    // last added runs first: Origin, then authentication, then the session.
    // Private requests resolve their model tags through the owner store and
    // acknowledge the journal there. They never enter the shared cache layer.
    let method = if PRIVATE {
        method
    } else {
        crate::routes::scope_results(&state, method)
    };
    let (router, post_mcp) = oauth::routes::<OWNER>(&state, method.clone()).unwrap_or_else(|| {
        (
            Router::new(),
            method
                .route_layer(from_fn_with_state(with_mcp_errors(()), resolve_session))
                .route_layer(from_fn_with_state(
                    with_mcp_errors(state.clone()),
                    authentication_middleware,
                )),
        )
    });
    crate::routes::access::mount(
        &state,
        router.route(
            PATH,
            post_mcp.route_layer(from_fn_with_state(origins, origin_middleware)),
        ),
    )
    .layer(from_fn(mcp_request_tracing_middleware))
    // *PLEASE DO NOT ADD ANY MIDDLEWARE
    // BEFORE THE `mcp_request_tracing_middleware`*
    // (as for `/graphql`: it is the request's root span).
    .layer(TraceLayer::new_for_http())
    .layer(DefaultBodyLimit::max(request_body_limit))
    .with_state(state)
}

fn with_mcp_errors<S>(state: S) -> WithMiddlewareErrorConverter<S> {
    WithMiddlewareErrorConverter::new(state, mcp::middleware_error_response)
}

/// The request's root span, `/mcp`, with the stage durations in `Server-Timing`.
/// As on `/graphql`, the root stays open until the body is written (a
/// `write_response` span), so both roots cover the same work and "outside the
/// root span" means the same on both (`docs/adr/0017/as-built/143-mcp-twins-order.md`).
async fn mcp_request_tracing_middleware(request: Request<Body>, next: Next) -> Response {
    tracing_util::global_tracer()
        .in_span_async_with_parent_context(
            PATH,
            PATH,
            SpanVisibility::User,
            &request.headers().clone(),
            || {
                Box::pin(async move {
                    let response = with_server_timing(next.run(request)).await;
                    TraceableHttpResponse::new(keep_open_until_written(response), PATH)
                })
            },
        )
        .await
        .response
}

/// Before authentication, so a bad `Origin` gets `403` even without credentials.
async fn origin_middleware(
    State(policy): State<Arc<mcp::OriginPolicy>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    match mcp::check_origin(&policy, request.headers()) {
        Ok(()) => next.run(request).await,
        Err(response) => response,
    }
}

async fn handle_mcp(
    State(state): State<EngineState>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let engine = mcp::EngineContext {
        metadata: &state.resolved_metadata,
        http_context: &state.http_context,
        expose_internal_errors: state.expose_internal_errors,
    };
    tracing_util::global_tracer()
        .in_span_async("mcp", "MCP layer", SpanVisibility::User, || {
            Box::pin(async {
                TraceableHttpResponse::new(
                    mcp::handle(&state.mcp_catalog, engine, &session, &headers, body).await,
                    PATH,
                )
            })
        })
        .await
        .response
}
