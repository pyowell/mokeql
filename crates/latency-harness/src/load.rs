//! The load generator: a closed loop of `concurrency` workers, each sending
//! one request at a time and timing it from just before the request is
//! handed to the HTTP client (its first byte) to the moment the last byte of
//! the response body has been read. Response checks run after the clock
//! stops, so they cost the client time but not the measured latency.
//!
//! A closed loop does not correct for coordinated omission: when the engine
//! stalls, workers wait instead of piling up requests, so tail latencies
//! under overload read low. At a fixed concurrency below saturation, as here,
//! that is the intended measurement.
//!
//! A request sent by id (`"send": "persisted"`, ADR 0019) carries the SHA-256
//! of its text and no text. When the engine answers `PersistedQueryNotFound`,
//! the worker sends it again with its text, which registers it, and counts a
//! registration: neither sending is a latency sample or an error.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use bytes::Bytes;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use crate::draw;
use crate::stages::{TracedRequest, traceparent};
use crate::workload::{Kind, Phase, Request, SendAs, Workload};

/// How many distinct error messages a run keeps for its report.
const ERROR_SAMPLES: usize = 5;

/// A request ready to send: its URL, its body serialized once, up front
/// (unless it draws variables), its headers, and what it speaks. For a
/// request sent by id, also its id and the body that registers it (the text
/// with the id).
struct Prepared {
    url: Arc<str>,
    body: Bytes,
    headers: HeaderMap,
    kind: Kind,
    persisted: Option<Persisted>,
}

/// What a request sent by id needs besides its body.
struct Persisted {
    /// The SHA-256 of the text, in lower-case hex.
    id: String,
    /// The body with the text and the id, sent after `PersistedQueryNotFound`.
    register: Bytes,
}

/// What every worker of a run shares.
pub(crate) struct Shared {
    workload: Workload,
    prepared: Vec<Prepared>,
    /// `Bearer <JWT>` of each user.
    tokens: Vec<HeaderValue>,
    /// Sendings of each request so far, over both phases: the `n` of
    /// [`draw::draw`].
    sendings: Vec<AtomicU64>,
    /// The run's index in its profile, for fresh values.
    run: u64,
}

impl Shared {
    /// Serializes the bodies that never change and signs every user's JWT.
    /// `base_url` is the engine's, without a path.
    pub(crate) fn new(workload: &Workload, run: u64, base_url: &str) -> anyhow::Result<Self> {
        let tokens = match &workload.jwt {
            Some(jwt) => workload
                .users
                .iter()
                .map(|user| {
                    let token = draw::token(jwt, user)?;
                    HeaderValue::try_from(format!("Bearer {token}")).with_context(|| {
                        format!("user {}: the token is not a header value", user.name)
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
            None => Vec::new(),
        };
        Ok(Self {
            prepared: workload
                .requests
                .iter()
                .map(|request| {
                    let url = format!(
                        "{}{}",
                        base_url.trim_end_matches('/'),
                        workload.endpoint_of(request)
                    );
                    prepare(request, url.into())
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
            tokens,
            sendings: workload
                .requests
                .iter()
                .map(|_| AtomicU64::new(0))
                .collect(),
            workload: workload.clone(),
            run,
        })
    }

    /// Request `index`'s fixed headers (its own and the content type).
    pub(crate) fn headers(&self, index: usize) -> HeaderMap {
        self.prepared[index].headers.clone()
    }

    /// The body and headers of the next sending of request `index`, and for
    /// a request sent by id, the body that registers it.
    pub(crate) fn next(&self, index: usize) -> anyhow::Result<(Bytes, HeaderMap, Option<Bytes>)> {
        let request = &self.workload.requests[index];
        let prepared = &self.prepared[index];
        let register = prepared.persisted.as_ref().map(|p| p.register.clone());
        if self.workload.users.is_empty() && !request.varies() {
            return Ok((prepared.body.clone(), prepared.headers.clone(), register));
        }
        let n = self.sendings[index].fetch_add(1, Ordering::Relaxed);
        let sending = draw::draw(&self.workload, index, n, self.run);
        let (body, register) = if request.varies() {
            let variables = draw::variables(request, &sending);
            let id = prepared.persisted.as_ref().map(|p| p.id.as_str());
            (
                body(request, variables.as_ref(), Form::of(id, false))?,
                id.map(|id| body(request, variables.as_ref(), Form::of(Some(id), true)))
                    .transpose()?,
            )
        } else {
            (prepared.body.clone(), register)
        };
        let mut headers = prepared.headers.clone();
        if let Some(user) = sending.user {
            headers.insert(AUTHORIZATION, self.tokens[user].clone());
        }
        Ok((body, headers, register))
    }
}

/// What one phase of a run recorded.
#[derive(Debug, Default)]
pub struct Recorded {
    /// Latency samples of the successful requests, in nanoseconds, by
    /// request (in workload order).
    pub samples: Vec<Vec<u64>>,
    /// Failed requests, by request.
    pub errors: Vec<u64>,
    /// The first few distinct error messages.
    pub error_samples: Vec<String>,
    /// From the phase's start to its last response.
    pub elapsed: Duration,
    /// The requests sent sampled (see [`Sampling`]) and answered without
    /// error.
    pub traced: Vec<TracedRequest>,
    /// Requests sent sampled, answered or not: how many traces the engine
    /// exports.
    pub sampled: u64,
    /// Registrations, by request: sendings by id answered
    /// `PersistedQueryNotFound` and sent again with their text.
    pub registrations: Vec<u64>,
}

/// Which requests of the measured phase ask the engine to trace them: one in
/// `one_in` of each workload request, counted over all workers (counted per
/// request, so the round robin can never line up with `one_in` and trace one
/// request only), with a `traceparent` header whose trace id is `prefix`
/// (high 64 bits), the request's index (16 bits) and how many times it
/// has been sent, counting from 1 (48 bits).
#[derive(Debug, Clone, Copy)]
pub struct Sampling {
    pub one_in: u64,
    pub prefix: u64,
}

impl Sampling {
    /// The trace id of the `n`th sending (from 0) of workload request
    /// `request` in the measured phase, when it is sampled.
    pub fn trace_id(self, request: usize, n: u64) -> Option<u128> {
        (self.one_in > 0 && n.is_multiple_of(self.one_in)).then(|| {
            (u128::from(self.prefix) << 64)
                | (u128::from(u16::try_from(request).unwrap_or(u16::MAX)) << 48)
                | u128::from((n + 1) & ((1 << 48) - 1))
        })
    }
}

/// Sends the workload's requests to the engine at `base_url` (each to its
/// endpoint) for its warm-up phase, throws its samples away, then records its
/// measured phase, in which `sampling` (if any) marks some requests to be
/// traced. `run` is the run's index in its profile (see [`draw`]).
pub async fn run(
    base_url: &str,
    workload: &Workload,
    concurrency: usize,
    sampling: Option<Sampling>,
    run: u64,
) -> anyhow::Result<Recorded> {
    anyhow::ensure!(
        run < draw::MAX_RUNS,
        "run {run}: fresh values repeat after {} runs",
        draw::MAX_RUNS
    );
    let client = reqwest::Client::builder()
        // Bodies are read as sent; a workload that wants compression sets
        // `accept-encoding` and gets compressed bytes timed (and is then
        // reported as failing its JSON check).
        .no_gzip()
        .no_zstd()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(concurrency)
        .build()
        .context("could not build the HTTP client")?;
    let shared = Arc::new(Shared::new(workload, run, base_url)?);
    phase(&client, &shared, concurrency, workload.warmup, None).await;
    Ok(phase(&client, &shared, concurrency, workload.measure, sampling).await)
}

/// What a GraphQL body carries: the text, the id (a SHA-256 in hex), or
/// both.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Form<'a> {
    Text,
    Id(&'a str),
    IdAndText(&'a str),
}

impl<'a> Form<'a> {
    /// The text without an id; with one, the id alone or with the text.
    fn of(id: Option<&'a str>, with_text: bool) -> Self {
        match (id, with_text) {
            (None, _) => Self::Text,
            (Some(id), false) => Self::Id(id),
            (Some(id), true) => Self::IdAndText(id),
        }
    }
}

/// The JSON body of `request`: its JSON-RPC `body` as it is, or a GraphQL
/// body of its query with `variables`, in `form`.
pub(crate) fn body(
    request: &Request,
    variables: Option<&serde_json::Value>,
    form: Form<'_>,
) -> anyhow::Result<Bytes> {
    if let Some(body) = &request.body {
        return Ok(serde_json::to_vec(body)?.into());
    }
    let mut body = serde_json::Map::new();
    if !matches!(form, Form::Id(_)) {
        body.insert(
            "query".into(),
            request.query.clone().unwrap_or_default().into(),
        );
    }
    if let Some(variables) = variables {
        body.insert("variables".into(), variables.clone());
    }
    if let Some(operation_name) = &request.operation_name {
        body.insert("operationName".into(), operation_name.clone().into());
    }
    if let Form::Id(id) | Form::IdAndText(id) = form {
        body.insert(
            "extensions".into(),
            serde_json::json!({ "persistedQuery": { "version": 1, "sha256Hash": id } }),
        );
    }
    Ok(serde_json::to_vec(&serde_json::Value::Object(body))?.into())
}

/// The SHA-256 of `text` in lower-case hex: a persisted query's id.
pub fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Whether a response is the protocol's `PersistedQueryNotFound`: by its
/// message or its code, as clients match it.
pub fn is_persisted_query_not_found(status: reqwest::StatusCode, body: &[u8]) -> bool {
    if !status.is_success() {
        return false;
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    json.get("errors")
        .and_then(serde_json::Value::as_array)
        .and_then(|errors| errors.first())
        .is_some_and(|error| {
            error["message"] == "PersistedQueryNotFound"
                || error["extensions"]["code"] == "PERSISTED_QUERY_NOT_FOUND"
        })
}

fn prepare(request: &Request, url: Arc<str>) -> anyhow::Result<Prepared> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (name, value) in &request.headers {
        let name = HeaderName::try_from(name.as_str())
            .with_context(|| format!("request {}: bad header name {name:?}", request.name))?;
        let value = HeaderValue::try_from(value.as_str())
            .with_context(|| format!("request {}: bad value for header {name}", request.name))?;
        headers.insert(name, value);
    }
    let persisted = match request.send {
        SendAs::Text => None,
        SendAs::Persisted => {
            let id = sha256_hex(request.query.as_deref().unwrap_or_default());
            let register = body(request, request.variables.as_ref(), Form::IdAndText(&id))?;
            Some(Persisted { id, register })
        }
    };
    let id = persisted.as_ref().map(|p| p.id.as_str());
    Ok(Prepared {
        url,
        body: body(request, request.variables.as_ref(), Form::of(id, false))?,
        headers,
        kind: request.kind(),
        persisted,
    })
}

async fn phase(
    client: &reqwest::Client,
    shared: &Arc<Shared>,
    concurrency: usize,
    until: Phase,
    sampling: Option<Sampling>,
) -> Recorded {
    let started = Instant::now();
    let budget = Arc::new(AtomicU64::new(0));
    // How often each request has been sent, for the sampling.
    let sent_count: Arc<Vec<AtomicU64>> =
        Arc::new(shared.prepared.iter().map(|_| AtomicU64::new(0)).collect());
    let workers: Vec<_> = (0..concurrency)
        .map(|worker| {
            let (client, shared, budget, sent_count) = (
                client.clone(),
                shared.clone(),
                budget.clone(),
                sent_count.clone(),
            );
            tokio::spawn(async move {
                let deadline = match until {
                    Phase::Seconds(s) => Some(started + Duration::from_secs(s)),
                    Phase::Requests(_) => None,
                };
                let mut mine = Recorded {
                    samples: vec![Vec::new(); shared.prepared.len()],
                    errors: vec![0; shared.prepared.len()],
                    registrations: vec![0; shared.prepared.len()],
                    ..Recorded::default()
                };
                let mut next = worker % shared.prepared.len();
                loop {
                    let go = match until {
                        Phase::Seconds(_) => deadline.is_some_and(|d| Instant::now() < d),
                        Phase::Requests(n) => budget.fetch_add(1, Ordering::Relaxed) < n,
                    };
                    if !go {
                        break;
                    }
                    let index = next;
                    next = (next + 1) % shared.prepared.len();
                    // Drawn before the clock starts, so its cost is not timed.
                    let (body, headers, register) = match shared.next(index) {
                        Ok(next) => next,
                        Err(error) => {
                            mine.errors[index] += 1;
                            keep_error_sample(&mut mine.error_samples, format!("{error:#}"));
                            continue;
                        }
                    };
                    let trace = sampling.and_then(|s| {
                        let n = sent_count[index].fetch_add(1, Ordering::Relaxed);
                        s.trace_id(index, n).map(|id| (id, n + 1))
                    });
                    if trace.is_some() {
                        mine.sampled += 1;
                    }
                    let header = trace.and_then(|(id, parent)| {
                        HeaderValue::try_from(traceparent(id, parent)).ok()
                    });
                    let prepared = &shared.prepared[index];
                    let register = register.map(|body| (body, headers.clone()));
                    let sent = Instant::now();
                    let response = send(&client, &prepared.url, body, headers, header).await;
                    let latency = sent.elapsed();
                    if let (Some((register, headers)), Ok((status, answer))) = (register, &response)
                        && is_persisted_query_not_found(*status, answer)
                    {
                        // Not a sample: send the text with the id, which registers it.
                        match send(&client, &prepared.url, register, headers, None).await {
                            Ok((status, answer)) => {
                                match response_error(prepared.kind, status, &answer) {
                                    None => mine.registrations[index] += 1,
                                    Some(error) => {
                                        mine.errors[index] += 1;
                                        keep_error_sample(
                                            &mut mine.error_samples,
                                            format!("registering: {error}"),
                                        );
                                    }
                                }
                            }
                            Err(error) => {
                                mine.errors[index] += 1;
                                keep_error_sample(&mut mine.error_samples, error);
                            }
                        }
                        continue;
                    }
                    match response.and_then(|(status, body)| {
                        match response_error(prepared.kind, status, &body) {
                            None => Ok(()),
                            Some(error) => Err(error),
                        }
                    }) {
                        Ok(()) => {
                            let latency_ns = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
                            mine.samples[index].push(latency_ns);
                            if let Some((trace_id, _)) = trace {
                                mine.traced.push(TracedRequest {
                                    trace_id,
                                    request: index,
                                    latency_ns,
                                });
                            }
                        }
                        Err(error) => {
                            mine.errors[index] += 1;
                            keep_error_sample(&mut mine.error_samples, error);
                        }
                    }
                }
                mine
            })
        })
        .collect();
    let mut all = Recorded {
        samples: vec![Vec::new(); shared.prepared.len()],
        errors: vec![0; shared.prepared.len()],
        registrations: vec![0; shared.prepared.len()],
        ..Recorded::default()
    };
    for worker in workers {
        let mine = match worker.await {
            Ok(mine) => mine,
            Err(panic) => {
                keep_error_sample(&mut all.error_samples, format!("a worker failed: {panic}"));
                continue;
            }
        };
        for (i, samples) in mine.samples.into_iter().enumerate() {
            all.samples[i].extend(samples);
            all.errors[i] += mine.errors[i];
            all.registrations[i] += mine.registrations[i];
        }
        for error in mine.error_samples {
            keep_error_sample(&mut all.error_samples, error);
        }
        all.traced.extend(mine.traced);
        all.sampled += mine.sampled;
    }
    all.elapsed = started.elapsed();
    all
}

async fn send(
    client: &reqwest::Client,
    url: &str,
    body: Bytes,
    mut headers: HeaderMap,
    traceparent: Option<HeaderValue>,
) -> Result<(reqwest::StatusCode, Bytes), String> {
    if let Some(value) = traceparent {
        headers.insert(HeaderName::from_static("traceparent"), value);
    }
    let response = client
        .post(url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|e| format!("reading the response failed: {e}"))?;
    Ok((status, body))
}

/// Why a response counts as an error, or `None` when it does not: a status
/// other than 2xx or a body that is not JSON, for every kind; then, for
/// GraphQL, a non-empty `errors` array (a GraphQL error comes with status
/// 200), and for MCP, a JSON-RPC `error`, a reply without a `result`, or a
/// result with `isError: true` (a `tools/call` whose tool failed).
pub fn response_error(kind: Kind, status: reqwest::StatusCode, body: &[u8]) -> Option<String> {
    if !status.is_success() {
        return Some(format!("HTTP {status}: {}", excerpt(body)));
    }
    let json: serde_json::Value = match serde_json::from_slice(body) {
        Ok(json) => json,
        Err(_) => return Some(format!("response is not JSON: {}", excerpt(body))),
    };
    match kind {
        Kind::Graphql => match json.get("errors") {
            Some(serde_json::Value::Array(errors)) if !errors.is_empty() => Some(format!(
                "GraphQL errors: {}",
                excerpt(errors[0].to_string().as_bytes())
            )),
            _ => None,
        },
        Kind::Mcp => {
            if let Some(error) = json.get("error") {
                return Some(format!(
                    "JSON-RPC error: {}",
                    excerpt(error.to_string().as_bytes())
                ));
            }
            match json.get("result") {
                None => Some(format!(
                    "JSON-RPC reply without a result: {}",
                    excerpt(body)
                )),
                Some(result) if result.get("isError") == Some(&serde_json::Value::Bool(true)) => {
                    Some(format!(
                        "tool error: {}",
                        excerpt(
                            result
                                .get("content")
                                .unwrap_or(result)
                                .to_string()
                                .as_bytes()
                        )
                    ))
                }
                Some(_) => None,
            }
        }
    }
}

fn excerpt(body: &[u8]) -> String {
    const MAX: usize = 300;
    let text = String::from_utf8_lossy(body);
    match text.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}...", &text[..cut]),
        None => text.into_owned(),
    }
}

pub(crate) fn keep_error_sample(samples: &mut Vec<String>, error: String) {
    if samples.len() < ERROR_SAMPLES && !samples.contains(&error) {
        samples.push(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn a_graphql_answer_with_data_is_not_an_error() {
        let body = br#"{"data": {"AuthorMany": []}}"#;
        assert_eq!(response_error(Kind::Graphql, StatusCode::OK, body), None);
        let body = br#"{"data": {"a": 1}, "errors": []}"#;
        assert_eq!(response_error(Kind::Graphql, StatusCode::OK, body), None);
    }

    #[test]
    fn graphql_errors_are_errors_even_with_status_200() {
        let body = br#"{"data": null, "errors": [{"message": "no such field"}]}"#;
        let error = response_error(Kind::Graphql, StatusCode::OK, body).unwrap();
        assert!(error.contains("no such field"), "{error}");
    }

    #[test]
    fn other_statuses_and_bodies_that_are_not_json_are_errors() {
        let error =
            response_error(Kind::Graphql, StatusCode::INTERNAL_SERVER_ERROR, b"boom").unwrap();
        assert!(error.starts_with("HTTP 500"), "{error}");
        assert!(response_error(Kind::Graphql, StatusCode::OK, b"<html>").is_some());
    }

    /// Replies of the shape `crates/mcp` sends (MCP 2026-07-28, JSON-RPC
    /// over one POST).
    #[test]
    fn mcp_results_are_not_errors() {
        let tools_list = br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"query_albums"}],"resultType":"complete"}}"#;
        assert_eq!(response_error(Kind::Mcp, StatusCode::OK, tools_list), None);
        let call = br#"{"jsonrpc":"2.0","id":"c","result":{"content":[{"type":"text","text":"[]"}],"structuredContent":{"rows":[]},"isError":false}}"#;
        assert_eq!(response_error(Kind::Mcp, StatusCode::OK, call), None);
        // An MCP result may carry a field called `errors`; only GraphQL reads it.
        let odd = br#"{"jsonrpc":"2.0","id":1,"result":{"errors":["x"]}}"#;
        assert_eq!(response_error(Kind::Mcp, StatusCode::OK, odd), None);
        assert!(response_error(Kind::Graphql, StatusCode::OK, br#"{"errors":["x"]}"#).is_some());
    }

    #[test]
    fn json_rpc_errors_are_errors_even_with_status_200() {
        let body = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"Unknown tool: query_nope"}}"#;
        let error = response_error(Kind::Mcp, StatusCode::OK, body).unwrap();
        assert!(error.starts_with("JSON-RPC error"), "{error}");
        assert!(error.contains("query_nope"), "{error}");
        // The same reply on a GraphQL request is not read as JSON-RPC.
        assert_eq!(response_error(Kind::Graphql, StatusCode::OK, body), None);
    }

    #[test]
    fn a_tool_result_with_is_error_true_is_an_error() {
        let body = br#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"limit must be at most 1000"}],"isError":true}}"#;
        let error = response_error(Kind::Mcp, StatusCode::OK, body).unwrap();
        assert!(error.starts_with("tool error"), "{error}");
        assert!(error.contains("limit must be at most 1000"), "{error}");
    }

    #[test]
    fn mcp_replies_without_a_result_or_not_2xx_are_errors() {
        let error =
            response_error(Kind::Mcp, StatusCode::OK, br#"{"jsonrpc":"2.0","id":1}"#).unwrap();
        assert!(error.contains("without a result"), "{error}");
        // A notification's 202 has no body: not a reply the harness can check.
        assert!(response_error(Kind::Mcp, StatusCode::ACCEPTED, b"").is_some());
        let body = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32020,"message":"Missing or malformed Mcp-Method header"}}"#;
        let error = response_error(Kind::Mcp, StatusCode::BAD_REQUEST, body).unwrap();
        assert!(error.starts_with("HTTP 400"), "{error}");
        let error = response_error(Kind::Mcp, StatusCode::NOT_FOUND, b"").unwrap();
        assert!(error.starts_with("HTTP 404"), "{error}");
        assert!(response_error(Kind::Mcp, StatusCode::OK, b"event: message").is_some());
    }

    #[test]
    fn each_request_goes_to_its_own_endpoint_with_its_own_body_and_headers() {
        let w: Workload = serde_json::from_value(serde_json::json!({
            "name": "w",
            "endpoint": "/graphql",
            "requests": [
                {"name": "g", "query": "query { a }", "twin": "a"},
                {
                    "name": "m",
                    "endpoint": "/mcp",
                    "body": {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": "query_a", "arguments": {}, "_meta": {
                                 "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                 "io.modelcontextprotocol/clientCapabilities": {}}}},
                    "headers": {"MCP-Protocol-Version": "2026-07-28",
                                "Mcp-Method": "tools/call", "Mcp-Name": "query_a"},
                    "twin": "a"
                }
            ],
            "warmup": {"seconds": 1},
            "measure": {"seconds": 1},
            "profiles": [{"name": "p", "concurrency": 1, "engine_cores": "one"}]
        }))
        .unwrap();
        w.check().unwrap();
        let shared = Shared::new(&w, 0, "http://127.0.0.1:3000/").unwrap();
        let [graphql, mcp] = &shared.prepared[..] else {
            panic!("two requests");
        };
        assert_eq!(&*graphql.url, "http://127.0.0.1:3000/graphql");
        assert_eq!(&*mcp.url, "http://127.0.0.1:3000/mcp");
        assert_eq!((graphql.kind, mcp.kind), (Kind::Graphql, Kind::Mcp));
        let (body, headers, _) = shared.next(1).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(&body, w.requests[1].body.as_ref().unwrap());
        assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
        assert_eq!(headers["mcp-method"], "tools/call");
        assert_eq!(headers["mcp-name"], "query_a");
        assert_eq!(headers[CONTENT_TYPE], "application/json");
    }

    #[test]
    fn long_bodies_are_cut_in_error_messages() {
        let body = "x".repeat(10_000);
        let error =
            response_error(Kind::Graphql, StatusCode::BAD_GATEWAY, body.as_bytes()).unwrap();
        assert!(error.len() < 400, "{}", error.len());
    }

    #[test]
    fn error_samples_are_few_and_distinct() {
        let mut samples = Vec::new();
        for i in 0..20 {
            keep_error_sample(&mut samples, format!("e{}", i % 3));
        }
        assert_eq!(samples, ["e0", "e1", "e2"]);
        for i in 0..20 {
            keep_error_sample(&mut samples, format!("f{i}"));
        }
        assert_eq!(samples.len(), ERROR_SAMPLES);
    }

    #[test]
    fn one_request_in_n_is_sampled_with_the_prefix_in_its_trace_id() {
        let sampling = Sampling {
            one_in: 4,
            prefix: 0xabcd,
        };
        let sampled: Vec<u64> = (0..12)
            .filter(|&n| sampling.trace_id(2, n).is_some())
            .collect();
        assert_eq!(sampled, [0, 4, 8]);
        assert_eq!(
            sampling.trace_id(2, 4),
            Some((0xabcd_u128 << 64) | (2 << 48) | 5)
        );
        // Each request has its own ids.
        assert_ne!(sampling.trace_id(1, 4), sampling.trace_id(2, 4));
        let never = Sampling {
            one_in: 0,
            prefix: 1,
        };
        assert_eq!(never.trace_id(0, 0), None);
    }

    #[test]
    fn request_bodies_carry_query_variables_and_operation_name() {
        let request = Request {
            name: "r".into(),
            endpoint: None,
            query: Some("query Q($n: Int) { a(n: $n) }".into()),
            variables: Some(serde_json::json!({"n": 1})),
            operation_name: Some("Q".into()),
            body: None,
            headers: [("x-mokeql-role".to_string(), "user".to_string())].into(),
            draw: std::collections::BTreeMap::new(),
            twin: None,
            query_file: None,
            send: SendAs::Text,
            pair_of: None,
        };
        let prepared = prepare(&request, "http://e/graphql".into()).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"query": request.query.as_deref().unwrap(), "variables": {"n": 1}, "operationName": "Q"})
        );
        assert_eq!(prepared.headers["x-mokeql-role"], "user");
        assert_eq!(prepared.headers[CONTENT_TYPE], "application/json");
    }

    fn workload(users: bool) -> Workload {
        let mut v = serde_json::json!({
            "name": "w",
            "endpoint": "/graphql",
            "seed": 1,
            "requests": [
                {"name": "plain", "query": "query { a }", "headers": {"x-extra": "1"}},
                {
                    "name": "drawn",
                    "query": "query Q($id: Int!) { a(id: $id) }",
                    "operation_name": "Q",
                    "draw": {"id": {"values": [7]}}
                }
            ],
            "warmup": {"seconds": 1},
            "measure": {"seconds": 1},
            "profiles": [{"name": "p", "concurrency": 1, "engine_cores": "one"}]
        });
        if users {
            v["users"] = serde_json::json!([{"name": "u", "role": "r"}]);
            v["jwt"] = serde_json::json!({"hs256_key": "k", "claims_namespace": "claims"});
        }
        let w: Workload = serde_json::from_value(v).unwrap();
        w.check().unwrap();
        w
    }

    #[test]
    fn each_sending_carries_its_drawn_variables_and_its_users_token() {
        let w = workload(true);
        let shared = Shared::new(&w, 0, "http://e:1/").unwrap();
        let token = format!(
            "Bearer {}",
            draw::token(w.jwt.as_ref().unwrap(), &w.users[0]).unwrap()
        );
        let (body, headers, _) = shared.next(1).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"query": w.requests[1].query.as_deref().unwrap(), "variables": {"id": 7}, "operationName": "Q"})
        );
        assert_eq!(headers[AUTHORIZATION], token.as_str());
        // A request without draws keeps its body and headers and gets the token.
        let (body, headers, _) = shared.next(0).unwrap();
        assert_eq!(body, shared.prepared[0].body);
        assert_eq!(headers["x-extra"], "1");
        assert_eq!(headers[AUTHORIZATION], token.as_str());
        // Sendings are counted per request, for the draws.
        shared.next(1).unwrap();
        assert_eq!(shared.sendings[1].load(Ordering::Relaxed), 2);
        assert_eq!(shared.sendings[0].load(Ordering::Relaxed), 1);
    }

    #[test]
    fn without_users_no_token_is_sent() {
        let w = workload(false);
        let shared = Shared::new(&w, 0, "http://e:1/").unwrap();
        let (_, headers, _) = shared.next(1).unwrap();
        assert!(headers.get(AUTHORIZATION).is_none());
        let (body, _, _) = shared.next(0).unwrap();
        assert_eq!(body, shared.prepared[0].body);
    }

    #[test]
    fn the_id_is_the_sha256_of_the_text_in_hex() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn a_request_sent_by_id_has_no_text_and_registers_with_it() {
        let mut w = workload(false);
        w.requests[0].send = SendAs::Persisted;
        w.requests[1].send = SendAs::Persisted;
        let shared = Shared::new(&w, 0, "http://e:1/").unwrap();
        let id = sha256_hex(w.requests[0].query.as_deref().unwrap());
        let (body, _, register) = shared.next(0).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"extensions": {"persistedQuery": {"version": 1, "sha256Hash": id}}})
        );
        let register: serde_json::Value = serde_json::from_slice(&register.unwrap()).unwrap();
        assert_eq!(
            register,
            serde_json::json!({
                "query": w.requests[0].query,
                "extensions": {"persistedQuery": {"version": 1, "sha256Hash": id}}
            })
        );
        // With drawn variables, both bodies carry the sending's values.
        let id = sha256_hex(w.requests[1].query.as_deref().unwrap());
        let (body, _, register) = shared.next(1).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["variables"], serde_json::json!({"id": 7}));
        assert_eq!(body["extensions"]["persistedQuery"]["sha256Hash"], id);
        assert!(body.get("query").is_none());
        let register: serde_json::Value = serde_json::from_slice(&register.unwrap()).unwrap();
        assert_eq!(register["variables"], serde_json::json!({"id": 7}));
        assert_eq!(register["query"], w.requests[1].query.as_deref().unwrap());
        // A request sent as text has no registering body.
        let w = workload(false);
        let shared = Shared::new(&w, 0, "http://e:1/").unwrap();
        assert!(shared.next(0).unwrap().2.is_none());
    }

    #[test]
    fn persisted_query_not_found_is_told_by_message_or_code() {
        let ok = StatusCode::OK;
        assert!(is_persisted_query_not_found(
            ok,
            br#"{"errors":[{"message":"PersistedQueryNotFound","extensions":{"code":"PERSISTED_QUERY_NOT_FOUND"}}]}"#
        ));
        assert!(is_persisted_query_not_found(
            ok,
            br#"{"errors":[{"message":"x","extensions":{"code":"PERSISTED_QUERY_NOT_FOUND"}}]}"#
        ));
        assert!(!is_persisted_query_not_found(
            ok,
            br#"{"errors":[{"message":"no such field"}]}"#
        ));
        assert!(!is_persisted_query_not_found(ok, br#"{"data":{}}"#));
        assert!(!is_persisted_query_not_found(
            StatusCode::BAD_REQUEST,
            br#"{"errors":[{"message":"PersistedQueryNotFound"}]}"#
        ));
    }
}
