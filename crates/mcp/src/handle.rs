//! The HTTP adapter of the request path (ADR 0016, "The request path, in order",
//! steps 4 to 8) and `dispatch`, which knows only JSON-RPC.

use std::borrow::Cow;
use std::sync::Arc;

use axum::body::Body;
use axum::response::Response;
use base64::Engine as _;
use bytes::Bytes;
use engine_types::MiddlewareError;
use hasura_authn_core::Session;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use http::{HeaderMap, HeaderValue, StatusCode};
use open_dds::permissions::Role;
use serde_json::json;
use serde_json::value::RawValue;

use crate::call::{self, CallBody, CallTool};
use crate::catalog::{Catalog, Prebuilt, RoleCatalog};
use crate::decode::{Decoded, ToolError};
use crate::decoded_calls::DecodedCalls;
use crate::jsonrpc::{
    Envelope, Era, HEADER_MISMATCH, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST,
    LEGACY_PROTOCOL_VERSION, METHOD_NOT_FOUND, OVERLOADED, PARSE_ERROR, PROTOCOL_VERSION, Params,
    ParamsRead, RpcError, SUPPORTED_VERSIONS, UNSUPPORTED_PROTOCOL_VERSION, error_bytes,
    is_valid_id, result_head,
};
use crate::settings::prompts::RolePrompts;
use crate::tools::CompiledTool;

mod access;
mod legacy;
pub(crate) mod stdio;
pub mod working_sets;

/// The MCP headers' names, lowercase as `HeaderMap` holds them.
pub(crate) const MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";
pub(crate) const MCP_METHOD: &str = "mcp-method";
pub(crate) const MCP_NAME: &str = "mcp-name";

/// The MCP headers of a request, each its first value, found in one pass over
/// the header map: cheaper than a hashed lookup per name, which a request
/// with `Mcp-Name` (`tools/call`, `resources/read`, `prompts/get`) would pay three times.
#[derive(Default)]
pub(crate) struct McpHeaders<'h> {
    version: Option<&'h HeaderValue>,
    method: Option<&'h HeaderValue>,
    name: Option<&'h HeaderValue>,
}

impl<'h> McpHeaders<'h> {
    #[allow(clippy::inline_always)] // the `tools/list` instruction count
    #[inline(always)]
    fn find(headers: &'h HeaderMap) -> Self {
        let mut found = Self::default();
        for (name, value) in headers {
            let slot = match name.as_str() {
                MCP_PROTOCOL_VERSION => &mut found.version,
                MCP_METHOD => &mut found.method,
                MCP_NAME => &mut found.name,
                _ => continue,
            };
            slot.get_or_insert(value);
        }
        found
    }

    /// Whether the request is legacy-era (dual-era, #106), from the request
    /// itself: an `initialize`, an `MCP-Protocol-Version` of 2025-11-25, or no
    /// `Mcp-Method` header and a version other than 2026-07-28 (or none). A
    /// 2025-11-25 client never needs `Mcp-Method`; a 2026-07-28 client always
    /// sends it, so a 2026-07-28 request missing one header still gets the
    /// modern `-32020`, and an unknown version with `Mcp-Method` the modern
    /// `-32022`.
    #[allow(clippy::inline_always)] // the `tools/list` instruction count
    #[inline(always)]
    fn legacy(&self) -> bool {
        let initialize = |method: &HeaderValue| method.as_bytes() == b"initialize";
        match self.version {
            Some(version) if version.as_bytes() == PROTOCOL_VERSION.as_bytes() => {
                self.method.is_some_and(initialize)
            }
            Some(version) if version.as_bytes() == LEGACY_PROTOCOL_VERSION.as_bytes() => true,
            _ => self.method.is_none_or(initialize),
        }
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
// Taking the body by value as ADR 0016 fixes the interface.
#[allow(clippy::needless_pass_by_value)]
pub async fn handle(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    let mcp_headers = McpHeaders::find(headers);
    if mcp_headers
        .method
        .is_some_and(|method| method.as_bytes() == b"tools/call")
    {
        // Boxed, so that `handle`'s own future stays as small as a list method
        // needs: the call's plan and execution live on the heap.
        return Box::pin(call_response(
            catalog,
            engine,
            session,
            headers,
            &mcp_headers,
            &body,
        ))
        .await;
    }
    if mcp_headers.legacy() {
        // Boxed and out of line, like a call: a 2026-07-28 request pays only
        // the test above for the legacy era.
        return Box::pin(legacy::response(
            catalog,
            engine,
            session,
            headers,
            &mcp_headers,
            &body,
        ))
        .await;
    }
    match read_request::<_, false>(&mcp_headers, &body, envelope) {
        Err(rejection) => error_response(rejection.status, rejection.id, &rejection.error),
        Ok(None) => notification_response(),
        Ok(Some((request, _))) => {
            let catalog = catalog.role(&session.role);
            // Without a visible prompt this remains an unknown method.
            if catalog.prompts.is_some()
                && request.method == "prompts/get"
                && let Err(rejection) =
                    check_name(&mcp_headers, request.id, request.params.name.as_deref())
            {
                return error_response(rejection.status, rejection.id, &rejection.error);
            }
            dispatch(catalog, engine, session, &request).into_response(request.id)
        }
    }
}

/// `tools/call`: the body read and its arguments decoded under the `decode`
/// span, then the call planned, executed and written (`call.rs`).
async fn call_response(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    mcp_headers: &McpHeaders<'_>,
    body: &[u8],
) -> Response {
    let role = catalog.role(&session.role);
    // The whole body is the call's decode: its own span, under `mcp`.
    let read = tracing_util::global_tracer()
        .in_span(
            "decode",
            "Decode the tool call",
            tracing_util::SpanVisibility::User,
            || tracing_util::Successful::new(read_call(role, &role.calls, mcp_headers, body)),
        )
        .into_inner();
    match read {
        Err(rejection) => error_response(rejection.status, rejection.id, &rejection.error),
        Ok(None) => notification_response(),
        Ok(Some((request, None))) => {
            reply_error(request.id, &RpcError::new(INVALID_PARAMS, "Unknown tool"))
        }
        Ok(Some((request, Some(tool_call)))) => {
            tool_response(
                catalog,
                engine,
                session,
                headers,
                &request,
                tool_call,
                Era::Modern,
            )
            .await
        }
    }
}

async fn tool_response(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    request: &Request<'_>,
    (tool, call): ToolCall<'_>,
    era: Era,
) -> Response {
    let reply = match call {
        Err(error) => call::error_result(request.id, error.message(), era),
        Ok(call) => {
            if let Some(cache) = &catalog.results
                && let Some(coverage) = cache.roots(tool, &call)
                && let Some(reply) = Box::pin(coverage.answer(
                    engine,
                    session,
                    headers,
                    request,
                    &call,
                    tool.row_bytes(),
                    era,
                ))
                .await
            {
                return reply;
            }
            call::call_tool(
                engine,
                session,
                headers,
                request.id,
                &call,
                tool.row_bytes(),
                era,
            )
            .await
        }
    };
    json_response(StatusCode::OK, reply, None)
}

/// `notifications/cancelled` and any other notification: accepted, no body.
fn notification_response() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::ACCEPTED;
    response
}

/// A JSON-RPC error from dispatch. The one whose HTTP status 2026-07-28 pins is
/// `METHOD_NOT_FOUND`; the others (unknown tool or resource, a cursor) are
/// answered with `200`.
fn reply_error(id: &RawValue, error: &RpcError) -> Response {
    let status = if error.code == METHOD_NOT_FOUND {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::OK
    };
    error_response(status, Some(id), error)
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

/// The `503` of admission control (ADR 0020, section 7) on `/mcp`: a JSON-RPC
/// error with no id and the code [`OVERLOADED`], under the error's status.
pub fn overloaded_response(error: MiddlewareError) -> Response {
    error_response(
        error.status,
        None,
        &RpcError::new(OVERLOADED, error.message),
    )
}

/// A request that passed every check up to dispatch.
pub(crate) struct Request<'a> {
    pub id: &'a RawValue,
    pub method: Cow<'a, str>,
    pub params: Params<'a>,
    /// A prompt-specific reader must distinguish omitted, null and repeated
    /// `arguments`, which the generic tool envelope treats alike.
    pub(crate) body: &'a [u8],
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

    /// `-32022`: `MCP-Protocol-Version` names a version this server does not
    /// serve in the request's era.
    fn unsupported_version(requested: &str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            id: None,
            error: RpcError::new(UNSUPPORTED_PROTOCOL_VERSION, "Unsupported protocol version")
                .with_data(json!({ "supported": SUPPORTED_VERSIONS, "requested": requested })),
        }
    }
}

/// A listed tool and its decoded arguments (or why they were refused).
type ToolCall<'a> = (&'a CompiledTool, Result<Arc<Decoded>, ToolError>);

/// What [`read_call`] gives: the request and its tool call, `None` for a
/// notification, or the rejection.
#[allow(clippy::type_complexity)]
type ReadCall<'a> = Result<Option<(Request<'a>, Option<ToolCall<'a>>)>, Rejection<'a>>;

/// Steps 4 to 6 for `tools/call`, with the call decoded: in one pass over the
/// body for the tool `Mcp-Name` names, its arguments from the role's
/// decoded-call cache or decoded, or, when that pass fails or names no listed
/// tool, through the generic path and then the tool named in the body (whose
/// name the checks made equal to `Mcp-Name`), decoded uncached. `None` for a
/// notification; a request with no tool names no listed tool.
fn read_call<'a>(
    catalog: &'a RoleCatalog,
    calls: &DecodedCalls,
    mcp_headers: &McpHeaders<'a>,
    body: &'a [u8],
) -> ReadCall<'a> {
    if let Some((index, _, tool)) = mcp_headers
        .name
        .and_then(mcp_name)
        .and_then(|name| catalog.tools.get_full(&*name))
        && let Some(call_body) = call::decode_body(body, CallTool { tool, index, calls })
    {
        let read = read_request::<_, false>(mcp_headers, body, |_| Ok(call_body))?;
        return Ok(read.map(|(request, call)| (request, call.map(|call| (tool, call)))));
    }
    let Some((request, arguments)) = read_request::<_, false>(mcp_headers, body, envelope)? else {
        return Ok(None);
    };
    let call = request
        .params
        .name
        .as_deref()
        .and_then(|name| catalog.tools.get(name))
        .map(|tool| {
            let arguments = arguments.map_or(&b"{}"[..], |arguments| arguments.get().as_bytes());
            (tool, tool.decode(arguments).map(Arc::new))
        });
    Ok(Some((request, call)))
}

/// What the `decode` span of a `tools/call` read: the body, checked and
/// decoded. Open for the decode benches (`iai_mcp_decode`'s `read_call`), and
/// dropped by them only after the count, as a request keeps it until its
/// reply is written.
#[doc(hidden)]
pub struct ToolsCallRead<'a>(ReadCall<'a>);

impl ToolsCallRead<'_> {
    /// Whether the body passed every check and its arguments decoded.
    pub fn decoded(&self) -> bool {
        self.decoded_call().is_some()
    }

    /// The decoded call, when the body passed every check and its arguments decoded.
    #[cfg(test)]
    pub(crate) fn call(&self) -> Option<Arc<Decoded>> {
        self.decoded_call().cloned()
    }

    fn decoded_call(&self) -> Option<&Arc<Decoded>> {
        match &self.0 {
            Ok(Some((_, Some((_, Ok(call)))))) => Some(call),
            _ => None,
        }
    }
}

impl Catalog {
    /// The `decode` span of `tools/call` for `role`: the MCP headers found, then
    /// [`read_call`]. ADR 0016's internal seam, open for the decode benches; not
    /// part of the engine's interface.
    #[doc(hidden)]
    pub fn read_tools_call<'a>(
        &'a self,
        role: &Role,
        headers: &'a HeaderMap,
        body: &'a [u8],
    ) -> ToolsCallRead<'a> {
        let catalog = self.role(role);
        ToolsCallRead(read_call(
            catalog,
            &catalog.calls,
            &McpHeaders::find(headers),
            body,
        ))
    }

    /// The `decode` span of a legacy-era `tools/call` for `role` (dual-era,
    /// #106): the body read by the generic envelope, then the tool `params.name`
    /// names and its call from the decoded-call cache, or decoded. Open for the
    /// decode benches; not part of the engine's interface.
    #[doc(hidden)]
    pub fn read_legacy_tools_call<'a>(
        &'a self,
        role: &Role,
        headers: &'a HeaderMap,
        body: &'a [u8],
    ) -> ToolsCallRead<'a> {
        let catalog = self.role(role);
        ToolsCallRead(legacy::read_call(
            catalog,
            &catalog.calls,
            &McpHeaders::find(headers),
            body,
        ))
    }

    /// [`Self::read_tools_call`] with no decoded-call cache: the uncached
    /// read, which the decode benches compare a hit and a miss with.
    #[doc(hidden)]
    pub fn read_tools_call_uncached<'a>(
        &'a self,
        role: &Role,
        headers: &'a HeaderMap,
        body: &'a [u8],
    ) -> ToolsCallRead<'a> {
        ToolsCallRead(read_call(
            self.role(role),
            &DecodedCalls::uncached(),
            &McpHeaders::find(headers),
            body,
        ))
    }
}

/// A body read for steps 5 and 6: the generic envelope, or a tool call's one
/// pass. Each is its own copy of `read_request`, so a list method pays nothing
/// for the tool call's decoded arguments.
trait ReadBody<'a> {
    /// What the body gives besides `Params`.
    type Extra;
    fn jsonrpc(&self) -> Option<&str>;
    fn id(&self) -> Option<&'a RawValue>;
    fn take_method(&mut self) -> Option<Cow<'a, str>>;
    fn params(self, id: &'a RawValue) -> Result<(Params<'a>, Self::Extra), Rejection<'a>>;
}

/// The generic envelope, `params` read in the same pass: what is wrong with
/// them is answered after the method checks, and a tool call's `arguments`
/// come raw beside them. Inlined, like the two below, so that a list method's
/// read compiles to one function, as it did before tool calls (the
/// instruction-count gate's `tools/list`).
#[allow(clippy::inline_always)] // the `tools/list` instruction count
#[inline(always)]
fn envelope(body: &[u8]) -> Result<Envelope<'_>, Rejection<'_>> {
    serde_json::from_slice(body).map_err(|error| {
        if error.is_data() {
            Rejection::bad_request(None, INVALID_REQUEST, "Invalid JSON-RPC request")
        } else {
            Rejection::bad_request(None, PARSE_ERROR, "Parse error")
        }
    })
}

impl<'a> ReadBody<'a> for Envelope<'a> {
    type Extra = Option<&'a RawValue>;
    fn jsonrpc(&self) -> Option<&str> {
        self.jsonrpc.as_deref()
    }
    fn id(&self) -> Option<&'a RawValue> {
        self.id
    }
    fn take_method(&mut self) -> Option<Cow<'a, str>> {
        self.method.take()
    }
    #[allow(clippy::inline_always)] // the `tools/list` instruction count
    #[inline(always)]
    fn params(self, id: &'a RawValue) -> Result<(Params<'a>, Self::Extra), Rejection<'a>> {
        match self.params {
            None => Ok((Params::default(), None)),
            Some(ParamsRead::Object { params, arguments }) => Ok((params, arguments)),
            Some(ParamsRead::Invalid) => Err(Rejection::bad_request(
                Some(id),
                INVALID_PARAMS,
                "Invalid params",
            )),
            Some(ParamsRead::NotObject) => Err(Rejection::bad_request(
                Some(id),
                INVALID_PARAMS,
                "params must be an object",
            )),
        }
    }
}

impl<'a> ReadBody<'a> for CallBody<'a> {
    type Extra = Option<Result<Arc<Decoded>, ToolError>>;
    fn jsonrpc(&self) -> Option<&str> {
        self.jsonrpc.as_deref()
    }
    fn id(&self) -> Option<&'a RawValue> {
        self.id
    }
    fn take_method(&mut self) -> Option<Cow<'a, str>> {
        self.method.take()
    }
    fn params(self, _id: &'a RawValue) -> Result<(Params<'a>, Self::Extra), Rejection<'a>> {
        Ok(match self.params {
            None => (Params::default(), None),
            Some(params) => (
                Params {
                    meta: params.meta,
                    cursor: params.cursor.is_some(),
                    name: params.name,
                    uri: params.uri,
                },
                Some(params.call),
            ),
        })
    }
}

/// An exact match already proves the version is ASCII. Only unexpected
/// values need a scan to distinguish malformed from unsupported versions.
#[inline]
fn version_header<'a>(
    value: &'a HeaderValue,
    expected: &'static str,
) -> Result<&'a str, http::header::ToStrError> {
    if value.as_bytes() == expected.as_bytes() {
        Ok(expected)
    } else {
        value.to_str()
    }
}

/// Steps 4 to 6: the MCP headers, then the body, then `_meta`. Only borrowed `&str`
/// and `&RawValue` are kept; nothing allocates except on the error paths (and a
/// string with escapes, or a base64 `Mcp-Name`). `None` for a notification.
///
/// `LEGACY` is the request's era (dual-era, #106), a constant, so the
/// 2026-07-28 copy of this function has none of the legacy checks: a legacy
/// request has no 2026-07-28 headers, `_meta` or `Mcp-Name` to check, and its
/// `MCP-Protocol-Version`, when it sends one on a request other than
/// `initialize`, must be 2025-11-25.
fn read_request<'a, B: ReadBody<'a>, const LEGACY: bool>(
    mcp_headers: &McpHeaders<'a>,
    body: &'a [u8],
    read: impl FnOnce(&'a [u8]) -> Result<B, Rejection<'a>>,
) -> Result<Option<(Request<'a>, B::Extra)>, Rejection<'a>> {
    // Step 4: the headers every 2026-07-28 POST must carry, and the version.
    let mut method_header = None;
    if LEGACY {
        // Only an `initialize` comes here with `Mcp-Method`.
        if let Some(value) = mcp_headers.method {
            let Ok(value) = value.to_str() else {
                return Err(Rejection::missing_header(
                    "Missing or malformed Mcp-Method header",
                ));
            };
            method_header = Some(value);
        }
    } else {
        let Some(header) = mcp_headers
            .version
            .and_then(|value| version_header(value, PROTOCOL_VERSION).ok())
        else {
            return Err(Rejection::missing_header(
                "Missing or malformed MCP-Protocol-Version header",
            ));
        };
        let Some(header_method) = mcp_headers.method.and_then(|value| value.to_str().ok()) else {
            return Err(Rejection::missing_header(
                "Missing or malformed Mcp-Method header",
            ));
        };
        if header != PROTOCOL_VERSION {
            return Err(Rejection::unsupported_version(header));
        }
        method_header = Some(header_method);
    }

    // Step 5: one JSON-RPC request or notification.
    if body.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'[') {
        return Err(Rejection::bad_request(
            None,
            INVALID_REQUEST,
            "Batches are not supported",
        ));
    }
    let mut read = read(body)?;
    let id = match read.id() {
        Some(id) if !is_valid_id(id) => {
            return Err(Rejection::bad_request(
                None,
                INVALID_REQUEST,
                "The request id must be a string or a number",
            ));
        }
        id => id,
    };
    if read.jsonrpc() != Some("2.0") {
        return Err(Rejection::bad_request(
            id,
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }
    let Some(method) = read.take_method() else {
        return Err(Rejection::bad_request(
            id,
            INVALID_REQUEST,
            "Missing method",
        ));
    };
    if let Some(method_header) = method_header
        && method != method_header
    {
        return Err(Rejection::bad_request(
            id,
            HEADER_MISMATCH,
            "Mcp-Method does not match the body's method",
        ));
    }
    if LEGACY && method != "initialize" {
        match mcp_headers
            .version
            .map(|value| version_header(value, LEGACY_PROTOCOL_VERSION))
        {
            None | Some(Ok(LEGACY_PROTOCOL_VERSION)) => {}
            Some(Ok(requested)) => return Err(Rejection::unsupported_version(requested)),
            Some(Err(_)) => {
                return Err(Rejection::missing_header(
                    "Missing or malformed MCP-Protocol-Version header",
                ));
            }
        }
    }

    // Step 6: a notification is accepted as it is.
    let Some(id) = id else {
        return Ok(None);
    };

    let (params, extra) = read.params(id)?;
    if LEGACY {
        return Ok(Some((
            Request {
                id,
                method,
                params,
                body,
            },
            extra,
        )));
    }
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
    if !meta.client_capabilities {
        return Err(Rejection::bad_request(
            Some(id),
            INVALID_PARAMS,
            "Missing params._meta[\"io.modelcontextprotocol/clientCapabilities\"]",
        ));
    }
    if &**meta_version != PROTOCOL_VERSION {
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
        check_name(mcp_headers, id, body_name.as_deref())?;
    }

    Ok(Some((
        Request {
            id,
            method,
            params,
            body,
        },
        extra,
    )))
}

fn check_name<'a>(
    headers: &McpHeaders<'_>,
    id: &'a RawValue,
    body_name: Option<&str>,
) -> Result<(), Rejection<'a>> {
    let Some(header_name) = headers.name.and_then(mcp_name) else {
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
    if header_name != body_name {
        return Err(Rejection::bad_request(
            Some(id),
            HEADER_MISMATCH,
            "Mcp-Name does not match the body",
        ));
    }
    Ok(())
}

/// Step 7: the answer from the role's catalog. Only JSON-RPC: the HTTP adapter
/// (and stdio) turns it into a response. `tools/call` never gets
/// here: `call_response` answers it.
pub(crate) fn dispatch<'c>(
    catalog: &'c RoleCatalog,
    _engine: EngineContext<'_>,
    _session: &Session,
    request: &Request<'_>,
) -> Reply<'c> {
    match &*request.method {
        "server/discover" => Reply::Result(&catalog.discover),
        "tools/list" => list(&catalog.tools_list, request.params.cursor),
        "resources/list" => list(&catalog.resources_list, request.params.cursor),
        "resources/templates/list" => list(&catalog.resource_templates, request.params.cursor),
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
        // `ping` and `subscriptions/listen` among them. `initialize` is always
        // legacy-era (`handle/legacy.rs`).
        _ => prompt_reply(catalog.prompts.as_deref(), request, Era::Modern),
    }
}

fn list(prebuilt: &Prebuilt, cursor: bool) -> Reply<'_> {
    // No cursor was ever issued: every list is one page.
    if cursor {
        Reply::Error(RpcError::new(INVALID_PARAMS, "Invalid cursor"))
    } else {
        Reply::Result(prebuilt)
    }
}

/// Shared by both eras and transports. Without a visible prompt the
/// methods remain unknown, just as on a server without AgentPrompt.
fn prompt_reply<'c>(
    prompts: Option<&'c RolePrompts>,
    request: &Request<'_>,
    era: Era,
) -> Reply<'c> {
    let params = &request.params;
    match (&*request.method, prompts) {
        ("prompts/list", Some(prompts)) => list(&prompts.list, params.cursor),
        ("prompts/get", Some(prompts)) => prompts
            .get(params.name.as_deref(), request.body, request.id, era)
            .map_or_else(Reply::Error, Reply::Rendered),
        (
            "skills/list",
            Some(RolePrompts {
                skills: Some(skills),
                ..
            }),
        ) => list(&skills.list, params.cursor),
        (
            "skills/get",
            Some(RolePrompts {
                skills: Some(skills),
                ..
            }),
        ) => match params.uri.as_deref().and_then(|uri| skills.by_uri.get(uri)) {
            Some(skill) => Reply::Result(skill),
            None => Reply::Error(RpcError::new(INVALID_PARAMS, "Skill not found")),
        },
        _ => Reply::Error(
            RpcError::new(METHOD_NOT_FOUND, "Method not found").with_data(supported_versions()),
        ),
    }
}

/// What dispatch answers.
pub(crate) enum Reply<'c> {
    Result(&'c Prebuilt),
    Rendered(Vec<u8>),
    Error(RpcError),
}

impl Reply<'_> {
    #[inline]
    fn into_response(self, id: &RawValue) -> Response {
        match self {
            Self::Result(prebuilt) => prebuilt_response(id, prebuilt),
            Self::Rendered(body) => rendered_response(body),
            Self::Error(error) => reply_error(id, &error),
        }
    }
}

fn rendered_response(body: Vec<u8>) -> Response {
    let mut response = json_response(StatusCode::OK, body, None);
    response.headers_mut().insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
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

pub(crate) fn json_response(
    status: StatusCode,
    body: Vec<u8>,
    etag: Option<&HeaderValue>,
) -> Response {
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

pub(crate) fn cached_response(id: &RawValue, era: Era, reply: mokeql_cache::Reply) -> Response {
    use mokeql_cache::{Bypass, Status};
    use std::io::Write as _;
    let status = match reply.status {
        Status::Hit => "hit",
        Status::Miss => "miss",
        Status::Bypass(Bypass::MissingHeader) => "bypass;reason=missing-header",
        Status::Bypass(Bypass::TooLarge) => "bypass;reason=too-large",
        Status::Bypass(Bypass::Capacity) => "bypass;reason=capacity",
        Status::Bypass(Bypass::NoCache) => "bypass;reason=no-cache",
        Status::Bypass(Bypass::NoEpoch) => "bypass;reason=no-epoch",
        Status::Bypass(Bypass::Superseded) => "bypass;reason=superseded",
        Status::Bypass(Bypass::InvalidKey) => "bypass;reason=invalid-key",
        Status::Bypass(Bypass::Error) => "bypass;reason=error",
        Status::Bypass(Bypass::Partial) => "bypass;reason=partial",
    };
    tracing_util::set_attribute_on_active_span(
        tracing_util::AttributeVisibility::Internal,
        "mokeql.cache",
        status,
    );
    let age = reply.age.as_secs();
    let mut head = result_head(id);
    let body = if matches!(
        reply.status,
        Status::Bypass(Bypass::Error | Bypass::Partial)
    ) {
        let message = std::str::from_utf8(&reply.body).expect("tool error message");
        Bytes::from(call::error_body(None, message, era))
    } else {
        reply.body
    };
    write!(
        head,
        r#"{{"_meta":{{"cache":{{"status":"{status}","age":{age}}}}},"#
    )
    .unwrap();
    // The _meta prefix opened the result object already.
    debug_assert_eq!(body.first(), Some(&b'{'));
    let chunks = PrebuiltReply::new(head, body.slice(1..));
    let length = chunks.remaining;
    let mut response = Response::new(Body::new(chunks));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(mokeql_brand::CACHE_HEADER, HeaderValue::from_static(status));
    headers.insert(http::header::AGE, HeaderValue::from(age));
    let control = format!("private, max-age={}", reply.ttl.as_secs());
    headers.insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_str(&control).unwrap(),
    );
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
        Self::with_tail(head, body, b"}")
    }

    /// `head`, `body`, then `tail`, which closes what `head` opened.
    #[inline]
    fn with_tail(head: Vec<u8>, body: Bytes, tail: &'static [u8]) -> Self {
        let remaining = (head.len() + body.len() + tail.len()) as u64;
        Self {
            chunks: [
                Some(Bytes::from(head)),
                Some(body),
                Some(Bytes::from_static(tail)),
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

#[cfg(test)]
mod prompt_tests {
    use super::*;
    use crate::McpSettings;
    use serde_json::Value;

    /// Exercise the shared JSON-RPC dispatcher with neither transport,
    /// engine context, connector nor session.
    #[test]
    fn dispatch_prompts_and_skills_from_one_role_catalog() {
        let graph = open_dds::Metadata::from_json_str(include_str!(
            "../../engine/tests/mokeql_names/metadata.json"
        ))
        .unwrap();
        let (metadata, _) = metadata_resolve::resolve(
            graph,
            &metadata_resolve::configuration::Configuration::default(),
        )
        .unwrap();
        let mut settings = McpSettings::default();
        let role = Role::new("editor");
        Arc::make_mut(&mut settings.prompts)
            .compile(
                "guide".into(),
                "An introduction.".into(),
                std::iter::once(("extra".into(), "string".into(), false)),
                "Start.{{extra}}",
                [role.clone()].into(),
            )
            .unwrap();
        let (catalog, _) = Catalog::new(&metadata, &settings);
        let dispatch = |role: &Role, era: Era, method: &str, params: Value| {
            let body = serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":47,"method":method,"params":params
            }))
            .unwrap();
            let Ok(Some((request, _))) =
                read_request::<_, true>(&McpHeaders::default(), &body, envelope)
            else {
                panic!("valid request")
            };
            match prompt_reply(catalog.role(role).prompts.as_deref(), &request, era) {
                Reply::Result(result) => serde_json::from_slice::<Value>(&result.body).unwrap(),
                Reply::Rendered(bytes) => {
                    serde_json::from_slice::<Value>(&bytes).unwrap()["result"].take()
                }
                Reply::Error(error) => json!(error.code),
            }
        };
        for era in [Era::Modern, Era::Legacy] {
            let list = dispatch(&role, era, "prompts/list", json!({}));
            assert_eq!(list["prompts"][0]["name"], "guide");
            let get = dispatch(
                &role,
                era,
                "prompts/get",
                json!({"name":"guide","arguments":{"extra":" Next."}}),
            );
            assert_eq!(get["messages"][0]["content"]["text"], "Start. Next.");
            let skills = dispatch(&role, era, "skills/list", json!({}));
            let skill = dispatch(
                &role,
                era,
                "skills/get",
                json!({"uri":"skill://guide/SKILL.md"}),
            );
            assert_eq!(skill["skill"]["uri"], "skill://guide/SKILL.md");
            assert_eq!(skills["skills"][0], skill["skill"]);
            for method in ["prompts/list", "prompts/get", "skills/list", "skills/get"] {
                assert_eq!(
                    dispatch(&Role::new("user"), era, method, json!({"name":"guide"})),
                    METHOD_NOT_FOUND
                );
            }
        }
    }
}
