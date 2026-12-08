//! The HTTP adapter of the request path (ADR 0016, "The request path, in order",
//! steps 4 to 8) and `dispatch`, which knows only JSON-RPC.

use std::borrow::Cow;

use axum::body::Body;
use axum::response::Response;
use base64::Engine as _;
use bytes::Bytes;
use engine_types::MiddlewareError;
use hasura_authn_core::Session;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde_json::json;
use serde_json::value::RawValue;

use crate::catalog::{Catalog, Prebuilt, RoleCatalog};
use crate::jsonrpc::{
    Envelope, HEADER_MISMATCH, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND,
    PARSE_ERROR, PROTOCOL_VERSION, Params, RpcError, SUPPORTED_VERSIONS,
    UNSUPPORTED_PROTOCOL_VERSION, error_bytes, is_object, is_valid_id, result_head,
};

/// The MCP headers of a request, each its first value, found in one pass over
/// the header map: cheaper than a hashed lookup per name, which a request
/// with `Mcp-Name` (`tools/call`, `resources/read`) would pay three times.
#[derive(Default)]
struct McpHeaders<'h> {
    version: Option<&'h HeaderValue>,
    method: Option<&'h HeaderValue>,
    name: Option<&'h HeaderValue>,
}

impl<'h> McpHeaders<'h> {
    fn find(headers: &'h HeaderMap) -> Self {
        let mut found = Self::default();
        for (name, value) in headers {
            let slot = match name.as_str() {
                "mcp-protocol-version" => &mut found.version,
                "mcp-method" => &mut found.method,
                "mcp-name" => &mut found.name,
                _ => continue,
            };
            slot.get_or_insert(value);
        }
        found
    }
}

/// How a header value that cannot travel bare arrives: `=?base64?<base64>?=`.
const BASE64_PREFIX: &str = "=?base64?";
const BASE64_SUFFIX: &str = "?=";

/// What a request borrows from the engine state. `EngineState` itself never crosses
/// the seam. Plugin configs are read from `metadata.plugin_configs`.
#[derive(Clone, Copy)]
pub struct EngineContext<'a> {
    pub metadata: &'a metadata_resolve::Metadata,
    pub http_context: &'a engine_types::HttpContext,
    pub expose_internal_errors: engine_types::ExposeInternalErrors,
}

/// Answers one POST to `/mcp` for an already resolved session. Never fails: every
/// error is a response, with `Content-Type` and an exact `Content-Length`.
// Async and taking the body by value as ADR 0016 fixes the interface: `tools/call`
// (#98) awaits planning and execution here.
#[allow(clippy::unused_async, clippy::needless_pass_by_value)]
pub async fn handle(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    match read_request(headers, &body) {
        Err(rejection) => error_response(rejection.status, rejection.id, &rejection.error),
        Ok(Incoming::Notification) => {
            // `notifications/cancelled` and any other notification: accepted, no body.
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::ACCEPTED;
            response
        }
        Ok(Incoming::Request(request)) => {
            match dispatch(catalog.role(&session.role), engine, session, &request) {
                Reply::Result(prebuilt) => prebuilt_response(request.id, prebuilt),
                Reply::Error(error) => {
                    // The one JSON-RPC error whose HTTP status 2026-07-28 pins; the
                    // others from dispatch (unknown tool or resource, a cursor) are
                    // answered with `200`.
                    let status = if error.code == METHOD_NOT_FOUND {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::OK
                    };
                    error_response(status, Some(request.id), &error)
                }
            }
        }
    }
}

/// The converter given to `WithMiddlewareErrorConverter` for the auth layers on
/// `/mcp`: a JSON-RPC error with no id, under the middleware's status.
/// Phase 4 adds `WWW-Authenticate: Bearer resource_metadata="…"` here.
pub fn middleware_error_response(error: MiddlewareError) -> Response {
    let rpc_error = if error.is_internal {
        RpcError::new(INTERNAL_ERROR, "Internal error")
    } else {
        RpcError::new(INVALID_REQUEST, error.message)
    };
    error_response(error.status, None, &rpc_error)
}

/// A request that passed every check up to dispatch.
pub(crate) struct Request<'a> {
    pub id: &'a RawValue,
    pub method: Cow<'a, str>,
    pub params: Params<'a>,
}

enum Incoming<'a> {
    Request(Request<'a>),
    Notification,
}

/// A request refused before dispatch.
struct Rejection<'a> {
    status: StatusCode,
    id: Option<&'a RawValue>,
    error: RpcError,
}

impl<'a> Rejection<'a> {
    fn bad_request(id: Option<&'a RawValue>, code: i32, message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            id,
            error: RpcError::new(code, message),
        }
    }

    fn missing_header(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            id: None,
            error: RpcError::new(HEADER_MISMATCH, message).with_data(supported_versions()),
        }
    }
}

/// Steps 4 to 6: the MCP headers, then the body, then `_meta`. Only borrowed `&str`
/// and `&RawValue` are read; nothing allocates except on the error paths (and a
/// string with escapes, or a base64 `Mcp-Name`).
fn read_request<'a>(headers: &HeaderMap, body: &'a [u8]) -> Result<Incoming<'a>, Rejection<'a>> {
    // Step 4: the headers every POST must carry, and the version.
    // A client of 2025-11-25 or older sends neither header, so these errors name the
    // supported versions, as 2026-07-28 asks of an answer to its `initialize`.
    let mcp_headers = McpHeaders::find(headers);
    let Some(version) = mcp_headers.version.and_then(|value| value.to_str().ok()) else {
        return Err(Rejection::missing_header(
            "Missing or malformed MCP-Protocol-Version header",
        ));
    };
    let Some(method_header) = mcp_headers.method.and_then(|value| value.to_str().ok()) else {
        return Err(Rejection::missing_header(
            "Missing or malformed Mcp-Method header",
        ));
    };
    if version != PROTOCOL_VERSION {
        return Err(Rejection {
            status: StatusCode::BAD_REQUEST,
            id: None,
            error: RpcError::new(UNSUPPORTED_PROTOCOL_VERSION, "Unsupported protocol version")
                .with_data(json!({ "supported": SUPPORTED_VERSIONS, "requested": version })),
        });
    }

    // Step 5: one JSON-RPC request or notification.
    if body.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'[') {
        return Err(Rejection::bad_request(
            None,
            INVALID_REQUEST,
            "Batches are not supported",
        ));
    }
    let envelope: Envelope<'a> = serde_json::from_slice(body).map_err(|error| {
        if error.is_data() {
            Rejection::bad_request(None, INVALID_REQUEST, "Invalid JSON-RPC request")
        } else {
            Rejection::bad_request(None, PARSE_ERROR, "Parse error")
        }
    })?;
    let id = match envelope.id {
        Some(id) if !is_valid_id(id) => {
            return Err(Rejection::bad_request(
                None,
                INVALID_REQUEST,
                "The request id must be a string or a number",
            ));
        }
        id => id,
    };
    if envelope.jsonrpc.as_deref() != Some("2.0") {
        return Err(Rejection::bad_request(
            id,
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }
    let Some(method) = envelope.method else {
        return Err(Rejection::bad_request(
            id,
            INVALID_REQUEST,
            "Missing method",
        ));
    };
    if method != method_header {
        return Err(Rejection::bad_request(
            id,
            HEADER_MISMATCH,
            "Mcp-Method does not match the body's method",
        ));
    }

    // Step 6: a notification is accepted as it is.
    let Some(id) = id else {
        return Ok(Incoming::Notification);
    };

    let params: Params<'a> = match envelope.params {
        None => Params::default(),
        Some(params) if is_object(params) => serde_json::from_str(params.get())
            .map_err(|_| Rejection::bad_request(Some(id), INVALID_PARAMS, "Invalid params"))?,
        Some(_) => {
            return Err(Rejection::bad_request(
                Some(id),
                INVALID_PARAMS,
                "params must be an object",
            ));
        }
    };
    let Some(meta) = &params.meta else {
        return Err(Rejection::bad_request(
            Some(id),
            INVALID_PARAMS,
            "Missing params._meta",
        ));
    };
    let Some(meta_version) = &meta.protocol_version else {
        return Err(Rejection::bad_request(
            Some(id),
            INVALID_PARAMS,
            "Missing params._meta[\"io.modelcontextprotocol/protocolVersion\"]",
        ));
    };
    if !meta.client_capabilities.is_some_and(is_object) {
        return Err(Rejection::bad_request(
            Some(id),
            INVALID_PARAMS,
            "Missing params._meta[\"io.modelcontextprotocol/clientCapabilities\"]",
        ));
    }
    if &**meta_version != version {
        return Err(Rejection::bad_request(
            Some(id),
            HEADER_MISMATCH,
            "MCP-Protocol-Version does not match params._meta",
        ));
    }

    // `Mcp-Name` mirrors `params.name` or `params.uri`.
    let named = match &*method {
        "tools/call" => Some(&params.name),
        "resources/read" => Some(&params.uri),
        _ => None,
    };
    if let Some(body_name) = named {
        let Some(header_name) = mcp_headers.name.and_then(mcp_name) else {
            return Err(Rejection::bad_request(
                Some(id),
                HEADER_MISMATCH,
                "Missing or malformed Mcp-Name header",
            ));
        };
        let Some(body_name) = body_name else {
            return Err(Rejection::bad_request(
                Some(id),
                INVALID_PARAMS,
                "Missing params.name or params.uri",
            ));
        };
        if header_name != *body_name {
            return Err(Rejection::bad_request(
                Some(id),
                HEADER_MISMATCH,
                "Mcp-Name does not match the body",
            ));
        }
    }

    Ok(Incoming::Request(Request { id, method, params }))
}

/// Step 7: the answer from the role's catalog. Only JSON-RPC: the HTTP adapter
/// (and, from phase 4, stdio) turns it into a response.
pub(crate) fn dispatch<'c>(
    catalog: &'c RoleCatalog,
    _engine: EngineContext<'_>,
    _session: &Session,
    request: &Request<'_>,
) -> Reply<'c> {
    let list = |prebuilt: &'c Prebuilt| -> Reply<'c> {
        // No cursor was ever issued: every list is one page.
        if request.params.cursor.is_some() {
            Reply::Error(RpcError::new(INVALID_PARAMS, "Invalid cursor"))
        } else {
            Reply::Result(prebuilt)
        }
    };
    match &*request.method {
        "server/discover" => Reply::Result(&catalog.discover),
        "tools/list" => list(&catalog.tools_list),
        "resources/list" => list(&catalog.resources_list),
        "resources/templates/list" => list(&catalog.resource_templates),
        // Listed tools are decoded and called from #97 and #98.
        "tools/call" => Reply::Error(RpcError::new(
            INVALID_PARAMS,
            match request.params.name.as_deref() {
                Some(name) if catalog.tools.contains_key(name) => "Tool calls are not served yet",
                _ => "Unknown tool",
            },
        )),
        // A model the role cannot see has no card, so it is not found either.
        "resources/read" => match request
            .params
            .uri
            .as_deref()
            .and_then(|uri| catalog.resources.get(uri))
        {
            Some(prebuilt) => Reply::Result(prebuilt),
            None => Reply::Error(RpcError::new(INVALID_PARAMS, "Resource not found")),
        },
        // `initialize`, `ping` and `subscriptions/listen` among them.
        _ => Reply::Error(
            RpcError::new(METHOD_NOT_FOUND, "Method not found").with_data(supported_versions()),
        ),
    }
}

/// What dispatch answers.
pub(crate) enum Reply<'c> {
    Result(&'c Prebuilt),
    Error(RpcError),
}

/// `{"supported": [...]}`, the versions this server serves.
fn supported_versions() -> serde_json::Value {
    json!({ "supported": SUPPORTED_VERSIONS })
}

/// `Mcp-Name`, base64-decoded when it arrives as `=?base64?…?=`.
fn mcp_name(value: &HeaderValue) -> Option<Cow<'_, str>> {
    let value = value.to_str().ok()?;
    match value
        .strip_prefix(BASE64_PREFIX)
        .and_then(|rest| rest.strip_suffix(BASE64_SUFFIX))
    {
        Some(encoded) => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()?;
            String::from_utf8(bytes).ok().map(Cow::Owned)
        }
        None => Some(Cow::Borrowed(value)),
    }
}

pub(crate) fn error_response(
    status: StatusCode,
    id: Option<&RawValue>,
    error: &RpcError,
) -> Response {
    json_response(status, error_bytes(id, error), None)
}

fn json_response(status: StatusCode, body: Vec<u8>, etag: Option<&HeaderValue>) -> Response {
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    if let Some(etag) = etag {
        headers.insert(ETAG, etag.clone());
    }
    response
}

/// A prebuilt result in its reply: `200`, with the prebuilt body's `ETag`.
fn prebuilt_response(id: &RawValue, prebuilt: &Prebuilt) -> Response {
    let reply = PrebuiltReply::new(result_head(id), prebuilt.body.clone());
    let length = reply.remaining;
    let mut response = Response::new(Body::new(reply));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(ETAG, prebuilt.etag.clone());
    response
}

/// A reply around a prebuilt result, sent as three chunks: the envelope up to
/// `"result":`, the prebuilt body (a reference count, never a copy, so the cost
/// of a reply does not grow with the list) and the closing `}`. Its size is
/// exact, so `Content-Length` is known.
struct PrebuiltReply {
    chunks: [Option<Bytes>; 3],
    next: usize,
    remaining: u64,
}

impl PrebuiltReply {
    fn new(head: Vec<u8>, body: Bytes) -> Self {
        let remaining = (head.len() + body.len() + 1) as u64;
        Self {
            chunks: [
                Some(Bytes::from(head)),
                Some(body),
                Some(Bytes::from_static(b"}")),
            ],
            next: 0,
            remaining,
        }
    }
}

impl http_body::Body for PrebuiltReply {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let this = &mut *self;
        while this.next < this.chunks.len() {
            let chunk = this.chunks[this.next].take();
            this.next += 1;
            if let Some(chunk) = chunk.filter(|chunk| !chunk.is_empty()) {
                this.remaining -= chunk.len() as u64;
                return std::task::Poll::Ready(Some(Ok(http_body::Frame::data(chunk))));
            }
        }
        std::task::Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.remaining == 0
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.remaining)
    }
}
