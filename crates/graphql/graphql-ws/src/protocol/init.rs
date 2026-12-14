// MokeQL modified this upstream file: recheck the verified principal and effective Session before WebSocket operations and polls, scoping model usage for audited rechecks
use axum::http;
use engine_types::HttpContext;
use hasura_authn::{AuthError, ResolvedAuthConfig, authenticate};
use hasura_authn_core::{Session, SessionError, authorize_identity};
use std::collections::HashMap;

use super::types::{ConnectionInitState, InitPayload, ServerMessage};
use crate::metrics::WebSocketMetrics;
use crate::websocket::types as ws;

/// Handles the connection initialization message from the client.
/// This function authenticates, authorizes, and initializes the WebSocket connection.
pub async fn handle_connection_init<M: WebSocketMetrics>(
    connection: ws::Connection<M>,
    payload: Option<InitPayload>,
) {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "handle_connection_init",
            "Handling connection_init protocol message",
            tracing_util::SpanVisibility::User,
            || {
                Box::pin(async move {
                    let context = &connection.context;
                    let mut state = connection.protocol_init_state.write().await;

                    match initialize(
                        &state,
                        &context.http_context,
                        &context.handshake_headers,
                        &context.auth_config,
                        &context.auth_mode_header,
                        payload,
                    )
                    .await
                    {
                        Ok(initialized) => {
                            // Update state to Initialized and send a connection acknowledgment
                            *state = initialized;
                            connection
                                .send(ws::Message::Protocol(Box::new(
                                    ServerMessage::ConnectionAck,
                                )))
                                .await;
                        }
                        Err(ConnectionInitError::AlreadyInitialized) => {
                            // If already initialized, send an error for too many initialization requests
                            connection.send(ws::Message::too_many_init_requests()).await;
                        }
                        Err(_e) => {
                            // Initialization failed, send a forbidden message
                            connection.send(ws::Message::forbidden()).await;
                        }
                    }
                    tracing_util::Successful::new(())
                })
            },
        )
        .await
        .into_inner();
}

/// Performs the initialization process by validating the payload, authenticating, and authorizing.
/// It returns a session and the headers if the initialization is successful.
async fn initialize(
    init_state: &ConnectionInitState,
    http_context: &HttpContext,
    client_headers: &http::HeaderMap,
    auth_config: &ResolvedAuthConfig,
    auth_mode_header: &str,
    payload: Option<InitPayload>,
) -> Result<ConnectionInitState, ConnectionInitError> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "initialize",
            "Intialiizing graphql-ws protocol",
            tracing_util::SpanVisibility::User,
            || {
                Box::pin(async {
                    match init_state {
                        ConnectionInitState::NotInitialized => {
                            // Parse the headers from the payload
                            let mut headers = match payload {
                                Some(payload) => parse_headers(payload.headers)?,
                                None => http::HeaderMap::new(),
                            };
                            // Extend the headers with the client headers received from the handshake request.
                            // NOTE: In case of conflicts, headers provided during the handshake will take precedence over those in the `connection_init` payload.
                            // The `connection_init` message is sent while the WebSocket session is still unauthenticated, meaning clients could manipulate sensitive
                            // headers injected by an upstream gateway or proxy during the initial handshake. By prioritizing handshake headers, we ensure that any
                            // dynamically injected authentication or routing information remains intact.
                            headers.extend(client_headers.clone());
                            // Authenticate the client based on headers and context
                            let auth_response = authenticate(
                                &headers,
                                &http_context.client,
                                auth_config,
                                auth_mode_header,
                            )
                            .await?;
                            // Authorize the authenticated identity
                            let session = authorize_identity(&auth_response.identity, &headers)?;
                            let principal = if auth_config.has_entitlements() {
                                auth_response.identity.principal().cloned()
                            } else {
                                None
                            };
                            Ok(ConnectionInitState::Initialized {
                                session,
                                headers,
                                principal,
                            })
                        }
                        ConnectionInitState::Initialized { .. } => {
                            Err(ConnectionInitError::AlreadyInitialized)
                        }
                    }
                })
            },
        )
        .await
}

/// Error types that may occur during connection initialization.
#[derive(Debug, thiserror::Error)]
pub enum ConnectionInitError {
    #[error("Connection already initialized")]
    AlreadyInitialized,
    #[error("Invalid header name: {0}")]
    InvalidHeaderName(#[from] http::header::InvalidHeaderName),
    #[error("Invalid header value: {0}")]
    InvalidHeaderValue(#[from] http::header::InvalidHeaderValue),
    #[error("AuthError: {0}")]
    Authn(#[from] AuthError),
    #[error("SessionError: {0}")]
    Session(#[from] SessionError),
}

impl tracing_util::TraceableError for ConnectionInitError {
    fn visibility(&self) -> tracing_util::ErrorVisibility {
        tracing_util::ErrorVisibility::User
    }
}

/// Parses headers from a given map of strings into an `http::HeaderMap`.
/// Returns a parsed header map or an error if the headers are invalid.
fn parse_headers(map: HashMap<String, String>) -> Result<http::HeaderMap, ConnectionInitError> {
    let mut headers = http::HeaderMap::new();
    for (key, value) in map {
        let header_name = http::HeaderName::from_bytes(key.as_bytes())?;
        let header_value = http::HeaderValue::from_str(&value)?;
        headers.insert(header_name, header_value);
    }
    Ok(headers)
}

/// Reuse only an unchanged binding. A changed list cannot be applied to an
/// already planned subscription. Require a new connection instead.
pub(super) async fn recheck<M: WebSocketMetrics>(
    connection: &ws::Connection<M>,
    request: &lang_graphql::http::RawRequest,
) -> bool {
    if !connection.context.auth_config.has_entitlements() {
        return true;
    }
    // Initialization is single-assignment. Snapshot only headers for I/O,
    // then compare against the original binding under a fresh read guard.
    let headers = match &*connection.protocol_init_state.read().await {
        ConnectionInitState::Initialized { headers, .. } => Some(headers.clone()),
        ConnectionInitState::NotInitialized => None,
    };
    let Some(headers) = headers else {
        connection.send(ws::Message::unauthorized()).await;
        return false;
    };
    let check = still_authorized(connection, &headers);
    let allowed = if connection.context.auth_config.audits_access() {
        let session = match &*connection.protocol_init_state.read().await {
            ConnectionInitState::Initialized { session, .. } => session.clone(),
            ConnectionInitState::NotInitialized => return false,
        };
        let context = &connection.context;
        let operation = Operation {
            metadata: context.metadata.clone(),
            schema: context.schema.clone(),
            headers: headers.clone(),
            session,
            request: request.clone(),
        };
        OPERATION.scope(operation, check).await
    } else {
        check.await
    };
    if allowed {
        return true;
    }
    connection.send(ws::Message::forbidden()).await;
    false
}

async fn still_authorized<M: WebSocketMetrics>(
    connection: &ws::Connection<M>,
    headers: &http::HeaderMap,
) -> bool {
    let context = &connection.context;
    let Ok(auth) = authenticate(
        headers,
        &context.http_context.client,
        &context.auth_config,
        &context.auth_mode_header,
    )
    .await
    else {
        return false;
    };
    let state = connection.protocol_init_state.read().await;
    let ConnectionInitState::Initialized {
        session,
        principal: Some(principal),
        ..
    } = &*state
    else {
        return false;
    };
    auth.identity.principal() == Some(principal)
        && authorize_identity(&auth.identity, headers).is_ok_and(|current| &current == session)
}

use std::sync::Arc;

struct Operation {
    metadata: Arc<metadata_resolve::Metadata>,
    schema: Arc<lang_graphql::schema::Schema<graphql_schema::GDS>>,
    headers: http::HeaderMap,
    session: Session,
    request: lang_graphql::http::RawRequest,
}

tokio::task_local! {
    static OPERATION: Operation;
}

/// Called only after successful resolution. Initialization has no operation.
pub fn access_models<T>(
    tags: impl FnOnce(&metadata_resolve::Metadata, &Session, Vec<Arc<metadata_resolve::Model>>) -> T,
) -> Option<T> {
    OPERATION
        .try_with(|op| {
            let query = graphql_frontend::parse_query(&op.request.query).ok()?;
            let normalized = graphql_frontend::normalize_request(
                &op.schema,
                &op.session,
                query,
                &op.request,
                &op.metadata.runtime_flags,
            )
            .ok()?;
            let ir = graphql_frontend::build_ir(
                &op.schema,
                &op.metadata,
                &op.session,
                &op.headers,
                &normalized,
            )
            .ok()?;
            let models = graphql_ir::get_all_usage_counts_in_query(&ir)
                .models_used
                .into_iter()
                .filter_map(|m| {
                    op.metadata
                        .models
                        .get(&m.model)
                        .map(|entry| entry.model.clone())
                })
                .collect();
            Some(tags(&op.metadata, &op.session, models))
        })
        .ok()
        .flatten()
}
