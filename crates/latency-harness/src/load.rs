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

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use bytes::Bytes;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use crate::draw;
use crate::stages::{TracedRequest, traceparent};
use crate::workload::{Phase, Request, Workload};

/// How many distinct error messages a run keeps for its report.
const ERROR_SAMPLES: usize = 5;

/// A request ready to send: its body serialized once, up front (unless it
/// draws variables), and its headers.
struct Prepared {
    body: Bytes,
    headers: HeaderMap,
}

/// What every worker of a run shares.
struct Shared {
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
    fn new(workload: &Workload, run: u64) -> anyhow::Result<Self> {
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
                .map(prepare)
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

    /// The body and headers of the next sending of request `index`.
    fn next(&self, index: usize) -> anyhow::Result<(Bytes, HeaderMap)> {
        let request = &self.workload.requests[index];
        let prepared = &self.prepared[index];
        if self.workload.users.is_empty() && !request.varies() {
            return Ok((prepared.body.clone(), prepared.headers.clone()));
        }
        let n = self.sendings[index].fetch_add(1, Ordering::Relaxed);
        let sending = draw::draw(&self.workload, index, n, self.run);
        let body = if request.varies() {
            body(request, draw::variables(request, &sending).as_ref())?
        } else {
            prepared.body.clone()
        };
        let mut headers = prepared.headers.clone();
        if let Some(user) = sending.user {
            headers.insert(AUTHORIZATION, self.tokens[user].clone());
        }
        Ok((body, headers))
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

/// Sends the workload's requests to `url` for its warm-up phase, throws its
/// samples away, then records its measured phase, in which `sampling` (if
/// any) marks some requests to be traced. `run` is the run's index in its
/// profile (see [`draw`]).
pub async fn run(
    url: &str,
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
    let shared = Arc::new(Shared::new(workload, run)?);
    let url: Arc<str> = url.into();
    phase(&client, &url, &shared, concurrency, workload.warmup, None).await;
    Ok(phase(
        &client,
        &url,
        &shared,
        concurrency,
        workload.measure,
        sampling,
    )
    .await)
}

/// The JSON body of `request` with `variables`.
fn body(request: &Request, variables: Option<&serde_json::Value>) -> anyhow::Result<Bytes> {
    let mut body = serde_json::Map::new();
    body.insert("query".into(), request.query.clone().into());
    if let Some(variables) = variables {
        body.insert("variables".into(), variables.clone());
    }
    if let Some(operation_name) = &request.operation_name {
        body.insert("operationName".into(), operation_name.clone().into());
    }
    Ok(serde_json::to_vec(&serde_json::Value::Object(body))?.into())
}

fn prepare(request: &Request) -> anyhow::Result<Prepared> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (name, value) in &request.headers {
        let name = HeaderName::try_from(name.as_str())
            .with_context(|| format!("request {}: bad header name {name:?}", request.name))?;
        let value = HeaderValue::try_from(value.as_str())
            .with_context(|| format!("request {}: bad value for header {name}", request.name))?;
        headers.insert(name, value);
    }
    Ok(Prepared {
        body: body(request, request.variables.as_ref())?,
        headers,
    })
}

async fn phase(
    client: &reqwest::Client,
    url: &Arc<str>,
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
            let (client, url, shared, budget, sent_count) = (
                client.clone(),
                url.clone(),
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
                    let (body, headers) = match shared.next(index) {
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
                    let sent = Instant::now();
                    let response = send(&client, &url, body, headers, header).await;
                    let latency = sent.elapsed();
                    match response.and_then(|(status, body)| match response_error(status, &body) {
                        None => Ok(()),
                        Some(error) => Err(error),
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
/// other than 2xx, a body that is not JSON, or a JSON object with a
/// non-empty `errors` array (a GraphQL error, which comes with status 200).
pub fn response_error(status: reqwest::StatusCode, body: &[u8]) -> Option<String> {
    if !status.is_success() {
        return Some(format!("HTTP {status}: {}", excerpt(body)));
    }
    let json: serde_json::Value = match serde_json::from_slice(body) {
        Ok(json) => json,
        Err(_) => return Some(format!("response is not JSON: {}", excerpt(body))),
    };
    match json.get("errors") {
        Some(serde_json::Value::Array(errors)) if !errors.is_empty() => Some(format!(
            "GraphQL errors: {}",
            excerpt(errors[0].to_string().as_bytes())
        )),
        _ => None,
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

fn keep_error_sample(samples: &mut Vec<String>, error: String) {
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
        assert_eq!(response_error(StatusCode::OK, body), None);
        let body = br#"{"data": {"a": 1}, "errors": []}"#;
        assert_eq!(response_error(StatusCode::OK, body), None);
    }

    #[test]
    fn graphql_errors_are_errors_even_with_status_200() {
        let body = br#"{"data": null, "errors": [{"message": "no such field"}]}"#;
        let error = response_error(StatusCode::OK, body).unwrap();
        assert!(error.contains("no such field"), "{error}");
    }

    #[test]
    fn other_statuses_and_bodies_that_are_not_json_are_errors() {
        let error = response_error(StatusCode::INTERNAL_SERVER_ERROR, b"boom").unwrap();
        assert!(error.starts_with("HTTP 500"), "{error}");
        assert!(response_error(StatusCode::OK, b"<html>").is_some());
    }

    #[test]
    fn long_bodies_are_cut_in_error_messages() {
        let body = "x".repeat(10_000);
        let error = response_error(StatusCode::BAD_GATEWAY, body.as_bytes()).unwrap();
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
            query: "query Q($n: Int) { a(n: $n) }".into(),
            variables: Some(serde_json::json!({"n": 1})),
            operation_name: Some("Q".into()),
            headers: [("x-mokeql-role".to_string(), "user".to_string())].into(),
            draw: std::collections::BTreeMap::new(),
        };
        let prepared = prepare(&request).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"query": request.query, "variables": {"n": 1}, "operationName": "Q"})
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
        let shared = Shared::new(&w, 0).unwrap();
        let token = format!(
            "Bearer {}",
            draw::token(w.jwt.as_ref().unwrap(), &w.users[0]).unwrap()
        );
        let (body, headers) = shared.next(1).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"query": w.requests[1].query, "variables": {"id": 7}, "operationName": "Q"})
        );
        assert_eq!(headers[AUTHORIZATION], token.as_str());
        // A request without draws keeps its body and headers and gets the token.
        let (body, headers) = shared.next(0).unwrap();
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
        let shared = Shared::new(&w, 0).unwrap();
        let (_, headers) = shared.next(1).unwrap();
        assert!(headers.get(AUTHORIZATION).is_none());
        let (body, _) = shared.next(0).unwrap();
        assert_eq!(body, shared.prepared[0].body);
    }
}
