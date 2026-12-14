//! RFC 9728 discovery and Bearer challenges for HTTP MCP.
use open_dds::permissions::Role;
use std::{collections::HashMap, sync::Arc};

use authn_jwt::auth::ResourceError;
use axum::{
    Router,
    body::Bytes,
    extract::{Query, Request, State},
    http::{
        StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE},
    },
    middleware::{Next, from_fn_with_state},
    response::Response,
    routing::{MethodRouter, get},
};
use engine_types::{MiddlewareError, WithMiddlewareErrorConverter};
use tracing_util::{FutureExt, SpanVisibility};

use super::{EngineState, Session, owner, resolve_session};

const READ: &str = "mokeql:read";

/// Select the protected path once, at mount time. No extra middleware on ordinary MCP.
pub(super) fn routes<const OWNER: bool>(
    state: &EngineState,
    method: MethodRouter<EngineState>,
) -> Option<(Router<EngineState>, MethodRouter<EngineState>)> {
    let (policy, jwt) = state.auth_config.mcp_oauth()?;
    let resource = reqwest::Url::parse(&policy.resource).expect("validated resource");
    let path = format!("/.well-known/oauth-protected-resource{}", resource.path());
    let metadata = resource.join(&path).expect("absolute metadata path");
    let document = Bytes::from(serde_json::json!({
        "resource":policy.resource, "resource_name":"MokeQL", "authorization_servers":[jwt.issuer],
        "bearer_methods_supported":["header"],"scopes_supported":[READ]
    }).to_string());
    let router = Router::new().route(
        &path,
        get(move || async move { ([(CONTENT_TYPE, "application/json")], document) }),
    );
    let role_scopes = policy.role_scopes.as_ref().map(|entries| {
        entries
            .iter()
            .map(|entry| (entry.role.clone(), entry.scope.clone()))
            .collect()
    });
    let context = Arc::new(Protection {
        state: state.clone(),
        metadata,
        role_scopes,
    });
    let protected = crate::routes::scope_results(state, method)
        .route_layer(from_fn_with_state(context.clone(), check_session_scope))
        .route_layer(from_fn_with_state(
            WithMiddlewareErrorConverter::new((), |_| denied()),
            resolve_session,
        ))
        .route_layer(from_fn_with_state(context, authenticate::<OWNER>));
    Some((router, protected))
}

fn denied() -> Response {
    mcp::middleware_error_response(MiddlewareError {
        status: StatusCode::FORBIDDEN,
        is_internal: false,
        message: "Role denied".into(),
    })
}

struct Protection {
    state: EngineState,
    metadata: reqwest::Url,
    role_scopes: Option<HashMap<Role, String>>,
}

async fn authenticate<const OWNER: bool>(
    State(context): State<Arc<Protection>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Protection {
        state, metadata, ..
    } = context.as_ref();
    if request
        .headers()
        .get_all(AUTHORIZATION)
        .iter()
        .nth(1)
        .is_some()
        || (request.uri().query().is_some()
            && Query::<Vec<(String, String)>>::try_from_uri(request.uri()).map_or(true, |params| {
                params.iter().any(|(key, _)| key == "access_token")
            }))
    {
        return reject(metadata, Rejection::InvalidRequest);
    }
    let Some(header) = request.headers_mut().remove(AUTHORIZATION) else {
        return reject(metadata, Rejection::Missing);
    };
    let Some((scheme, token)) = header.to_str().ok().and_then(|v| v.split_once(' ')) else {
        return reject(metadata, Rejection::InvalidToken);
    };
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return reject(metadata, Rejection::InvalidToken);
    }
    let token = token.trim_start_matches(' ');
    let headers = request.headers();
    let verified = tracing_util::global_tracer()
        .in_span_async(
            "authentication_middleware",
            "Authentication middleware",
            SpanVisibility::Internal,
            || {
                Box::pin(state.auth_config.authenticate_mcp(
                    &state.http_context.client,
                    token,
                    headers,
                    |role, scope| check_scope(&context, role, scope),
                ))
            },
        )
        .await;
    let (auth, scope) = match verified {
        Ok(verified) => verified,
        Err(error @ (ResourceError::EntitlementDenied | ResourceError::EntitlementsTooLarge)) => {
            return mcp::middleware_error_response(MiddlewareError {
                status: StatusCode::FORBIDDEN,
                message: error.to_string(),
                is_internal: false,
            });
        }
        Err(ResourceError::InsufficientScope(required)) => {
            return reject(metadata, Rejection::Insufficient(&required));
        }
        Err(ResourceError::RoleDenied) => return denied(),
        Err(ResourceError::Unavailable) => {
            return mcp::middleware_error_response(MiddlewareError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                is_internal: true,
                message: "Verification keys unavailable".into(),
            });
        }
        Err(ResourceError::InvalidToken) => return reject(metadata, Rejection::InvalidToken),
    };
    if OWNER {
        request
            .extensions_mut()
            .insert(owner::Token::verified(token));
    }
    // Connector argument presets can forward request headers into the NDC body.
    request.headers_mut().remove(axum::http::header::COOKIE);
    request
        .headers_mut()
        .remove(axum::http::header::PROXY_AUTHORIZATION);
    request.extensions_mut().insert(Grant(scope));
    request.extensions_mut().insert(auth.identity);
    if auth.baggage.is_empty() {
        next.run(request).await
    } else {
        let context = tracing_util::current_context_with_merged_baggage(auth.baggage.into_iter());
        next.run(request).with_context(context).await
    }
}

enum Rejection<'a> {
    Missing,
    InvalidRequest,
    InvalidToken,
    Insufficient(&'a str),
}

fn reject(metadata: &reqwest::Url, reason: Rejection<'_>) -> Response {
    let (status, message, error, scope) = match reason {
        Rejection::Missing => (
            StatusCode::UNAUTHORIZED,
            "Bearer token required",
            None,
            READ,
        ),
        Rejection::InvalidRequest => (
            StatusCode::BAD_REQUEST,
            "Invalid bearer request",
            Some("invalid_request"),
            READ,
        ),
        Rejection::InvalidToken => (
            StatusCode::UNAUTHORIZED,
            "Invalid bearer token",
            Some("invalid_token"),
            READ,
        ),
        Rejection::Insufficient(required) => (
            StatusCode::FORBIDDEN,
            "Insufficient scope",
            Some("insufficient_scope"),
            required,
        ),
    };
    let mut response = mcp::middleware_error_response(MiddlewareError {
        status,
        is_internal: false,
        message: message.into(),
    });
    let mut value = format!(r#"Bearer resource_metadata="{metadata}", scope="{scope}""#);
    if let Some(code) = error {
        use std::fmt::Write as _;
        write!(value, r#", error="{code}""#).expect("writing a string");
    }
    response.headers_mut().insert(
        WWW_AUTHENTICATE,
        value.parse().expect("validated URL and scopes"),
    );
    response
}

fn check_scope(
    context: &Protection,
    role: &Role,
    scope: Option<&str>,
) -> Result<(), ResourceError> {
    let includes = |required: &str| {
        scope.is_some_and(|granted| granted.split(' ').any(|item| item == required))
    };
    let extra = if let Some(mappings) = &context.role_scopes {
        let Some(mapping) = mappings.get(role) else {
            return Err(ResourceError::RoleDenied);
        };
        Some(mapping.as_str()).filter(|s| *s != READ)
    } else {
        None
    };
    if !includes(READ) || extra.is_some_and(|s| !includes(s)) {
        let required = extra.map_or_else(|| READ.to_owned(), |scope| format!("{READ} {scope}"));
        return Err(ResourceError::InsufficientScope(required));
    }
    Ok(())
}

#[derive(Clone)]
struct Grant(Option<Arc<str>>);

// Keep the existing final check on the actual Session, including on routes
// without a provider. The earlier check avoids I/O on rejected credentials.
async fn check_session_scope(
    State(context): State<Arc<Protection>>,
    request: Request,
    next: Next,
) -> Response {
    let session = request
        .extensions()
        .get::<Session>()
        .expect("session resolved");
    let grant = request.extensions().get::<Grant>().expect("authenticated");
    match check_scope(&context, &session.role, grant.0.as_deref()) {
        Ok(()) => next.run(request).await,
        Err(ResourceError::InsufficientScope(required)) => {
            reject(&context.metadata, Rejection::Insufficient(&required))
        }
        Err(_) => denied(),
    }
}
