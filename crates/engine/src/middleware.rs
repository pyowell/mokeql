// MokeQL modified this upstream file: keeps the root span open until the response body is written, with a write_response span, and sends Server-Timing including result cache status on /graphql; hands plugins the text of a persisted query sent by id (ADR 0019)
use std::borrow::Cow;

use crate::EngineState;
use crate::VERSION;
use axum::{
    Extension,
    extract::{ConnectInfo, State},
    http::{HeaderMap, Request},
    middleware::Next,
    response::IntoResponse,
};
use axum_core::body::Body;
use engine_types::WithMiddlewareErrorConverter;
use hasura_authn::authenticate;
use http_body_util::BodyExt;
use pre_parse_plugin::execute::pre_parse_plugins_handler;
use pre_response_plugin::execute::pre_response_plugins_handler;

use hasura_authn_core::Session;
use pre_response_plugin::execute::ProcessedPreResponsePluginResponse;
use tracing_util::{SpanVisibility, TraceableHttpResponse};

use super::types::RequestType;

#[derive(Clone, Copy)]
pub(crate) struct GraphqlCacheTiming {
    pub status: &'static str,
    pub elapsed: std::time::Duration,
}

/// Middleware to start tracing of the `/graphql` request.
/// This middleware must be active for the entire duration
/// of the request i.e. this middleware should be the
/// entry point and the exit point of the GraphQL request.
pub async fn graphql_request_tracing_middleware(
    request_type: RequestType,
    request: Request<Body>,
    next: Next,
) -> axum::response::Response {
    use tracing_util::*;
    let tracer = global_tracer();
    let path = "/graphql";

    tracer
        .in_span_async_with_parent_context(
            path,
            path,
            SpanVisibility::User,
            &request.headers().clone(),
            || {
                set_attribute_on_active_span(AttributeVisibility::Internal, "version", VERSION);
                set_attribute_on_active_span(
                    AttributeVisibility::Default,
                    "request.type",
                    request_type.to_str(),
                );
                Box::pin(async move {
                    // An HTTP request's response carries the stage durations; a WebSocket
                    // upgrade's does not, so its connection is not timed for its lifetime.
                    let mut response = match request_type {
                        RequestType::Http => with_server_timing(next.run(request)).await,
                        RequestType::WebSocket => next.run(request).await,
                    };
                    // Admission prepends its wait to a single timing header.
                    // Keep cache and total together, with total last.
                    if let Some(cache) = response.extensions_mut().remove::<GraphqlCacheTiming>() {
                        let mut timing = format!(
                            "cache;desc=\"{}\";dur={:.3}",
                            cache.status,
                            cache.elapsed.as_secs_f64() * 1000.
                        );
                        if let Some(stages) = response
                            .headers()
                            .get(SERVER_TIMING)
                            .and_then(|v| v.to_str().ok())
                        {
                            timing.push_str(", ");
                            timing.push_str(stages);
                        }
                        if let Ok(value) = timing.parse() {
                            response.headers_mut().insert(SERVER_TIMING, value);
                        }
                    }
                    get_text_map_propagator(|propagator| {
                        propagator.inject_context(
                            &Context::current(),
                            &mut HeaderInjector(response.headers_mut()),
                        );
                    });
                    TraceableHttpResponse::new(keep_open_until_written(response), path)
                })
            },
        )
        .await
        .response
}

/// Keeps the current span (the request's root span) open until the server has written the
/// response body, and times the write in a `write_response` span. The server drops the body
/// once its last frame is written, or when the client goes away, and both spans end then.
pub(crate) fn keep_open_until_written(
    response: axum::response::Response,
) -> axum::response::Response {
    let guard = WriteGuard {
        _write: tracing_util::global_tracer().start_span_guard(
            "write_response",
            "Write the response body",
            SpanVisibility::Internal,
        ),
        _root: tracing_util::SpanGuard::current(),
    };
    response.map(|body| Body::new(body.map_frame(move |frame| guard.pass(frame))))
}

/// The spans a response body holds open. Fields drop in order: the write span ends before
/// the root span.
struct WriteGuard {
    _write: tracing_util::SpanGuard,
    _root: tracing_util::SpanGuard,
}

impl WriteGuard {
    /// Passes a frame through; calling it from the body's frame closure makes the closure,
    /// and so the body, own the guard.
    #[allow(clippy::unused_self)] // taking `self` is what moves the guard into the closure
    fn pass<T>(&self, frame: T) -> T {
        frame
    }
}

/// Middleware to start tracing of the `/v1/explain` request.
/// This middleware must be active for the entire duration
/// of the request i.e. this middleware should be the
/// entry point and the exit point of the GraphQL request.
pub async fn explain_request_tracing_middleware(
    request: Request<Body>,
    next: Next,
) -> axum::response::Response {
    let tracer = tracing_util::global_tracer();
    let path = "/v1/explain";
    tracer
        .in_span_async_with_parent_context(
            path,
            path,
            SpanVisibility::User,
            &request.headers().clone(),
            || {
                Box::pin(async move {
                    let response = next.run(request).await;
                    TraceableHttpResponse::new(response, path)
                })
            },
        )
        .await
        .response
}

/// This middleware authenticates the incoming GraphQL request according to the
/// authentication configuration present in the `auth_config` of `EngineState`. The
/// result of the authentication is `hasura-authn-core::Identity`, which is then
/// made available to the GraphQL request handler.
///
/// If the authentication webhook returns baggage in the response headers, it will
/// be attached to the OpenTelemetry context and propagated to subsequent spans.
pub async fn authentication_middleware(
    State(state): State<engine_types::WithMiddlewareErrorConverter<EngineState>>,
    headers_map: HeaderMap,
    mut request: Request<Body>,
    next: Next,
) -> axum::response::Result<axum::response::Response> {
    let tracer = tracing_util::global_tracer();

    let engine_state = &state.state;
    let auth_response = tracer
        .in_span_async(
            "authentication_middleware",
            "Authentication middleware",
            SpanVisibility::Internal,
            || {
                Box::pin(authenticate(
                    &headers_map,
                    &engine_state.http_context.client,
                    &engine_state.auth_config,
                    &engine_state.auth_mode_header,
                ))
            },
        )
        .await
        .map_err(|err| state.handle_error(err.into_middleware_error()))?;

    request.extensions_mut().insert(auth_response.identity);

    // If baggage was returned from the auth webhook, attach it to the context
    // so it propagates to all subsequent spans.
    // We use merged baggage to ensure existing baggage items (like ddn-project-id)
    // cannot be overridden by user-provided values from the auth webhook.
    if auth_response.baggage.is_empty() {
        Ok(next.run(request).await)
    } else {
        use tracing_util::FutureExt;
        let context =
            tracing_util::current_context_with_merged_baggage(auth_response.baggage.into_iter());
        Ok(next.run(request).with_context(context).await)
    }
}

/// The persisted-query protocol's answer: a constant body (ADR 0019).
pub(crate) fn persisted_rejection(
    rejection: tier1_cache::persisted::Rejection,
) -> axum::response::Response {
    (
        reqwest::StatusCode::from_u16(rejection.status())
            .unwrap_or(reqwest::StatusCode::BAD_REQUEST),
        [(axum::http::header::CONTENT_TYPE, rejection.content_type())],
        rejection.body(),
    )
        .into_response()
}

pub async fn plugins_middleware(
    ConnectInfo(client_address): ConnectInfo<std::net::SocketAddr>,
    State(state): State<WithMiddlewareErrorConverter<EngineState>>,
    Extension(session): Extension<Session>,
    headers_map: HeaderMap,
    request: Request<axum::body::Body>,
    next: Next,
) -> axum::response::Result<axum::response::Response<Body>> {
    let engine_state = &state.state;
    let (parts, body) = request.into_parts();
    let bytes = body
        .collect()
        .await
        .map_err(|err| {
            (reqwest::StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        })?
        .to_bytes();
    let plugin_configs = &engine_state.resolved_metadata.plugin_configs;
    // Plugins decode the body as a `RawRequest`, so a persisted query sent by
    // id alone reaches them as its text (ADR 0019).
    let text_body: Option<axum::body::Bytes> = if plugin_configs.pre_parse_plugins.is_empty()
        && plugin_configs.pre_response_plugins.is_empty()
    {
        None
    } else {
        match tier1_cache::persisted::text_body_for_plugins(&bytes, engine_state.tier1.as_deref()) {
            Ok(text_body) => text_body.map(Into::into),
            Err(rejection) => return Ok(persisted_rejection(rejection)),
        }
    };
    let raw_request = text_body.clone().unwrap_or_else(|| bytes.clone());

    // Check if the pre_parse_plugins_config is empty
    let response = match nonempty::NonEmpty::from_slice(&plugin_configs.pre_parse_plugins) {
        None => {
            // If empty, do nothing and pass the request to the next middleware
            let recreated_request = Request::from_parts(parts, axum::body::Body::from(bytes));
            Ok::<_, axum::response::ErrorResponse>(next.run(recreated_request).await)
        }
        Some(pre_parse_plugins) => {
            // A persisted query sent by id alone then runs as its text.
            let bytes = text_body.unwrap_or(bytes);
            let response = pre_parse_plugins_handler(
                client_address,
                &pre_parse_plugins,
                &engine_state.http_context.client,
                session.clone(),
                &bytes,
                headers_map.clone(),
            )
            .await
            .map_err(|err| state.handle_error(err.into_middleware_error()))?;

            match response {
                pre_parse_plugin::execute::ProcessedPreParsePluginResponse::Return(response) => {
                    Ok(response)
                }
                pre_parse_plugin::execute::ProcessedPreParsePluginResponse::Continue(
                    new_raw_request,
                ) => {
                    let recreated_request = if let Some(new_raw_request) = new_raw_request {
                        let bytes = serde_json::to_vec(&new_raw_request).map_err(|err| {
                            (reqwest::StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                                .into_response()
                        })?;
                        Request::from_parts(parts, axum::body::Body::from(bytes))
                    } else {
                        Request::from_parts(parts, axum::body::Body::from(bytes))
                    };
                    Ok(next.run(recreated_request).await)
                }
            }
        }
    }?;

    let (parts, body) = response.into_parts();
    let response_bytes = body
        .collect()
        .await
        .map_err(|err| {
            (reqwest::StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        })?
        .to_bytes();

    // Execute pre-response plugins
    let pre_response_plugins = &plugin_configs.pre_response_plugins;

    if !pre_response_plugins.is_empty() {
        let plugin_response = pre_response_plugins_handler(
            client_address,
            pre_response_plugins,
            &engine_state.http_context.client,
            session,
            &raw_request,
            &response_bytes,
            headers_map,
        )
        .await?;
        match plugin_response {
            ProcessedPreResponsePluginResponse::Continue => {}
            ProcessedPreResponsePluginResponse::Response(new_raw_response) => {
                return Ok(new_raw_response);
            }
        }
    }
    let recreated_response =
        axum::response::Response::from_parts(parts, axum::body::Body::from(response_bytes));
    Ok(recreated_response)
}

/// Middleware to start tracing of the `/*path` request.
/// This middleware must be active for the entire duration
/// of the request i.e. this middleware should be the
/// entry point and the exit point of the pre-route request.
pub async fn pre_route_request_tracing_middleware(
    request: Request<Body>,
    next: Next,
) -> axum::response::Response {
    let tracer = tracing_util::global_tracer();
    let path = request.uri().to_string();
    tracer
        .in_span_async_with_parent_context(
            Cow::from(path.clone()),
            path.clone(),
            SpanVisibility::User,
            &request.headers().clone(),
            || {
                Box::pin(async move {
                    let response = next.run(request).await;
                    TraceableHttpResponse::new(response, Cow::from(path))
                })
            },
        )
        .await
        .response
}
