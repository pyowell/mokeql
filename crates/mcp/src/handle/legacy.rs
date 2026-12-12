//! Legacy-era requests (dual-era, #94 and #106): MCP 2025-11-25 clients,
//! answered statelessly on the same `/mcp` (ADR 0016, Consequences; the
//! research note on 2026-07-28, section 2, "Legacy clients").
//!
//! A request is legacy when its `Mcp-Method` is `initialize`, when its
//! `MCP-Protocol-Version` is 2025-11-25, or when it has no `Mcp-Method` header
//! and its `MCP-Protocol-Version` is not 2026-07-28
//! ([`McpHeaders::legacy`]): the era is chosen from the request itself, never
//! from `clientInfo`. A 2026-07-28 request pays only that test.
//!
//! - Steps 5 and 6 are the modern ones ([`read_request`]). Step 4 is only that an
//!   `MCP-Protocol-Version`, when a request other than `initialize` sends one,
//!   is 2025-11-25 (`400`, `-32022`). There is no `_meta` and no `Mcp-Name`.
//! - `initialize` is the role's prebuilt 2025-11-25 result. No session id is
//!   issued, so every later request stands alone; GET and DELETE stay `405`.
//!   `notifications/initialized`, like any notification, is `202`. `ping` is
//!   `{}`.
//! - The lists and `resources/read` are the modern results' own members
//!   ([`Prebuilt::legacy_members`], a slice, never a copy): no `resultType`,
//!   `ttlMs`, `cacheScope` or `_meta`.
//! - `tools/call` takes its tool from `params.name` and its arguments from the
//!   envelope's raw `arguments` (no `Mcp-Name`, so no one-pass read), through
//!   the role's decoded-call cache, then is planned, executed and written as a
//!   2026-07-28 call is. Its result has no `resultType`, and its
//!   `structuredContent` is also copied, escaped, into one text block
//!   (`call.rs`), for clients that show the model only `content`.
//! - Every error from dispatch on is `200`: under 2025-11-25 a `404` tells a
//!   client that its session has expired.

use axum::body::Body;
use axum::response::Response;
use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde_json::value::RawValue;
use tracing_util::{SpanVisibility, Successful};

use super::{
    EngineContext, McpHeaders, PrebuiltReply, ReadCall, Reply, Request, Session, ToolCall,
    envelope, error_response, json_response, notification_response, prompt_reply, read_request,
};
use crate::call;
use crate::catalog::{Prebuilt, RoleCatalog};
use crate::decoded_calls::DecodedCalls;
use crate::jsonrpc::{Era, INVALID_PARAMS, RpcError, result_head};

/// Answers one legacy-era request.
pub(super) async fn response(
    catalog: &RoleCatalog,
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    mcp_headers: &McpHeaders<'_>,
    body: &[u8],
) -> Response {
    let (request, arguments) = match read_request::<_, true>(mcp_headers, body, envelope) {
        Err(rejection) => {
            return error_response(rejection.status, rejection.id, &rejection.error);
        }
        Ok(None) => return notification_response(),
        Ok(Some(read)) => read,
    };
    if request.method != "tools/call" {
        return reply(catalog, &request);
    }
    call_response(
        catalog,
        engine,
        session,
        headers,
        &request,
        arguments,
        Era::Legacy,
    )
    .await
}

pub(super) fn reply(catalog: &RoleCatalog, request: &Request<'_>) -> Response {
    match dispatch(catalog, request) {
        Ok(result) => result_response(request.id, result),
        Err(error) => error_response(StatusCode::OK, Some(request.id), &error),
    }
}

/// Transports without Mcp-Name resolve the tool from the envelope, in either era.
pub(super) async fn call_response(
    catalog: &RoleCatalog,
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    request: &Request<'_>,
    arguments: Option<&RawValue>,
    era: Era,
) -> Response {
    // The call's decode: its own span, under `mcp`, as for a 2026-07-28 call.
    let call = tracing_util::global_tracer()
        .in_span(
            "decode",
            "Decode the tool call",
            SpanVisibility::User,
            || Successful::new(tool_call(catalog, &catalog.calls, request, arguments)),
        )
        .into_inner();
    let Some((tool, call)) = call else {
        return error_response(
            StatusCode::OK,
            Some(request.id),
            &RpcError::new(INVALID_PARAMS, "Unknown tool"),
        );
    };
    let reply = match call {
        Err(error) => call::error_result(request.id, error.message(), era),
        Ok(call) => {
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

/// A legacy request read, and its tool call when it is a `tools/call` of a
/// listed tool: what [`response`] reads, in one function, for the decode
/// benches (`Catalog::read_legacy_tools_call`).
pub(super) fn read_call<'a>(
    catalog: &'a RoleCatalog,
    calls: &DecodedCalls,
    mcp_headers: &McpHeaders<'a>,
    body: &'a [u8],
) -> ReadCall<'a> {
    let Some((request, arguments)) = read_request::<_, true>(mcp_headers, body, envelope)? else {
        return Ok(None);
    };
    let call = if request.method == "tools/call" {
        tool_call(catalog, calls, &request, arguments)
    } else {
        None
    };
    Ok(Some((request, call)))
}

/// The listed tool `params.name` names, and its call from the role's
/// decoded-call cache, or decoded. The arguments are the envelope's raw
/// `arguments`, `{}` when they are missing or `null`, as for a 2026-07-28 call.
fn tool_call<'c>(
    catalog: &'c RoleCatalog,
    calls: &DecodedCalls,
    request: &Request<'_>,
    arguments: Option<&RawValue>,
) -> Option<ToolCall<'c>> {
    let (index, _, tool) = catalog.tools.get_full(request.params.name.as_deref()?)?;
    let arguments = arguments.map_or(&b"{}"[..], |arguments| arguments.get().as_bytes());
    Some((tool, calls.decode(index, tool, arguments)))
}

/// What dispatch answers a legacy request with.
enum LegacyResult {
    /// Request-local prompt reply, including the envelope.
    Rendered(Vec<u8>),
    /// A whole result object.
    Object(Bytes),
    /// A result's members, sent inside `{` and `}`.
    Members(Bytes),
}

/// Step 7 for a legacy request: the answer from the role's catalog, in
/// 2025-11-25's terms. `tools/call` never gets here.
fn dispatch(catalog: &RoleCatalog, request: &Request<'_>) -> Result<LegacyResult, RpcError> {
    let list = |prebuilt: &Prebuilt| {
        // No cursor was ever issued: every list is one page.
        if request.params.cursor {
            Err(RpcError::new(INVALID_PARAMS, "Invalid cursor"))
        } else {
            Ok(LegacyResult::Members(prebuilt.legacy_members()))
        }
    };
    match &*request.method {
        "initialize" => Ok(LegacyResult::Object(catalog.legacy_initialize.clone())),
        "ping" => Ok(LegacyResult::Object(Bytes::from_static(b"{}"))),
        "tools/list" => list(&catalog.tools_list),
        "resources/list" => list(&catalog.resources_list),
        "resources/templates/list" => list(&catalog.resource_templates),
        // A model the role cannot see has no card, so it is not found either.
        "resources/read" => request
            .params
            .uri
            .as_deref()
            .and_then(|uri| catalog.resources.get(uri))
            .map(|prebuilt| LegacyResult::Members(prebuilt.legacy_members()))
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "Resource not found")),
        // `server/discover`, `subscriptions/listen` and the 2025-11-25
        // methods MokeQL does not serve (`logging/setLevel`,
        // `resources/subscribe`, `completion/complete`).
        _ => match prompt_reply(catalog.prompts.as_deref(), request, Era::Legacy) {
            Reply::Result(prebuilt) => Ok(LegacyResult::Members(prebuilt.legacy_members())),
            Reply::Rendered(body) => Ok(LegacyResult::Rendered(body)),
            Reply::Error(error) => Err(error),
        },
    }
}

/// A legacy result in its reply: `200`, sent as chunks, so the prebuilt bytes
/// are never copied. No `ETag`: it names the 2026-07-28 bytes.
fn result_response(id: &RawValue, result: LegacyResult) -> Response {
    let (head, body, tail) = match result {
        LegacyResult::Rendered(body) => return super::rendered_response(body),
        LegacyResult::Object(object) => (result_head(id), object, &b"}"[..]),
        LegacyResult::Members(members) => {
            let mut head = result_head(id);
            head.push(b'{');
            (head, members, &b"}}"[..])
        }
    };
    let reply = PrebuiltReply::with_tail(head, body, tail);
    let length = reply.remaining;
    let mut response = Response::new(Body::new(reply));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    response
}
