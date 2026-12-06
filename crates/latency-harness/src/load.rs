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
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use crate::workload::{Phase, Request};

/// How many distinct error messages a run keeps for its report.
const ERROR_SAMPLES: usize = 5;

/// A request ready to send: its body serialized once, up front.
struct Prepared {
    body: Bytes,
    headers: HeaderMap,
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
}

/// Sends `requests` to `url` for a warm-up phase, throws its samples away,
/// then records a measured phase.
pub async fn run(
    url: &str,
    requests: &[Request],
    concurrency: usize,
    warmup: Phase,
    measure: Phase,
) -> anyhow::Result<Recorded> {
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
    let prepared = Arc::new(
        requests
            .iter()
            .map(prepare)
            .collect::<anyhow::Result<Vec<_>>>()?,
    );
    let url: Arc<str> = url.into();
    phase(&client, &url, &prepared, concurrency, warmup).await;
    Ok(phase(&client, &url, &prepared, concurrency, measure).await)
}

fn prepare(request: &Request) -> anyhow::Result<Prepared> {
    let mut body = serde_json::Map::new();
    body.insert("query".into(), request.query.clone().into());
    if let Some(variables) = &request.variables {
        body.insert("variables".into(), variables.clone());
    }
    if let Some(operation_name) = &request.operation_name {
        body.insert("operationName".into(), operation_name.clone().into());
    }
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
        body: serde_json::to_vec(&serde_json::Value::Object(body))?.into(),
        headers,
    })
}

async fn phase(
    client: &reqwest::Client,
    url: &Arc<str>,
    prepared: &Arc<Vec<Prepared>>,
    concurrency: usize,
    until: Phase,
) -> Recorded {
    let started = Instant::now();
    let budget = Arc::new(AtomicU64::new(0));
    let workers: Vec<_> = (0..concurrency)
        .map(|worker| {
            let (client, url, prepared, budget) = (
                client.clone(),
                url.clone(),
                prepared.clone(),
                budget.clone(),
            );
            tokio::spawn(async move {
                let deadline = match until {
                    Phase::Seconds(s) => Some(started + Duration::from_secs(s)),
                    Phase::Requests(_) => None,
                };
                let mut mine = Recorded {
                    samples: vec![Vec::new(); prepared.len()],
                    errors: vec![0; prepared.len()],
                    ..Recorded::default()
                };
                let mut next = worker % prepared.len();
                loop {
                    let go = match until {
                        Phase::Seconds(_) => deadline.is_some_and(|d| Instant::now() < d),
                        Phase::Requests(n) => budget.fetch_add(1, Ordering::Relaxed) < n,
                    };
                    if !go {
                        break;
                    }
                    let index = next;
                    next = (next + 1) % prepared.len();
                    let request = &prepared[index];
                    let sent = Instant::now();
                    let response = send(&client, &url, request).await;
                    let latency = sent.elapsed();
                    match response.and_then(|(status, body)| match response_error(status, &body) {
                        None => Ok(()),
                        Some(error) => Err(error),
                    }) {
                        Ok(()) => mine.samples[index]
                            .push(u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX)),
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
        samples: vec![Vec::new(); prepared.len()],
        errors: vec![0; prepared.len()],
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
    }
    all.elapsed = started.elapsed();
    all
}

async fn send(
    client: &reqwest::Client,
    url: &str,
    request: &Prepared,
) -> Result<(reqwest::StatusCode, Bytes), String> {
    let response = client
        .post(url)
        .headers(request.headers.clone())
        .body(request.body.clone())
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
    fn request_bodies_carry_query_variables_and_operation_name() {
        let request = Request {
            name: "r".into(),
            query: "query Q($n: Int) { a(n: $n) }".into(),
            variables: Some(serde_json::json!({"n": 1})),
            operation_name: Some("Q".into()),
            headers: [("x-mokeql-role".to_string(), "user".to_string())].into(),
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
}
