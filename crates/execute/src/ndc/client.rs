// MokeQL modified this upstream file: reads the connector response body in its own span, apart from decoding it, and decodes query responses with raw leaves (ADR 0014 step 2); joins identical /query requests in flight (request coalescing)
pub mod leases;
use std::{borrow::Cow, fmt, sync::Arc};

use bytes::Bytes;
use coalesce::Role;
use coalesce::ndc::{NdcFlightError, NdcFlightOutput, NdcFlights, NdcKey};

use metadata_resolve::data_connectors::NdcVersion;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use thiserror::Error;

use rowset_writer::RawResponse;
use tokio_util::io::StreamReader;
use tracing_util::{AttributeVisibility, FutureExt as _, SpanVisibility, Successful};

use super::{
    NdcErrorResponse, NdcExplainResponse, NdcMutationRequest, NdcMutationResponse, NdcQueryRequest,
    NdcQueryResponse, limits,
};

// Add the new type imports
use ndc_models::{
    RelationalDeleteRequest, RelationalDeleteResponse, RelationalInsertRequest,
    RelationalInsertResponse, RelationalUpdateRequest, RelationalUpdateResponse,
};

use futures::TryStreamExt;
use tokio_stream::{Stream, StreamExt};

/// Error type for the NDC API client interactions
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "request to connector failed with status code {status_code}: {0}",
        status_code = .0.status().map_or_else(|| "N/A".to_string(), |s| s.to_string()) 
    )]
    Reqwest(#[from] reqwest::Error),

    #[error("unable to decode JSON response from connector: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("UTF-8 error: {0}")]
    Utf8Error(#[from] std::string::FromUtf8Error),

    #[error("IO error: {0}")]
    IOError(#[from] std::io::Error),

    #[error("invalid connector base URL")]
    InvalidBaseURL,

    #[error("invalid header value characters: {0}")]
    InvalidHeaderValue(#[from] reqwest::header::InvalidHeaderValue),

    #[error("response received from connector is too large: {0}")]
    ResponseTooLarge(String),

    #[error("{0}")]
    Connector(ConnectorError),

    #[error("invalid connector error: {0}")]
    InvalidConnector(InvalidConnectorError),

    #[error("Error while executing pre ndc request plugin: {0}")]
    PreNdcRequestPluginError(#[from] pre_ndc_request_plugin::execute::Error),

    #[error("Error while executing pre ndc response plugin: {0}")]
    PreNdcResponsePluginError(#[from] pre_ndc_response_plugin::execute::Error),

    /// An error of a `/query` request made through a flight (request coalescing) that cannot be
    /// cloned for each waiter, the leader included: the shared error, with the same message.
    #[error("{0}")]
    Joined(NdcFlightError),
}

impl tracing_util::TraceableError for Error {
    fn visibility(&self) -> tracing_util::ErrorVisibility {
        match self {
            // Invalid connector errors with 5xx status codes are considered user errors
            // (connector implementation issues, not engine issues)
            Self::InvalidConnector(InvalidConnectorError { status, .. })
                if status.is_server_error() =>
            {
                tracing_util::ErrorVisibility::User
            }

            // TODO some of these other cases seem like User errors also...

            // All other errors are internal
            _ => tracing_util::ErrorVisibility::Internal,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConnectorError {
    pub status: reqwest::StatusCode,
    pub error_response: NdcErrorResponse,
}

impl ConnectorError {
    fn display_message(&self) -> Option<String> {
        let details = self.error_response.details();
        if let Some(cause) = details.get("cause").and_then(|v| v.as_str()) {
            return Some(cause.to_string());
        }
        if let Some(msg) = details.as_str() {
            return Some(msg.to_string());
        }
        None
    }
}

impl fmt::Display for ConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(msg) = self.display_message() {
            write!(f, "{msg}")
        } else {
            write!(
                f,
                "connector error: connector returned status code {status} with message: {}, details: {}",
                self.error_response.message(),
                self.error_response.details(),
                status = self.status
            )
        }
    }
}

impl std::error::Error for ConnectorError {}

#[derive(Debug, Clone, Error)]
#[error("invalid connector error with status {status} and {content}")]
pub struct InvalidConnectorError {
    pub status: reqwest::StatusCode,
    pub content: serde_json::Value,
}

/// Configuration for the API client
/// Contains all the information necessary to perform requests.
#[derive(Debug, Clone)]
pub struct Configuration<'s> {
    pub base_path: &'s reqwest::Url,
    pub client: reqwest::Client,
    pub headers: Cow<'s, HeaderMap<HeaderValue>>,
    pub response_size_limit: Option<usize>,
    /// The flights identical `/query` requests join; `None` sends every request on its own.
    /// Only `/query` reads it (docs/adr/0018-request-coalescing-at-the-connector-client.md).
    pub flights: Option<&'s Arc<NdcFlights>>,
}

/// POST on /query/explain endpoint
///
/// <https://hasura.github.io/ndc-spec/specification/explain.html?highlight=%2Fexplain#request>
pub(crate) async fn explain_query_post(
    configuration: Configuration<'_>,
    query_request: &NdcQueryRequest,
) -> Result<NdcExplainResponse, Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "explain_query_post",
            "Post explain query",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["query", "explain"])?;
                    let response_size_limit = configuration.response_size_limit;

                    match query_request {
                        NdcQueryRequest::V01(req) => {
                            let request = construct_request(
                                configuration,
                                NdcVersion::V01,
                                reqwest::Method::POST,
                                url,
                                |r| r.json(req),
                            );
                            let response = execute_request(
                                request,
                                response_size_limit,
                                NdcErrorResponse::V01,
                            )
                            .await?;
                            Ok(NdcExplainResponse::V01(response))
                        }
                        NdcQueryRequest::V02(req) => {
                            let request = construct_request(
                                configuration,
                                NdcVersion::V02,
                                reqwest::Method::POST,
                                url,
                                |r| r.json(req),
                            );
                            let response = execute_request(
                                request,
                                response_size_limit,
                                NdcErrorResponse::V02,
                            )
                            .await?;
                            Ok(NdcExplainResponse::V02(response))
                        }
                    }
                })
            },
        )
        .await
}

/// POST on /mutation/explain endpoint
///
/// <https://hasura.github.io/ndc-spec/specification/explain.html?highlight=%2Fexplain#request-1>
pub(crate) async fn explain_mutation_post(
    configuration: Configuration<'_>,
    mutation_request: &NdcMutationRequest,
) -> Result<NdcExplainResponse, Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "explain_mutation_post",
            "Post explain mutation",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["mutation", "explain"])?;
                    let response_size_limit = configuration.response_size_limit;

                    match mutation_request {
                        NdcMutationRequest::V01(req) => {
                            let request = construct_request(
                                configuration,
                                NdcVersion::V01,
                                reqwest::Method::POST,
                                url,
                                |r| r.json(req),
                            );
                            let response = execute_request(
                                request,
                                response_size_limit,
                                NdcErrorResponse::V01,
                            )
                            .await?;
                            Ok(NdcExplainResponse::V01(response))
                        }
                        NdcMutationRequest::V02(req) => {
                            let request = construct_request(
                                configuration,
                                NdcVersion::V02,
                                reqwest::Method::POST,
                                url,
                                |r| r.json(req),
                            );
                            let response = execute_request(
                                request,
                                response_size_limit,
                                NdcErrorResponse::V02,
                            )
                            .await?;
                            Ok(NdcExplainResponse::V02(response))
                        }
                    }
                })
            },
        )
        .await
}

/// POST on /mutation endpoint
///
/// <https://hasura.github.io/ndc-spec/specification/mutations/index.html>
pub(crate) async fn mutation_post(
    configuration: Configuration<'_>,
    mutation_request: &NdcMutationRequest,
) -> Result<NdcMutationResponse, Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "mutation_post",
            "Post request for mutation",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["mutation"])?;
                    let response_size_limit = configuration.response_size_limit;

                    match mutation_request {
                        NdcMutationRequest::V01(req) => {
                            let request = construct_request(
                                configuration,
                                NdcVersion::V01,
                                reqwest::Method::POST,
                                url,
                                |r| r.json(req),
                            );
                            let response = execute_request(
                                request,
                                response_size_limit,
                                NdcErrorResponse::V01,
                            )
                            .await?;
                            Ok(NdcMutationResponse::V01(response))
                        }
                        NdcMutationRequest::V02(req) => {
                            let request = construct_request(
                                configuration,
                                NdcVersion::V02,
                                reqwest::Method::POST,
                                url,
                                |r| r.json(req),
                            );
                            let response = execute_request(
                                request,
                                response_size_limit,
                                NdcErrorResponse::V02,
                            )
                            .await?;
                            Ok(NdcMutationResponse::V02(response))
                        }
                    }
                })
            },
        )
        .await
}

/// POST on /query endpoint
///
/// <https://hasura.github.io/ndc-spec/specification/queries/index.html>
///
/// With [`Configuration::flights`], a request whose connector request is the same as one in
/// flight waits for that one's response body instead of sending its own; each request still
/// decodes its own copy.
pub(crate) async fn query_post(
    configuration: Configuration<'_>,
    query_request: &NdcQueryRequest,
) -> Result<NdcQueryResponse, Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "query_post",
            "Post request for query",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let body = query_body(configuration, query_request).await?;
                    match query_request {
                        NdcQueryRequest::V01(_) => {
                            Ok(NdcQueryResponse::V01(deserialize_response(&body)?))
                        }
                        NdcQueryRequest::V02(_) => {
                            Ok(NdcQueryResponse::V02(deserialize_response(&body)?))
                        }
                    }
                })
            },
        )
        .await
}

/// Typed and raw decoders can share a flight. Each decodes the bytes independently.
async fn query_body(
    configuration: Configuration<'_>,
    query_request: &NdcQueryRequest,
) -> Result<Bytes, Error> {
    let url = append_path(configuration.base_path, &["query"])?;
    match query_request {
        NdcQueryRequest::V01(req) => {
            send_query(
                configuration,
                NdcVersion::V01,
                url,
                serde_json::to_vec(req)?.into(),
                NdcErrorResponse::V01,
            )
            .await
        }
        NdcQueryRequest::V02(req) => {
            send_query(
                configuration,
                NdcVersion::V02,
                url,
                serde_json::to_vec(req)?.into(),
                NdcErrorResponse::V02,
            )
            .await
        }
    }
}

/// Sends a `/query` request whose body is `body` and reads its response body, or joins the
/// flight of an identical request.
async fn send_query<TResponseError, F>(
    configuration: Configuration<'_>,
    ndc_version: NdcVersion,
    url: reqwest::Url,
    body: Bytes,
    to_error: F,
) -> Result<Bytes, Error>
where
    TResponseError: DeserializeOwned + Send + 'static,
    F: FnOnce(TResponseError) -> NdcErrorResponse + Send + 'static,
{
    let response_size_limit = configuration.response_size_limit;
    let flights = configuration.flights;
    // The same bytes and content type `.json(req)` sends, serialized once, so that the
    // coalescing key can share them.
    let request_body = body.clone();
    let Prepared { base, builder } = construct_request(
        configuration,
        ndc_version,
        reqwest::Method::POST,
        url,
        |r| {
            r.header(
                reqwest::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )
            .body(request_body)
        },
    );
    let (client, request) = builder.build_split();

    let Some(flights) = flights else {
        return send_and_read(base, client, request, response_size_limit, to_error).await;
    };
    let request = request?;
    let key = NdcKey::new(
        flights.epoch(),
        request.url().as_str(),
        request.headers(),
        &tracing_util::get_trace_headers(),
        body,
    );
    // The flight runs in the context of the request that starts it, whichever request polls
    // it: its spans and `Server-Timing` stages are the leader's.
    let context = tracing_util::Context::current();
    let leader_trace_id = tracing_util::get_active_span(|span| {
        u128::from_be_bytes(span.span_context().trace_id().to_bytes())
    });
    let (flight, role) = flights.flight(key, move || {
        let base = base.clone();
        async move {
            let body = send_and_read(&base, client, Ok(request), response_size_limit, to_error)
                .await
                .map_err(|error| NdcFlightError(Arc::new(error)));
            NdcFlightOutput {
                body,
                leader_trace_id,
            }
        }
        .with_context(context)
    });
    match role {
        Role::Led => flight.await.body.map_err(rebuild_error),
        Role::Joined => {
            tracing_util::global_tracer()
                .in_span_async(
                    "join_ndc_flight",
                    "Wait for an identical connector request in flight",
                    SpanVisibility::Internal,
                    || {
                        Box::pin(async {
                            let output = flight.await;
                            tracing_util::set_attribute_on_active_span(
                                AttributeVisibility::Default,
                                "mokeql.leader_trace_id",
                                format!("{:032x}", output.leader_trace_id),
                            );
                            output.body.map_err(rebuild_error)
                        })
                    },
                )
                .await
        }
    }
}

/// Each waiter's own error, from a flight's shared one: the connector's errors as themselves,
/// so that their status and details still reach the client, and the rest as [`Error::Joined`].
fn rebuild_error(error: NdcFlightError) -> Error {
    match error.0.downcast_ref::<Error>() {
        Some(Error::Connector(connector_error)) => Error::Connector(connector_error.clone()),
        Some(Error::InvalidConnector(invalid)) => Error::InvalidConnector(invalid.clone()),
        Some(Error::ResponseTooLarge(message)) => Error::ResponseTooLarge(message.clone()),
        _ => Error::Joined(error),
    }
}

/// POST on undocumented /query/rel endpoint
pub async fn query_relational_post(
    configuration: Configuration<'_>,
    request: &ndc_models::RelationalQuery,
) -> Result<ndc_models::RelationalQueryResponse, Error> {
    let tracer = tracing_util::global_tracer();

    tracer
        .in_span_async(
            "query_rel_post",
            "Post relation for query",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["query", "relational"])?;
                    let response_size_limit = configuration.response_size_limit;

                    let request = construct_request(
                        configuration,
                        NdcVersion::V02,
                        reqwest::Method::POST,
                        url,
                        |r| r.json(request),
                    );
                    let response =
                        execute_request(request, response_size_limit, NdcErrorResponse::V02)
                            .await?;
                    Ok(response)
                })
            },
        )
        .await
}

/// POST on /mutation/rel/insert endpoint
///
/// Sends a relational insert request to the connector
pub async fn mutation_relational_insert_post(
    configuration: Configuration<'_>,
    request: &RelationalInsertRequest,
) -> Result<RelationalInsertResponse, Error> {
    let tracer = tracing_util::global_tracer();

    tracer
        .in_span_async(
            "mutation_rel_insert_post",
            "Post relational insert mutation",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["mutation", "rel", "insert"])?;
                    let response_size_limit = configuration.response_size_limit;

                    let request = construct_request(
                        configuration,
                        NdcVersion::V02,
                        reqwest::Method::POST,
                        url,
                        |r| r.json(request),
                    );
                    let response =
                        execute_request(request, response_size_limit, NdcErrorResponse::V02)
                            .await?;
                    Ok(response)
                })
            },
        )
        .await
}

/// POST on /mutation/rel/update endpoint
///
/// Sends a relational update request to the connector
pub async fn mutation_relational_update_post(
    configuration: Configuration<'_>,
    request: &RelationalUpdateRequest,
) -> Result<RelationalUpdateResponse, Error> {
    let tracer = tracing_util::global_tracer();

    tracer
        .in_span_async(
            "mutation_rel_update_post",
            "Post relational update mutation",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["mutation", "rel", "update"])?;
                    let response_size_limit = configuration.response_size_limit;

                    let request = construct_request(
                        configuration,
                        NdcVersion::V02,
                        reqwest::Method::POST,
                        url,
                        |r| r.json(request),
                    );
                    let response =
                        execute_request(request, response_size_limit, NdcErrorResponse::V02)
                            .await?;
                    Ok(response)
                })
            },
        )
        .await
}

/// POST on /mutation/rel/delete endpoint
///
/// Sends a relational delete request to the connector
pub async fn mutation_relational_delete_post(
    configuration: Configuration<'_>,
    request: &RelationalDeleteRequest,
) -> Result<RelationalDeleteResponse, Error> {
    let tracer = tracing_util::global_tracer();

    tracer
        .in_span_async(
            "mutation_rel_delete_post",
            "Post relational delete mutation",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let url = append_path(configuration.base_path, &["mutation", "rel", "delete"])?;
                    let response_size_limit = configuration.response_size_limit;

                    let request = construct_request(
                        configuration,
                        NdcVersion::V02,
                        reqwest::Method::POST,
                        url,
                        |r| r.json(request),
                    );
                    let response =
                        execute_request(request, response_size_limit, NdcErrorResponse::V02)
                            .await?;
                    Ok(response)
                })
            },
        )
        .await
}

pub async fn query_relational_stream(
    configuration: Configuration<'_>,
    request: &ndc_models::RelationalQuery,
) -> Result<impl Stream<Item = Result<Vec<serde_json::Value>, Error>> + use<>, Error> {
    let tracer = tracing_util::global_tracer();

    tracer
        .in_span_async(
            "query_rel_stream",
            "Stream relational query",
            SpanVisibility::Internal,
            move || {
                Box::pin(async move {
                    let url =
                        append_path(configuration.base_path, &["query", "relational", "stream"])?;

                    let Prepared { base, builder } = construct_request(
                        configuration,
                        NdcVersion::V02,
                        reqwest::Method::POST,
                        url,
                        |r| r.json(request),
                    );

                    let (client, request) = builder.build_split();
                    let (response, permit) = send_request(base, client, request).await?;

                    if !response.status().is_success() {
                        return Err(Error::Connector(ConnectorError {
                            status: response.status(),
                            error_response: NdcErrorResponse::V02(
                                read_error(response, permit).await?,
                            ),
                        }));
                    }
                    let byte_stream = permit
                        .until_eof(response.bytes_stream())
                        .map_err(std::io::Error::other);
                    let reader = StreamReader::new(byte_stream);
                    let lines = tokio_util::codec::FramedRead::new(
                        reader,
                        tokio_util::codec::LinesCodec::new(),
                    );
                    let parsed_stream = lines.map(
                        |line_result: Result<String, tokio_util::codec::LinesCodecError>| {
                            let line = line_result
                                .map_err(|e| Error::IOError(std::io::Error::other(e)))?;
                            if line.is_empty() {
                                return Ok(Vec::new());
                            }
                            // Check for JSON-encoded error lines (e.g. [500, "big internal error"])
                            if let Some(connector_error) = parse_ndjson_error_line(&line) {
                                return Err(Error::Connector(connector_error));
                            }
                            serde_json::from_str::<Vec<serde_json::Value>>(&line)
                                .map_err(Error::Serde)
                        },
                    );
                    Ok(parsed_stream)
                })
            },
        )
        .await
}

/// Parse a line from an NDJSON stream that represents a connector error.
///
/// Connectors may emit error lines as JSON arrays `[<status_code>, "<message>"]`
/// (e.g. `[500, "big internal error"]`). This function detects such lines and
/// converts them into a `ConnectorError` with the appropriate HTTP status code.
fn parse_ndjson_error_line(line: &str) -> Option<ConnectorError> {
    let parsed: (u16, String) = serde_json::from_str(line).ok()?;
    let status = reqwest::StatusCode::from_u16(parsed.0).ok()?;
    if status.is_success() {
        return None;
    }
    Some(ConnectorError {
        status,
        error_response: NdcErrorResponse::V02(ndc_models::ErrorResponse {
            message: parsed.1,
            details: serde_json::Value::Null,
        }),
    })
}

// Private utility functions

/// Append a path to a URL
fn append_path(url: &reqwest::Url, path: &[&str]) -> Result<reqwest::Url, Error> {
    let mut url = url.clone();
    url.path_segments_mut()
        .map_err(|()| Error::InvalidBaseURL)?
        .pop_if_empty()
        .extend(path);
    Ok(url)
}

struct Prepared<'a> {
    base: &'a reqwest::Url,
    builder: reqwest::RequestBuilder,
}

fn construct_request(
    configuration: Configuration<'_>,
    ndc_version: NdcVersion,
    method: reqwest::Method,
    url: reqwest::Url,
    modify: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> Prepared<'_> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span(
            "construct_request",
            "Construct request",
            SpanVisibility::Internal,
            || {
                let mut request_builder = configuration.client.request(method, url);
                // Apply customizations
                request_builder = modify(request_builder);
                // Set headers from configuration
                request_builder = request_builder.headers(configuration.headers.into_owned());
                // Set X-Hasura-NDC-Version
                let version = match ndc_version {
                    NdcVersion::V01 => "0.1.0",
                    NdcVersion::V02 => "0.2.0",
                };
                request_builder = request_builder.header(ndc_models::VERSION_HEADER_NAME, version);
                // Return the prepared request
                Successful::new(Prepared {
                    base: configuration.base_path,
                    builder: request_builder,
                })
            },
        )
        .into_inner()
}

/// POST on /query endpoint, decoded with raw leaves (ADR 0014 step 2): the
/// buffered body is kept, and each column value is its byte range in it. A
/// body the raw decode refuses is decoded typed, for the typed decode's
/// result or its error.
pub(crate) async fn query_post_raw(
    configuration: Configuration<'_>,
    query_request: &NdcQueryRequest,
) -> Result<RawResponse, Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "query_post",
            "Post request for query",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let body = query_body(configuration, query_request).await?;
                    tracer.in_span(
                        "deserialize_response",
                        "Deserialize response",
                        SpanVisibility::Internal,
                        || decode_query_response(query_request, &body),
                    )
                })
            },
        )
        .await
}

fn decode_query_response(
    query_request: &NdcQueryRequest,
    body: &bytes::Bytes,
) -> Result<RawResponse, Error> {
    if let Ok(response) = RawResponse::decode(body.clone()) {
        return Ok(response);
    }
    let response = match query_request {
        NdcQueryRequest::V01(_) => NdcQueryResponse::V01(serde_json::from_slice(body)?),
        NdcQueryRequest::V02(_) => NdcQueryResponse::V02(serde_json::from_slice(body)?),
    };
    Ok(response.into_raw())
}

/// Execute a request and deserialize the JSON response
async fn execute_request<TResponse, TResponseError, F>(
    request: Prepared<'_>,
    response_size_limit: Option<usize>,
    to_error: F,
) -> Result<TResponse, Error>
where
    TResponse: DeserializeOwned,
    TResponseError: DeserializeOwned,
    F: FnOnce(TResponseError) -> NdcErrorResponse + Send,
{
    let (client, built) = request.builder.build_split();
    let body = send_and_read(request.base, client, built, response_size_limit, to_error).await?;
    deserialize_response(&body)
}

/// Wait inside connector time, after request construction and flight selection.
async fn send_request(
    base: &reqwest::Url,
    client: reqwest::Client,
    request: Result<reqwest::Request, reqwest::Error>,
) -> Result<(reqwest::Response, limits::Permit), Error> {
    tracing_util::global_tracer()
        .in_span_async(
            "send_request",
            "Send request",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let mut request = request?;
                    // We inject the trace headers here so they are a child of this span.
                    request
                        .headers_mut()
                        .extend(tracing_util::get_trace_headers());
                    let permit = limits::acquire(base).await;
                    let response = client.execute(request).await?;
                    Ok::<_, Error>((response, permit))
                })
            },
        )
        .await
}

async fn send_and_read<TResponseError, F>(
    base: &reqwest::Url,
    client: reqwest::Client,
    request: Result<reqwest::Request, reqwest::Error>,
    response_size_limit: Option<usize>,
    to_error: F,
) -> Result<Bytes, Error>
where
    TResponseError: DeserializeOwned,
    F: FnOnce(TResponseError) -> NdcErrorResponse + Send,
{
    let (response, permit) = send_request(base, client, request).await?;

    // Connector network time ends when the whole body is read (and decompressed); decoding
    // it is a span of its own, so the two can be told apart. An error response is read and
    // decoded here, as it was before the split.
    tracing_util::global_tracer()
        .in_span_async(
            "read_response_body",
            "Read the response body",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let response_status = response.status();
                    if !response_status.is_client_error() && !response_status.is_server_error() {
                        match response_size_limit {
                            None => response.bytes().await.map_err(Error::from),
                            Some(size_limit) => {
                                read_body_with_size_limit(response, size_limit).await
                            }
                        }
                    } else {
                        let body = read_error(response, permit).await;
                        Err(construct_error(response_status, body, to_error))
                    }
                })
            },
        )
        .await
}

/// Decodes a connector response body.
fn deserialize_response<TResponse: DeserializeOwned>(body: &[u8]) -> Result<TResponse, Error> {
    tracing_util::global_tracer().in_span(
        "deserialize_response",
        "Deserialize response",
        SpanVisibility::Internal,
        || serde_json::from_slice(body).map_err(Error::from),
    )
}

/// Keep reqwest's JSON error type for streaming callers, but release the
/// connector before decoding the buffered bytes.
async fn read_error<T: DeserializeOwned>(
    response: reqwest::Response,
    permit: limits::Permit,
) -> Result<T, reqwest::Error> {
    let body = response.bytes().await?;
    drop(permit);
    reqwest::Response::from(http::Response::new(body))
        .json()
        .await
}

/// Build an error from the response status and content
fn construct_error<TResponseError, F>(
    status: reqwest::StatusCode,
    body: Result<serde_json::Value, reqwest::Error>,
    to_error: F,
) -> Error
where
    TResponseError: DeserializeOwned,
    F: FnOnce(TResponseError) -> NdcErrorResponse,
{
    match body {
        Ok(body) => match TResponseError::deserialize(&body) {
            Ok(error_response) => {
                let connector_error = ConnectorError {
                    status,
                    error_response: to_error(error_response),
                };
                Error::Connector(connector_error)
            }
            // If we can't read the error response, respond as-is.
            Err(_) => Error::InvalidConnector(InvalidConnectorError {
                status,
                content: body,
            }),
        },
        // If we can't even parse the JSON response, drop it.
        Err(_) => Error::InvalidConnector(InvalidConnectorError {
            status,
            content: serde_json::Value::Null,
        }),
    }
}

/// Read the body of a response from an NDC request, applying the size limit
async fn read_body_with_size_limit(
    response: reqwest::Response,
    size_limit: usize,
) -> Result<bytes::Bytes, Error> {
    if let Some(content_length) = &response.content_length() {
        // Check with content length
        if *content_length > size_limit as u64 {
            Err(Error::ResponseTooLarge(format!(
                "Received content length {content_length} exceeds the limit {size_limit}"
            )))
        } else {
            Ok(response.bytes().await?)
        }
    } else {
        // If no content length found, then check chunk-by-chunk
        read_body_by_chunks_with_size_limit(response, size_limit).await
    }
}

/// Read the body by chunks. For each chunk consumed, check if the total size exceeds the limit.
///
/// This logic is separated in a function to allow testing.
async fn read_body_by_chunks_with_size_limit(
    response: reqwest::Response,
    size_limit: usize,
) -> Result<bytes::Bytes, Error> {
    let mut size = 0;
    let mut buf = bytes::BytesMut::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await? {
        size += chunk.len();
        if size > size_limit {
            return Err(Error::ResponseTooLarge(format!(
                "Size exceeds the limit {size_limit}"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}

#[cfg(test)]
mod tests {
    use super::append_path;

    #[test]
    fn test_append_path() {
        let url = reqwest::Url::parse("http://hasura.io").unwrap();
        let path = "capabilities";
        let result = append_path(&url, &[path]).unwrap();
        assert_eq!(result.as_str(), "http://hasura.io/capabilities");
    }

    #[test]
    fn test_append_path_with_trailing_slash() {
        let url = reqwest::Url::parse("http://hasura.io/").unwrap();
        let path = "capabilities";
        let result = append_path(&url, &[path]).unwrap();
        assert_eq!(result.as_str(), "http://hasura.io/capabilities");
    }

    #[test]
    fn test_append_path_with_non_empty_path() {
        let url = reqwest::Url::parse("http://hasura.io/ndc").unwrap();
        let path = "capabilities";
        let result = append_path(&url, &[path]).unwrap();
        assert_eq!(result.as_str(), "http://hasura.io/ndc/capabilities");
    }

    #[test]
    fn test_append_path_with_non_empty_path_and_trailing_slash() {
        let url = reqwest::Url::parse("http://hasura.io/ndc/").unwrap();
        let path = "capabilities";
        let result = append_path(&url, &[path]).unwrap();
        assert_eq!(result.as_str(), "http://hasura.io/ndc/capabilities");
    }

    #[test]
    fn test_append_paths() {
        let url = reqwest::Url::parse("http://hasura.io/ndc/").unwrap();
        let paths = ["query", "explain"];
        let result = append_path(&url, &paths).unwrap();
        assert_eq!(result.as_str(), "http://hasura.io/ndc/query/explain");
    }

    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn test_content_length() {
        let mut server = mockito::Server::new_async().await;
        let test_api = server
            .mock("GET", "/test")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"message": "hello"}"#)
            .create();
        let response = reqwest::get(server.url() + "/test").await.unwrap();
        test_api.assert();
        let err = super::read_body_with_size_limit(response, 10)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "response received from connector is too large: Received content length 20 exceeds the limit 10"
        );
    }

    #[tokio::test]
    async fn test_chunk_by_chunk() {
        let mut server = mockito::Server::new_async().await;
        let test_api = server
            .mock("GET", "/test")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"message": "hello"}"#)
            .create();
        let response = reqwest::get(server.url() + "/test").await.unwrap();
        test_api.assert();
        let err = super::read_body_by_chunks_with_size_limit(response, 5)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "response received from connector is too large: Size exceeds the limit 5"
        );
    }

    #[tokio::test]
    async fn test_success() {
        let json = serde_json::json!(
            [
                {"name": "Alice"},
                {"name": "Bob"},
                {"name": "Charlie"}
            ]
        );
        let mut server = mockito::Server::new_async().await;
        let test_api = server
            .mock("GET", "/test")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(serde_json::to_vec(&json).unwrap())
            .create();
        let response = reqwest::get(server.url() + "/test").await.unwrap();
        test_api.assert();
        let body = super::read_body_with_size_limit(response, 100)
            .await
            .unwrap();
        let res: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json, res);
    }

    #[tokio::test]
    async fn test_success_by_chunks() {
        let json = serde_json::json!(
            [
                {"name": "Alice"},
                {"name": "Bob"},
                {"name": "Charlie"}
            ]
        );
        let mut server = mockito::Server::new_async().await;
        let test_api = server
            .mock("GET", "/test")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(serde_json::to_vec(&json).unwrap())
            .create();
        let response = reqwest::get(server.url() + "/test").await.unwrap();
        test_api.assert();
        let body = super::read_body_by_chunks_with_size_limit(response, 100)
            .await
            .unwrap();
        let res: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json, res);
    }
}

#[cfg(test)]
mod connector_limits {
    use super::*;
    use axum::{Router, body::Body, http::StatusCode};
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    const P: usize = 64;
    const ROWS: &str = r#"[{"rows":[]}]"#;

    // Each arrival is a body being polled after the response headers. The test
    // chooses which one to finish, without sleeps or timing the network.
    struct Stub {
        url: reqwest::Url,
        client: reqwest::Client,
        arrivals: mpsc::UnboundedReceiver<oneshot::Sender<&'static str>>,
    }

    impl Stub {
        async fn start() -> Self {
            let (tx, arrivals) = mpsc::unbounded_channel();
            let app = Router::new().fallback(move |headers: HeaderMap| {
                let tx = tx.clone();
                async move {
                    let status = if headers.contains_key("x-mokeql-test-error") {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::OK
                    };
                    let body = Body::from_stream(futures::stream::once(async move {
                        let (release, wait) = oneshot::channel();
                        tx.send(release).unwrap();
                        Ok::<_, std::convert::Infallible>(wait.await.unwrap_or_default())
                    }));
                    (status, body)
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/a", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self {
                url,
                client: reqwest::Client::new(),
                arrivals,
            }
        }

        fn config<'a>(&self, url: &'a reqwest::Url) -> Configuration<'a> {
            Configuration {
                base_path: url,
                client: self.client.clone(),
                headers: Cow::Owned(HeaderMap::new()),
                response_size_limit: Some(1024),
                flights: None,
            }
        }

        async fn hold(
            &mut self,
            count: usize,
        ) -> (tokio::task::JoinSet<()>, Vec<oneshot::Sender<&'static str>>) {
            let mut reads = tokio::task::JoinSet::new();
            for i in 0..count {
                let client = self.client.clone();
                let url = self.url.clone();
                reads.spawn(async move {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        "x-mokeql-connector-name",
                        HeaderValue::from_static(if i % 2 == 0 { "a" } else { "alias" }),
                    );
                    let config = Configuration {
                        base_path: &url,
                        client,
                        headers: Cow::Owned(headers),
                        response_size_limit: None,
                        flights: None,
                    };
                    if i % 2 == 0 {
                        query_post(config, &query(true)).await.unwrap();
                    } else {
                        query_post_raw(config, &query(false)).await.unwrap();
                    }
                });
            }
            let mut held = Vec::new();
            for _ in 0..count {
                held.push(self.arrivals.recv().await.unwrap());
            }

            (reads, held)
        }

        async fn fill_and_release(&mut self) {
            let (reads, mut held) = self.hold(P).await;
            let extra = self.queue_extra().await;
            held.pop().unwrap().send(ROWS).unwrap();
            self.finish(extra, reads, held).await;
        }

        // A fresh HTTP client and a trailing slash still address connector A.
        // Drive a request to B to completion while A's extra call is pending.
        async fn queue_extra(
            &mut self,
        ) -> impl Future<Output = Result<NdcQueryResponse, Error>> + Unpin + use<> {
            let mut alias = self.url.join("/a/").unwrap();
            alias.set_query(self.url.query());
            let mut extra = Box::pin(async move {
                let fresh = Configuration {
                    base_path: &alias,
                    client: reqwest::Client::new(),
                    headers: Cow::Owned(HeaderMap::new()),
                    response_size_limit: None,
                    flights: None,
                };
                query_post(fresh, &query(false)).await
            });
            assert!(futures::poll!(&mut extra).is_pending());
            let request = query(false);
            let other_url = if self.url.query().is_some() {
                self.url.join("?tenant=y").unwrap()
            } else {
                self.url.join("/b").unwrap()
            };
            let other = self.config(&other_url);
            let second = query_post(other, &request);
            tokio::pin!(second);
            tokio::select! {
                biased;
                result = &mut extra => panic!("A exceeded P: {result:?}"),
                result = &mut second => panic!("B completed before release: {result:?}"),
                arrival = self.arrivals.recv() => arrival.unwrap().send(ROWS).unwrap(),
            }
            tokio::select! {
                biased;
                result = &mut extra => panic!("A exceeded P: {result:?}"),
                arrival = self.arrivals.recv() => panic!("unexpected arrival: {arrival:?}"),
                result = &mut second => { result.unwrap(); }
            }
            extra
        }

        async fn finish(
            &mut self,
            mut extra: impl Future<Output = Result<NdcQueryResponse, Error>> + Unpin,
            mut reads: tokio::task::JoinSet<()>,
            held: Vec<oneshot::Sender<&'static str>>,
        ) {
            tokio::select! {
                _ = &mut extra => panic!("extra finished without a body"),
                arrival = self.arrivals.recv() => arrival.unwrap().send(ROWS).unwrap(),
            }
            extra.await.unwrap();
            for release in held {
                release.send(ROWS).unwrap();
            }
            while let Some(read) = reads.join_next().await {
                read.unwrap();
            }
        }
    }

    fn query(v01: bool) -> NdcQueryRequest {
        let body = serde_json::json!({
            "collection": "movies", "arguments": {}, "collection_relationships": {}, "query": {}
        });
        if v01 {
            NdcQueryRequest::V01(serde_json::from_value(body).unwrap())
        } else {
            NdcQueryRequest::V02(serde_json::from_value(body).unwrap())
        }
    }

    #[tokio::test]
    async fn off_counts_each_body_across_aliases_and_versions_but_paths_are_independent() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut stub = Stub::start().await;
            stub.fill_and_release().await;
        })
        .await
        .expect("both paths make progress");
    }

    #[tokio::test]
    async fn aliases_ignore_fragments_and_normalize_the_path_before_the_query() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut stub = Stub::start().await;
            stub.url.set_query(Some("tenant=x"));
            stub.url.set_fragment(Some("ignored"));
            stub.fill_and_release().await;
        })
        .await
        .expect("a different query has its own slots");
    }

    #[tokio::test]
    async fn joined_error_body_keeps_one_slot_when_the_leader_leaves() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut stub = Stub::start().await;
            let flights = Arc::new(NdcFlights::default());
            let url = stub.url.clone();
            let mut config = stub.config(&url);
            config.flights = Some(&flights);
            config
                .headers
                .to_mut()
                .insert("x-mokeql-test-error", HeaderValue::from_static("1"));
            let request = query(false);
            let mut leader = Box::pin(query_post_raw(config.clone(), &request));
            let release = tokio::select! {
                _ = &mut leader => panic!("leader finished without a body"),
                arrival = stub.arrivals.recv() => arrival.unwrap(),
            };
            let mut joined = Box::pin(query_post(config, &request));
            assert!(futures::poll!(&mut joined).is_pending());
            assert_eq!(flights.counts(), coalesce::Counts { led: 1, joined: 1 });
            drop(leader);
            let (reads, held) = stub.hold(P - 1).await;
            let extra = stub.queue_extra().await;
            release
                .send(r#"{"message":"bad query","details":null}"#)
                .unwrap();
            let Err(Error::Connector(error)) = joined.await else {
                panic!("expected connector error")
            };
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            assert_eq!(error.error_response.message(), "bad query");
            stub.finish(extra, reads, held).await;
        })
        .await
        .expect("one permit for the shared error body");
    }
}
