//! Read the generic envelope once and share both dispatchers and the
//! headerless tool-call path with HTTP.
use super::{
    Catalog, EngineContext, Era, HeaderMap, INVALID_PARAMS, LEGACY_PROTOCOL_VERSION, McpHeaders,
    PROTOCOL_VERSION, Rejection, Request, RpcError, Session, dispatch, envelope, error_bytes,
    legacy, read_request,
};
use bytes::Bytes;

/// Answer one JSON-RPC line for a fixed session. Notifications have no reply.
/// The caller owns line framing and flushing.
pub async fn handle_stdio(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,
    line: &[u8],
) -> Option<Bytes> {
    handle_stdio_line::<false>(catalog, engine, session, line).await
}

/// Select the refusal wording once at startup. Neither variant dispatches
/// private operations or includes them in the stdio catalog.
pub async fn handle_stdio_line<const PRIVATE_ERRORS: bool>(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,
    line: &[u8],
) -> Option<Bytes> {
    // With no headers this checks just the JSON-RPC envelope, including
    // notification and id rules. Modern metadata is checked below.
    let (request, arguments) = match read_request::<_, true>(&McpHeaders::default(), line, envelope)
    {
        Err(rejection) => return Some(error_bytes(rejection.id, &rejection.error).into()),
        Ok(read) => read?,
    };
    let era = match era(&request) {
        Ok(era) => era,
        Err(error) => return Some(error_bytes(Some(request.id), &error).into()),
    };
    if PRIVATE_ERRORS
        && request.method == "resources/read"
        && request
            .params
            .uri
            .as_deref()
            .is_some_and(|uri| uri.starts_with(super::working_sets::PREFIX))
    {
        return Some(
            error_bytes(
                Some(request.id),
                &RpcError::new(INVALID_PARAMS, super::working_sets::MISSING),
            )
            .into(),
        );
    }
    let response = if request.method == "tools/call" {
        legacy::call_response(
            catalog,
            engine,
            session,
            &HeaderMap::new(),
            &request,
            arguments,
            era,
        )
        .await
    } else if era == Era::Legacy {
        legacy::reply(catalog.role(&session.role), &request)
    } else {
        dispatch(catalog.role(&session.role), engine, session, &request).into_response(request.id)
    };
    // All bodies above are in-memory bytes or infallible prebuilt chunks.
    Some(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("in-memory MCP reply"),
    )
}

fn era(request: &Request<'_>) -> Result<Era, RpcError> {
    if request.method == "initialize" {
        return Ok(Era::Legacy);
    }
    let meta = request.params.meta.as_ref();
    let version = meta.and_then(|meta| meta.protocol_version.as_deref());
    let capabilities = meta.is_some_and(|meta| meta.client_capabilities);
    match version {
        Some(PROTOCOL_VERSION) if capabilities => Ok(Era::Modern),
        Some(PROTOCOL_VERSION) => Err(RpcError::new(INVALID_PARAMS, "Missing client capabilities")),
        Some(LEGACY_PROTOCOL_VERSION) => Ok(Era::Legacy),
        Some(other) => Err(Rejection::unsupported_version(other).error),
        None if capabilities || request.method == "server/discover" => {
            Err(RpcError::new(INVALID_PARAMS, "Missing protocol version"))
        }
        None => Ok(Era::Legacy),
    }
}
