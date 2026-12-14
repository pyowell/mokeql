// MokeQL modified this upstream file: serves the node's counters, including NDC flights and result caching, at /metrics (#166, #84) and a full node's 503 at /health (#175), and mounts the optional access audit
pub(crate) mod access;
mod graphql;
pub use graphql::{handle_explain_request, handle_request, handle_websocket_request};
mod jsonapi;
pub use jsonapi::create_json_api_router;
pub(crate) mod health;
mod metrics;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    response::Html,
    routing::{get, post},
};
use base64::engine::Engine;
use hasura_authn_core as auth_core;
use std::hash;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

use crate::{
    EngineState, StartupError, authentication_middleware, build_cors_layer,
    explain_request_tracing_middleware, graphql_request_tracing_middleware,
    middleware::pre_route_request_tracing_middleware, plugins_middleware,
};

use super::types::RequestType;

pub(crate) fn scope_results(
    state: &EngineState,
    method: axum::routing::MethodRouter<EngineState>,
) -> axum::routing::MethodRouter<EngineState> {
    let method = access::before_dispatch(state, method);
    if state.auth_config.has_entitlements() && state.mcp_catalog.result_cache().is_some() {
        method.route_layer(axum::middleware::from_fn(auth_core::scope_results))
    } else {
        method
    }
}

pub fn get_base_routes(state: EngineState, request_body_limit: usize) -> Router {
    state.into_base_routes(request_body_limit, false)
}

impl EngineState {
    /// Bind the metrics policy once per generation. Only protected deployments
    /// should expose role names on the unauthenticated metrics route.
    pub fn into_base_routes(self, request_body_limit: usize, metrics_role_labels: bool) -> Router {
        let metrics_route = Router::new()
            .route("/metrics", get(metrics::handle_metrics))
            .with_state(metrics::Metrics {
                auth: self.auth_config.clone(),
                flights: self.http_context.ndc_flights.clone(),
                cache: self.mcp_catalog.result_cache().cloned(),
                role_labels: metrics_role_labels,
            });
        base_routes(self, request_body_limit, metrics_route)
    }
}

fn base_routes(state: EngineState, request_body_limit: usize, metrics_route: Router) -> Router {
    let graphql_ws_route = Router::new()
        .route("/graphql", get(handle_websocket_request))
        .layer(axum::middleware::from_fn(|request, next| {
            graphql_request_tracing_middleware(RequestType::WebSocket, request, next)
        }))
        // *PLEASE DO NOT ADD ANY MIDDLEWARE
        // BEFORE THE `graphql_request_tracing_middleware`*
        // Refer to it for more details.
        .layer(TraceLayer::new_for_http())
        .with_state(state.clone());

    let graphql_route = Router::new()
        .route("/graphql", scope_results(&state, post(handle_request)))
        .layer(axum::middleware::from_fn_with_state(
            graphql_frontend::build_state_with_middleware_error_converter(state.clone()),
            plugins_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            graphql_frontend::build_state_with_middleware_error_converter(()),
            auth_core::resolve_session,
        ))
        .layer(axum::middleware::from_fn_with_state(
            graphql_frontend::build_state_with_middleware_error_converter(state.clone()),
            authentication_middleware,
        ));
    let graphql_route = access::mount(&state, graphql_route)
        .layer(axum::middleware::from_fn(|request, next| {
            graphql_request_tracing_middleware(RequestType::Http, request, next)
        }))
        // *PLEASE DO NOT ADD ANY MIDDLEWARE
        // BEFORE THE `graphql_request_tracing_middleware`*
        // Refer to it for more details.
        .layer(TraceLayer::new_for_http())
        .with_state(state.clone());

    let explain_route = Router::new()
        .route(
            "/v1/explain",
            access::before_dispatch(&state, post(handle_explain_request)),
        )
        .layer(axum::middleware::from_fn_with_state(
            graphql_frontend::build_state_with_middleware_error_converter(()),
            auth_core::resolve_session,
        ))
        .layer(axum::middleware::from_fn_with_state(
            graphql_frontend::build_state_with_middleware_error_converter(state.clone()),
            authentication_middleware,
        ));
    let explain_route = access::mount(&state, explain_route)
        .layer(axum::middleware::from_fn(
            explain_request_tracing_middleware,
        ))
        // *PLEASE DO NOT ADD ANY MIDDLEWARE
        // BEFORE THE `explain_request_tracing_middleware`*
        // Refer to it for more details.
        .layer(TraceLayer::new_for_http())
        .with_state(state.clone());

    // MokeQL: a full node answers 503 (#175).
    let health_route = Router::new().route("/health", get(health::handle_health));

    let pre_route_router = Router::new()
        .route("/*path", axum::routing::any(pre_route_handler))
        .layer(axum::middleware::from_fn(
            pre_route_request_tracing_middleware,
        ))
        .with_state(state);

    // Note: In axum, route registration order doesn't matter. More specific routes are matched first, so the
    // pre_route_router (being the most generic) will always be matched last irrespective of the order of registration.
    Router::new()
        // serve graphiql at root
        .route("/", get(graphiql))
        // The '/graphql' route
        .merge(graphql_route)
        // The '/graphql' route for websocket
        .merge(graphql_ws_route)
        // The '/v1/explain' route
        .merge(explain_route)
        // The '/health' route
        .merge(health_route)
        // The '/metrics' route
        .merge(metrics_route)
        // The '/*path' route
        .merge(pre_route_router)
        // Set request payload limit
        .layer(DefaultBodyLimit::max(request_body_limit))
}

/// Serve the introspection metadata file and its hash at `/metadata` and `/metadata-hash` respectively.
/// This is a temporary workaround to enable the console to interact with an engine process running locally.
pub async fn get_metadata_routes(
    introspection_metadata_path: &PathBuf,
) -> Result<Router, StartupError> {
    let file_contents = tokio::fs::read_to_string(introspection_metadata_path)
        .await
        .map_err(|err| StartupError::ReadSchema(err.into()))?;
    let mut hasher = hash::DefaultHasher::new();
    file_contents.hash(&mut hasher);
    let hash = hasher.finish();
    let base64_hash = base64::engine::general_purpose::STANDARD.encode(hash.to_ne_bytes());
    let metadata_routes = Router::new()
        .route("/metadata", get(|| async { file_contents }))
        .route("/metadata-hash", get(|| async { base64_hash }));
    Ok(metadata_routes)
}

pub fn get_jsonapi_route(state: EngineState) -> Router {
    create_json_api_router(state)
}

pub fn get_cors_layer(allow_origin: &[String]) -> CorsLayer {
    build_cors_layer(allow_origin)
}

async fn graphiql() -> Html<&'static str> {
    Html(include_str!("index.html"))
}

async fn pre_route_handler(
    method: reqwest::Method,
    uri: axum::http::Uri,
    headers: axum::http::header::HeaderMap,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    axum::extract::State(state): axum::extract::State<EngineState>,
    request: axum::http::Request<axum::body::Body>,
) -> impl axum::response::IntoResponse {
    pre_route_plugin::execute::pre_route_handler(
        method,
        uri,
        headers,
        &state.resolved_metadata.plugin_configs.pre_route_plugins,
        &state.http_context.client,
        raw_query,
        request,
    )
    .await
}
