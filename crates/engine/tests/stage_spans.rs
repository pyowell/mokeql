//! The stage spans of the latency budget (`docs/spec/02-north-star-and-latency-budget.md`).
//!
//! One `/graphql` query, the spec's reference shape (one model and one same-connector
//! relationship), goes over TCP through the engine's own router to the custom connector,
//! which runs in this process. Every span that ends is collected in memory. Each stage of the
//! budget table up to "Assemble and serialize" must appear exactly once, at its place in the
//! tree under the root span, and inside the root span's time.
//!
//! The tracer provider is global to the process, so this file is a test binary of its own
//! with a single test.

mod in_process;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use in_process::{Collector, noauth_config, start_connector, start_engine};
use opentelemetry::trace::SpanId;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData};
use serde_json::{Value, json};

/// The query: the movies, with their actors through a relationship on the same connector.
const QUERY: &str = "query StageSpans { MovieMany { title rating Actors { name } } }";

/// The root span, opened by `graphql_request_tracing_middleware`.
const ROOT: &str = "/graphql";

/// Each stage of the budget table up to "Assemble and serialize": the stage, a span that times
/// it, and the span it must sit directly under.
const STAGES: &[(&str, &str, &str)] = &[
    ("Auth (JWT)", "authentication_middleware", ROOT),
    ("Parse", "parse", "execute_query"),
    ("Normalize and validate", "normalize", "execute_query"),
    ("IR and plan", "generate_ir", "execute_query"),
    ("IR and plan", "plan", "execute_query"),
    (
        "NDC request build",
        "build_ndc_request",
        "execute_query_field_plan",
    ),
    ("Connector round trip", "send_request", "query_post"),
    ("Connector round trip", "read_response_body", "query_post"),
    (
        "Decode connector response",
        "deserialize_response",
        "query_post",
    ),
    (
        "Assemble and serialize",
        "process_response",
        "execute_query_field_plan",
    ),
    ("Assemble and serialize", "assemble_response", "execute"),
    ("Assemble and serialize", "serialize_response", ROOT),
    ("Assemble and serialize", "write_response", ROOT),
];

#[tokio::test(flavor = "multi_thread")]
async fn every_budget_stage_is_one_span_under_the_root() {
    let collector = Collector::default();
    opentelemetry::global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_sampler(Sampler::AlwaysOn)
            .with_span_processor(collector.clone())
            .build(),
    );

    let connector = start_connector().await;
    let engine = start_engine(&format!("http://{connector}"), &noauth_config()).await;

    let response = reqwest::Client::new()
        .post(format!("http://{engine}/graphql"))
        .json(&json!({ "query": QUERY }))
        .send()
        .await
        .expect("the request should be sent");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.expect("the body should be JSON");
    assert!(body.get("errors").is_none(), "the query failed: {body}");
    let movies = body["data"]["MovieMany"]
        .as_array()
        .expect("MovieMany should be a list");
    assert!(
        movies.iter().any(|movie| movie["Actors"]
            .as_array()
            .is_some_and(|actors| !actors.is_empty())),
        "the relationship returned no actors: {body}"
    );

    // The root span ends when the server drops the response body, which can be just after
    // the client has read it.
    let deadline = Instant::now() + Duration::from_secs(10);
    let spans = loop {
        let spans = collector.spans();
        if spans.iter().any(|span| span.name == ROOT) {
            break spans;
        }
        assert!(
            Instant::now() < deadline,
            "the root span never ended; spans:\n{}",
            tree(&spans)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let roots: Vec<&SpanData> = spans.iter().filter(|span| span.name == ROOT).collect();
    assert_eq!(roots.len(), 1, "one root span expected:\n{}", tree(&spans));
    let root = roots[0];
    assert_eq!(
        root.parent_span_id,
        SpanId::INVALID,
        "the root span has a parent:\n{}",
        tree(&spans)
    );
    let by_id: HashMap<SpanId, &SpanData> = spans
        .iter()
        .map(|span| (span.span_context.span_id(), span))
        .collect();

    let mut problems = Vec::new();
    for &(stage, name, parent) in STAGES {
        let found: Vec<&SpanData> = spans.iter().filter(|span| span.name == name).collect();
        let [span] = found.as_slice() else {
            problems.push(format!(
                "{stage}: span `{name}` appears {} times, not once",
                found.len()
            ));
            continue;
        };
        if span.span_context.trace_id() != root.span_context.trace_id() {
            problems.push(format!("{stage}: `{name}` is in another trace"));
        }
        let parent_name = by_id
            .get(&span.parent_span_id)
            .map_or("(none)", |p| p.name.as_ref());
        if parent_name != parent {
            problems.push(format!(
                "{stage}: `{name}` is under `{parent_name}`, not `{parent}`"
            ));
        }
        if !ancestors(span, &by_id).any(|a| a.span_context.span_id() == root.span_context.span_id())
        {
            problems.push(format!("{stage}: `{name}` is not under the root span"));
        }
        if span.start_time < root.start_time || span.end_time > root.end_time {
            problems.push(format!(
                "{stage}: `{name}` is not inside the root span's time"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "{}\nspans:\n{}",
        problems.join("\n"),
        tree(&spans)
    );
}

/// The span's parent, its parent, and so on, among the collected spans.
fn ancestors<'a>(
    span: &'a SpanData,
    by_id: &'a HashMap<SpanId, &'a SpanData>,
) -> impl Iterator<Item = &'a SpanData> {
    std::iter::successors(by_id.get(&span.parent_span_id).copied(), |span| {
        by_id.get(&span.parent_span_id).copied()
    })
}

/// The collected spans as an indented tree, for failure messages.
fn tree(spans: &[SpanData]) -> String {
    fn walk(out: &mut String, spans: &[SpanData], parent: SpanId, depth: usize) {
        let mut children: Vec<&SpanData> = spans
            .iter()
            .filter(|span| span.parent_span_id == parent)
            .collect();
        children.sort_by_key(|span| span.start_time);
        for span in children {
            let micros = span
                .end_time
                .duration_since(span.start_time)
                .unwrap_or_default()
                .as_micros();
            let _ = writeln!(
                out,
                "{:indent$}{} ({micros} µs)",
                "",
                span.name,
                indent = depth * 2
            );
            walk(out, spans, span.span_context.span_id(), depth + 1);
        }
    }
    let mut out = String::new();
    walk(&mut out, spans, SpanId::INVALID, 0);
    out
}
