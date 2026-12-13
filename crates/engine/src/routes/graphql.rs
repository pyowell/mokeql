// MokeQL modified this upstream file: times serialization, uses tier 1 caches (ADR 0015), takes persisted queries by id (ADR 0019) and reports typed operations and errors for HTTP auditing and the shared result cache (ADR 0008)
mod cache;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{
        ConnectInfo, State,
        ws::{WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    response::IntoResponse,
};
use futures_util::FutureExt;

use crate::EngineState;
use crate::middleware::persisted_rejection;
use hasura_authn_core::Session;
use lang_graphql as gql;
use tier1_cache::persisted;
use tracing_util::audit::{self, Failure, Operation};
use tracing_util::{SpanVisibility, set_status_on_current_span};

#[allow(clippy::print_stdout)]
pub async fn handle_request(
    headers: axum::http::header::HeaderMap,
    State(state): State<EngineState>,
    Extension(session): Extension<Session>,
    Json(body): Json<persisted::Body>,
) -> axum::response::Response {
    // a request sent as text runs as before; by id, see ADR 0019
    let persisted::Resolved { request, persisted } = match persisted::resolve(body) {
        Ok(resolved) => resolved,
        Err(rejection) => return persisted_rejection(rejection),
    };
    let can_replace = !state
        .resolved_metadata
        .plugin_configs
        .pre_response_plugins
        .sync_hooks
        .is_empty();
    if let Some(runtime) = state.mcp_catalog.result_cache() {
        let response = Box::pin(cache::handle(
            &state, runtime, &session, &headers, request, persisted,
        ))
        .await;
        return defer(response, can_replace);
    }
    let tracer = tracing_util::global_tracer();
    let response = tracer
        .in_span_async(
            "handle_request",
            "Handle request",
            SpanVisibility::User,
            || {
                {
                    Box::pin(async move {
                        let answer = graphql_frontend::execute_query_with_caches(
                            state.tier1.as_deref(),
                            state.expose_internal_errors,
                            &state.http_context,
                            &state.graphql_state,
                            &state.resolved_metadata,
                            &session,
                            &headers,
                            request,
                            persisted,
                            None,
                        )
                        .await
                        .map(|(operation, graphql_response)| {
                            use gql::ast::common::OperationType;
                            if let Some(kind) = operation {
                                audit::operation(match kind {
                                    OperationType::Query => Operation::Query,
                                    OperationType::Mutation => Operation::Mutation,
                                    OperationType::Subscription => Operation::Subscription,
                                });
                            }
                            graphql_response
                        });
                        graphql_frontend::Answer::from(answer)
                    })
                }
            },
        )
        .await;

    // Set the span as error if the response contains an error
    // NOTE: Ideally, we should mark the root span as error in `graphql_request_tracing_middleware` function,
    // the tracing middleware, where the span is initialized. It is possible by completing the implementation
    // of `Traceable` trait for `AxumResponse` struct. The said struct just wraps the `axum::response::Response`.
    // The only way to determine the error is to inspect the status code from the `Response` struct.
    // In `/graphql` API, all responses are sent with `200` OK including errors, which leaves no way to deduce errors in the tracing middleware.
    let response = match response {
        graphql_frontend::Answer::Response(response) => response,
        graphql_frontend::Answer::PersistedQueryNotFound => {
            audit::failure(Failure::PersistedQueryMiss);
            return persisted_rejection(persisted::Rejection::NotFound);
        }
    };
    defer(cache::plain(response), can_replace)
}

fn defer(mut response: axum::response::Response, can_replace: bool) -> axum::response::Response {
    if can_replace && let Some(outcome) = audit::GraphqlOutcome::defer() {
        // Continuing preserves the response parts. A plugin replacement
        // cannot inherit the execution outcome of the discarded response.
        response.extensions_mut().insert(outcome);
    }
    response
}

pub async fn handle_explain_request(
    headers: axum::http::header::HeaderMap,
    State(state): State<EngineState>,
    Extension(session): Extension<Session>,
    Json(request): Json<gql::http::RawRequest>,
) -> graphql_frontend::ExplainResponse {
    let tracer = tracing_util::global_tracer();
    let response = tracer
        .in_span_async(
            "handle_explain_request",
            "Handle explain request",
            SpanVisibility::User,
            || {
                Box::pin(
                    graphql_frontend::execute_explain(
                        state.expose_internal_errors,
                        &state.http_context,
                        &state.graphql_state,
                        &state.resolved_metadata,
                        &session,
                        &headers,
                        request,
                    )
                    .map(|(_operation_type, graphql_response)| graphql_response),
                )
            },
        )
        .await;

    // Set the span as error if the response contains an error
    set_status_on_current_span(&response);
    response
}

pub async fn handle_websocket_request(
    ConnectInfo(client_address): ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::header::HeaderMap,
    State(engine_state): State<EngineState>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> impl IntoResponse {
    let ws = match ws {
        Ok(upgrade) => upgrade,
        Err(rejection) => {
            audit::failure(Failure::InvalidUpgrade);
            return rejection.into_response();
        }
    };
    // Create the context for the websocket server
    let context = graphql_ws::Context {
        connection_expiry: graphql_ws::ConnectionExpiry::Never,
        metadata: engine_state.resolved_metadata,
        http_context: engine_state.http_context,
        project_id: None, // project_id is not needed for OSS v3-engine.
        expose_internal_errors: engine_state.expose_internal_errors,
        schema: engine_state.graphql_state,
        auth_config: engine_state.auth_config,
        metrics: graphql_ws::NoOpWebSocketMetrics, // No metrics implementation
        handshake_headers: Arc::new(headers), // Preserve the headers received during this handshake request.
        auth_mode_header: engine_state.auth_mode_header,
    };

    engine_state
        .graphql_websocket_server
        .upgrade_and_handle_websocket(client_address, ws, context)
}
