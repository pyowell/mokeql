//! The `Server-Timing` header (`docs/spec/02-north-star-and-latency-budget.md`, "Measure at
//! the client"): every `/graphql` and JSON:API response carries the stage durations, from the
//! stage spans, so a client can split its own end-to-end time into server stages.
//!
//! Each test sends one request over TCP through the engine's own router to the custom
//! connector, which runs in this process, and checks that the response's `Server-Timing`
//! parses as the header's grammar, names the stages that ran (each after the span that timed
//! it) in pipeline order with `total` last, and that the stages add up to no more than
//! `total`, which is no more than the request's root span. Spans are sampled and collected in
//! memory for that last check; the header does not depend on sampling (`tracing-util`'s unit
//! tests run it with no tracer at all).
//!
//! The tracer provider is global to the process, so the tests share one and take turns.

mod in_process;

use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::{Router, routing::post};
use in_process::{Collector, noauth_config, serve, start_connector, start_engine};
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData};
use reqwest::StatusCode;
use serde_json::{Value, json};

/// The reference shape of the budget: one model and one same-connector relationship.
const QUERY: &str = "query ServerTiming { MovieMany { title rating Actors { name } } }";

/// Every stage of a successful `QUERY`, in the header's order.
const QUERY_STAGES: &[&str] = &[
    "authentication_middleware",
    "parse",
    "normalize",
    "generate_ir",
    "plan",
    "build_ndc_request",
    "send_request",
    "read_response_body",
    "deserialize_response",
    "process_response",
    "assemble_response",
    "serialize_response",
    "total",
];

#[tokio::test(flavor = "multi_thread")]
async fn a_successful_query_reports_every_stage() {
    let _turn = TURN.lock().await;
    let spans = collector();
    spans.clear();
    let engine = Engine::start(Auth::None).await;

    let response = engine.graphql(QUERY).await;
    assert_eq!(response.status(), StatusCode::OK);
    let timing = server_timing(&response);
    let body: Value = response.json().await.expect("the body should be JSON");
    assert!(body.get("errors").is_none(), "the query failed: {body}");

    assert_eq!(timing.names(), QUERY_STAGES, "{timing:?}");
    timing.check(&until_root_ends(&spans, "/graphql").await);
}

/// The second sending of a query hits the tier 1 caches (ADR 0015): it still reports `parse`
/// and `normalize`, the stages the caches stand in for, and gets the same answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_query_reports_every_stage() {
    let _turn = TURN.lock().await;
    let spans = collector();
    spans.clear();
    let engine = Engine::start(Auth::None).await;

    let first = engine.graphql(QUERY).await;
    let first: Value = first.json().await.expect("the body should be JSON");
    assert!(first.get("errors").is_none(), "the query failed: {first}");
    until_root_ends(&spans, "/graphql").await;
    spans.clear();

    let response = engine.graphql(QUERY).await;
    assert_eq!(response.status(), StatusCode::OK);
    let timing = server_timing(&response);
    let body: Value = response.json().await.expect("the body should be JSON");
    assert_eq!(body, first);

    assert_eq!(timing.names(), QUERY_STAGES, "{timing:?}");
    timing.check(&until_root_ends(&spans, "/graphql").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_that_fails_validation_reports_the_stages_it_ran() {
    let _turn = TURN.lock().await;
    let spans = collector();
    spans.clear();
    let engine = Engine::start(Auth::None).await;

    let response = engine.graphql("query { NoSuchField }").await;
    assert_eq!(response.status(), StatusCode::OK);
    let timing = server_timing(&response);
    let body: Value = response.json().await.expect("the body should be JSON");
    assert!(
        body.get("errors").is_some(),
        "the query should fail: {body}"
    );

    let names = timing.names();
    for stage in [
        "authentication_middleware",
        "parse",
        "normalize",
        "serialize_response",
    ] {
        assert!(names.contains(&stage), "no `{stage}` in {timing:?}");
    }
    assert!(
        !names.contains(&"send_request"),
        "the connector was called: {timing:?}"
    );
    timing.check(&until_root_ends(&spans, "/graphql").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_rejected_by_auth_reports_auth_and_total() {
    let _turn = TURN.lock().await;
    let spans = collector();
    spans.clear();
    let engine = Engine::start(Auth::RejectingWebhook).await;

    let response = engine.graphql(QUERY).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let timing = server_timing(&response);

    assert_eq!(
        timing.names(),
        ["authentication_middleware", "total"],
        "{timing:?}"
    );
    timing.check(&until_root_ends(&spans, "/graphql").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_is_not_json_reports_the_stages_it_ran() {
    let _turn = TURN.lock().await;
    let spans = collector();
    spans.clear();
    let engine = Engine::start(Auth::None).await;

    let response = reqwest::Client::new()
        .post(format!("http://{}/graphql", engine.address))
        .header("content-type", "application/json")
        .body("{ not json")
        .send()
        .await
        .expect("the request should be sent");
    assert!(
        response.status().is_client_error(),
        "status {}",
        response.status()
    );
    let timing = server_timing(&response);

    assert_eq!(
        timing.names(),
        ["authentication_middleware", "total"],
        "{timing:?}"
    );
    timing.check(&until_root_ends(&spans, "/graphql").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_json_api_request_reports_its_stages() {
    let _turn = TURN.lock().await;
    let spans = collector();
    spans.clear();
    let engine = Engine::start(Auth::None).await;

    let response = reqwest::Client::new()
        .get(format!("http://{}/v1/rest/default/Movies", engine.address))
        .send()
        .await
        .expect("the request should be sent");
    let status = response.status();
    let timing = server_timing(&response);
    let body = response.text().await.expect("a body");
    assert_eq!(status, StatusCode::OK, "{body}");

    let names = timing.names();
    for stage in [
        "authentication_middleware",
        "create_query_ir",
        "build_ndc_request",
        "send_request",
        "read_response_body",
        "deserialize_response",
        "process_response",
    ] {
        assert!(names.contains(&stage), "no `{stage}` in {timing:?}");
    }
    timing.check(&until_root_ends(&spans, "/v1/rest").await);
}

/// The tests take turns: they share the global tracer provider and its collector.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The `Server-Timing` header of a response, parsed; fails the test unless there is exactly
/// one and it follows the grammar.
fn server_timing(response: &reqwest::Response) -> Timing {
    let values: Vec<_> = response.headers().get_all("server-timing").iter().collect();
    let [value] = values.as_slice() else {
        panic!("one Server-Timing header expected, got {values:?}");
    };
    let value = value.to_str().expect("the header should be visible ASCII");
    Timing::parse(value).unwrap_or_else(|error| panic!("`{value}`: {error}"))
}

/// A `Server-Timing` value: each metric's name and `dur`, in milliseconds.
#[derive(Debug)]
struct Timing(Vec<(String, f64)>);

impl Timing {
    /// Parses a header value by the grammar of W3C Server Timing, section 3, with the list
    /// and token rules of RFC 9110:
    ///
    /// ```text
    /// Server-Timing             = #server-timing-metric
    /// server-timing-metric      = metric-name *( OWS ";" OWS server-timing-param )
    /// metric-name               = token
    /// server-timing-param       = server-timing-param-name OWS "=" OWS server-timing-param-value
    /// server-timing-param-name  = token
    /// server-timing-param-value = token / quoted-string
    /// ```
    ///
    /// Every metric here must also have exactly one `dur`, a non-negative decimal number.
    fn parse(value: &str) -> Result<Self, String> {
        let mut parser = Parser { rest: value };
        let mut metrics = Vec::new();
        loop {
            parser.skip_ows();
            let name = parser.token().ok_or("a metric name should be a token")?;
            let mut duration = None;
            loop {
                parser.skip_ows();
                if !parser.eat(';') {
                    break;
                }
                parser.skip_ows();
                let param = parser.token().ok_or("a parameter name should be a token")?;
                parser.skip_ows();
                if !parser.eat('=') {
                    return Err(format!("parameter `{param}` of `{name}` has no `=`"));
                }
                parser.skip_ows();
                let param_value = parser
                    .param_value()
                    .ok_or_else(|| format!("parameter `{param}` of `{name}` has no value"))?;
                if param.eq_ignore_ascii_case("dur") {
                    if duration.is_some() {
                        return Err(format!("`{name}` has two `dur`"));
                    }
                    let is_decimal = !param_value.is_empty()
                        && param_value.chars().all(|c| c.is_ascii_digit() || c == '.')
                        && param_value.matches('.').count() <= 1;
                    if !is_decimal {
                        return Err(format!("`{name}` has dur `{param_value}`"));
                    }
                    duration = Some(param_value.parse::<f64>().map_err(|e| e.to_string())?);
                }
            }
            let duration = duration.ok_or_else(|| format!("`{name}` has no `dur`"))?;
            metrics.push((name.to_owned(), duration));
            parser.skip_ows();
            if parser.rest.is_empty() {
                return Ok(Self(metrics));
            }
            if !parser.eat(',') {
                return Err(format!("unexpected `{}`", parser.rest));
            }
        }
    }

    fn names(&self) -> Vec<&str> {
        self.0.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// Checks the metrics against each other and against the spans of the request: stages in
    /// pipeline order, each once, each the name of a span of the request and no longer than
    /// its spans; `total` last, no shorter than the stages together and no longer than the
    /// request's root span.
    fn check(&self, trace: &Trace) {
        let (total, stages) = self.0.split_last().expect("at least one metric");
        assert_eq!(
            total.0,
            tracing_util::TOTAL,
            "total should come last: {self:?}"
        );
        let mut last_place = None;
        for (name, duration) in stages {
            let place = tracing_util::STAGES
                .iter()
                .position(|stage| *stage == name.as_str())
                .unwrap_or_else(|| panic!("`{name}` is not a stage: {self:?}"));
            assert!(
                last_place < Some(place),
                "`{name}` is out of order or repeated: {self:?}"
            );
            last_place = Some(place);

            let spans: Vec<&SpanData> = trace
                .spans
                .iter()
                .filter(|s| s.name == name.as_str())
                .collect();
            assert!(!spans.is_empty(), "no `{name}` span in the trace: {self:?}");
            let span_ms: f64 = spans.iter().map(|span| millis(span)).sum();
            assert!(
                *duration <= span_ms + CLOCK_SLACK_MS,
                "`{name}` took {duration} ms, its spans {span_ms} ms: {self:?}"
            );
        }
        let sum: f64 = stages.iter().map(|(_, duration)| duration).sum();
        assert!(
            sum <= total.1 + ROUNDING_SLACK_MS,
            "the stages add up to {sum} ms, more than total: {self:?}"
        );
        let root_ms = millis(&trace.spans[trace.root]);
        assert!(
            total.1 <= root_ms + CLOCK_SLACK_MS,
            "total is {} ms, the root span {root_ms} ms: {self:?}",
            total.1
        );
    }
}

/// Room for adding up three-decimal numbers in `f64`: far below the microsecond the header
/// writes.
const ROUNDING_SLACK_MS: f64 = 1e-9;

/// Room for the header's durations coming from the monotonic clock and a span's from the
/// system clock.
const CLOCK_SLACK_MS: f64 = 0.002;

fn millis(span: &SpanData) -> f64 {
    span.end_time
        .duration_since(span.start_time)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn skip_ows(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }

    fn eat(&mut self, c: char) -> bool {
        if let Some(rest) = self.rest.strip_prefix(c) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    /// `token = 1*tchar` (RFC 9110, 5.6.2).
    fn token(&mut self) -> Option<&'a str> {
        let end = self
            .rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)))
            .unwrap_or(self.rest.len());
        (end > 0).then(|| {
            let (token, rest) = self.rest.split_at(end);
            self.rest = rest;
            token
        })
    }

    /// `token / quoted-string`; a quoted string's value is returned without its quotes.
    fn param_value(&mut self) -> Option<&'a str> {
        if !self.rest.starts_with('"') {
            return self.token();
        }
        let mut escaped = false;
        for (index, c) in self.rest.char_indices().skip(1) {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => {
                    let value = &self.rest[1..index];
                    self.rest = &self.rest[index + 1..];
                    return Some(value);
                }
                _ => {}
            }
        }
        None
    }
}

#[test]
fn the_parser_follows_the_grammar() {
    let timing = Timing::parse("a;dur=1.5, b ; desc=\"x, y\" ;dur=0.012,c;dur=2").unwrap();
    assert_eq!(timing.names(), ["a", "b", "c"]);
    assert!((timing.0[1].1 - 0.012).abs() < f64::EPSILON);
    for bad in [
        "",
        "a",
        "a;dur=",
        "a;dur=-1",
        "a;dur=1;dur=2",
        "a;dur=1,",
        "a b;dur=1",
        "/graphql;dur=1",
        "a;dur=1 b;dur=2",
    ] {
        assert!(Timing::parse(bad).is_err(), "`{bad}` should not parse");
    }
}

/// The spans of one request, once its root span (`spans[root]`) has ended.
struct Trace {
    spans: Vec<SpanData>,
    root: usize,
}

/// Waits for the request's root span to end (when the server drops the written body, which
/// can be just after the client has read it) and returns the spans so far.
async fn until_root_ends(collector: &Collector, root: &str) -> Trace {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let spans = collector.spans();
        let roots: Vec<usize> = spans
            .iter()
            .enumerate()
            .filter(|(_, span)| span.name == root)
            .map(|(index, _)| index)
            .collect();
        match roots.as_slice() {
            [] => {}
            [root] => return Trace { root: *root, spans },
            _ => panic!("more than one `{root}` span"),
        }
        assert!(Instant::now() < deadline, "the `{root}` span never ended");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The collector of the process's tracer provider, which samples every span.
fn collector() -> Collector {
    static COLLECTOR: OnceLock<Collector> = OnceLock::new();
    COLLECTOR
        .get_or_init(|| {
            let collector = Collector::default();
            opentelemetry::global::set_tracer_provider(
                SdkTracerProvider::builder()
                    .with_sampler(Sampler::AlwaysOn)
                    .with_span_processor(collector.clone())
                    .build(),
            );
            collector
        })
        .clone()
}

/// How the engine authenticates.
enum Auth {
    /// No authentication: role admin.
    None,
    /// A webhook, served from this process, that answers 401 to every request.
    RejectingWebhook,
}

struct Engine {
    address: SocketAddr,
}

impl Engine {
    /// The engine's routes and the custom connector, both served from this process.
    async fn start(auth: Auth) -> Self {
        let connector = start_connector().await;
        let auth_config = match auth {
            Auth::None => noauth_config(),
            Auth::RejectingWebhook => {
                let webhook = serve(Router::new().route(
                    "/validate-request",
                    post(|| async { StatusCode::UNAUTHORIZED }),
                ))
                .await;
                json!({
                    "version": "v3",
                    "definition": { "mode": { "webhook": {
                        "method": "POST",
                        "url": { "value": format!("http://{webhook}/validate-request") }
                    } } }
                })
                .to_string()
            }
        };
        let address = start_engine(&format!("http://{connector}"), &auth_config).await;
        Self { address }
    }

    async fn graphql(&self, query: &str) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("http://{}/graphql", self.address))
            .json(&json!({ "query": query }))
            .send()
            .await
            .expect("the request should be sent")
    }
}
