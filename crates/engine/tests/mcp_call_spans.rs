//! A `tools/call` on `/mcp` (`docs/adr/0016-crates-mcp-shape.md`, "The request path, in
//! order"): the `mcp` span with its `decode`, `plan`, `execute` and `write` children, so
//! ADR 0017's "MCP layer, its own time" (the `mcp` span minus those children) is measurable,
//! and the `Server-Timing` header on the reply. As on `/graphql`, the root span stays open
//! until the reply is written (`write_response`).
//!
//! The call is `query_movies` with its actors, the MCP twin of the stage tests' reference
//! query (one model and one same-connector relationship). It goes over TCP through the
//! engine's own router to the custom connector, which runs in this process, so the test is
//! offline. Every span that ends is collected in memory.
//!
//! The tracer provider is global to the process, so this file is a test binary of its own
//! with a single test.

mod in_process;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use in_process::{Collector, noauth_config, start_connector, start_engine};
use opentelemetry::trace::SpanId;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData};
use serde_json::{Value, json};

const VERSION: &str = "2026-07-28";

/// The request's root span, opened by the route's tracing middleware.
const ROOT: &str = "/mcp";

/// The MCP layer's span, around `mcp::handle`.
const MCP: &str = "mcp";

/// The children of the `mcp` span, in the order they run.
const CHILDREN: &[&str] = &["decode", "plan", "execute", "write"];

/// The stages the reply's `Server-Timing` names, in the header's order.
const CALL_STAGES: &[&str] = &[
    "authentication_middleware",
    "decode",
    "plan",
    "build_ndc_request",
    "send_request",
    "read_response_body",
    "deserialize_response",
    "write",
    "total",
];

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_call_has_its_stage_spans_under_the_mcp_span() {
    let collector = Collector::default();
    opentelemetry::global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_sampler(Sampler::AlwaysOn)
            .with_span_processor(collector.clone())
            .build(),
    );

    let connector = start_connector().await;
    let engine = start_engine(&format!("http://{connector}"), &noauth_config()).await;

    let arguments = json!({
        "fields": ["title", "rating"],
        "include": { "Actors": { "fields": ["name"] } },
    });
    let response = reqwest::Client::new()
        .post(format!("http://{engine}/mcp"))
        .header("content-type", "application/json")
        .header("mcp-protocol-version", VERSION)
        .header("mcp-method", "tools/call")
        .header("mcp-name", "query_movies")
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {},
                    },
                    "name": "query_movies",
                    "arguments": arguments,
                },
            })
            .to_string(),
        )
        .send()
        .await
        .expect("the request should be sent");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let timing = response
        .headers()
        .get("server-timing")
        .expect("Server-Timing on the reply")
        .to_str()
        .expect("an ASCII header")
        .to_owned();
    let body: Value = response.json().await.expect("the body should be JSON");
    let result = &body["result"];
    assert!(result.get("isError").is_none(), "the call failed: {body}");
    assert_eq!(result["content"], json!([]), "{body}");
    let movies = result["structuredContent"]["rows"]
        .as_array()
        .expect("rows should be a list");
    assert!(
        movies.iter().any(|movie| movie["Actors"]
            .as_array()
            .is_some_and(|actors| !actors.is_empty())),
        "the include returned no actors: {body}"
    );
    for movie in movies {
        let keys: Vec<&str> = movie
            .as_object()
            .expect("a row is an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["title", "rating", "Actors"], "{body}");
    }

    // The header: every stage of the call, in pipeline order, then `total`.
    let names: Vec<&str> = timing
        .split(", ")
        .map(|metric| metric.split(';').next().unwrap_or_default())
        .collect();
    assert_eq!(names, CALL_STAGES, "{timing}");

    // The root span ends when the server drops the response body, which can be just after
    // the client has read it.
    let deadline = Instant::now() + Duration::from_secs(10);
    let spans = loop {
        let spans = collector.spans();
        if spans.iter().any(|span| span.name == ROOT) {
            break spans;
        }
        assert!(Instant::now() < deadline, "the root span never ended");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let by_id: HashMap<SpanId, &SpanData> = spans
        .iter()
        .map(|span| (span.span_context.span_id(), span))
        .collect();
    let parent_name = |span: &SpanData| {
        by_id
            .get(&span.parent_span_id)
            .map_or("(none)", |parent| parent.name.as_ref())
            .to_owned()
    };
    let once = |name: &str| -> &SpanData {
        let found: Vec<&SpanData> = spans.iter().filter(|span| span.name == name).collect();
        let [span] = found.as_slice() else {
            panic!("span `{name}` appears {} times, not once", found.len());
        };
        span
    };

    let root = once(ROOT);
    assert_eq!(
        root.parent_span_id,
        SpanId::INVALID,
        "the root span has a parent"
    );
    let mcp = once(MCP);
    assert_eq!(parent_name(mcp), ROOT);
    let mut previous_end = mcp.start_time;
    for &child in CHILDREN {
        let span = once(child);
        assert_eq!(
            parent_name(span),
            MCP,
            "`{child}` is not a child of `{MCP}`"
        );
        assert!(
            span.start_time >= mcp.start_time && span.end_time <= mcp.end_time,
            "`{child}` is not inside the `{MCP}` span's time"
        );
        assert!(
            span.start_time >= previous_end,
            "`{child}` starts before the previous child ends"
        );
        previous_end = span.end_time;
    }
    // As on `/graphql`, the root covers writing the reply: a `write_response` child of the
    // root, after the `mcp` span, that ends before the root does.
    let written = once("write_response");
    assert_eq!(parent_name(written), ROOT);
    assert!(
        written.start_time >= mcp.end_time,
        "`write_response` starts before the `{MCP}` span ends"
    );
    assert!(
        written.end_time <= root.end_time,
        "the root span ends before the reply is written"
    );
    // The connector round trip is inside `execute`.
    let send = once("send_request");
    let execute = once("execute");
    assert!(
        std::iter::successors(by_id.get(&send.parent_span_id).copied(), |span| {
            by_id.get(&span.parent_span_id).copied()
        })
        .any(|ancestor| ancestor.span_context.span_id() == execute.span_context.span_id()),
        "`send_request` is not under `execute`"
    );
}
