//! Instruction counts of a compact-mode `tools/list` request on the 50-, 500-
//! and 2,000-model light synthetic supergraphs with 10 roles (#102: the count
//! on 2,000 models within 10% of the count on 50).
//!
//! The same request as `iai_mcp_tools_list`: `mcp::handle` on a well-formed
//! 2026-07-28 `tools/list`, for `role01` (called through one boxed closure
//! that owns the session), with the default
//! settings (`auto`: every role of these presets sees every model, past the
//! compact threshold). Resolving the 2,000-model preset in the setup takes
//! minutes under valgrind, so this target is not named `iai_*` and is not in
//! the pull-request gate (spec 14, "Expensive checks run on demand"). Run it
//! by hand (Linux, valgrind, `iai-callgrind-runner`; `.github/boat/setup --bench`):
//!
//! ```text
//! cargo bench --locked -p mcp --bench mcp_tools_list_presets
//! ```

use std::future::Future;
use std::hint::black_box;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use mcp::{Catalog, EngineContext, McpSettings};
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Permissions, Shape, to_bytes};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The catalog, metadata, session and headers, owned by one closure that
/// answers a body with `mcp::handle`, so the session's type is never named
/// here.
struct Input {
    handle: Box<dyn Fn(Bytes) -> Response>,
    body: Bytes,
}

/// Setup: the light preset of `models` models and 10 roles, its catalog, and
/// one `tools/list` request, as rmcp sends it.
fn setup(models: usize) -> Input {
    let shape = Shape::new(models, 10)
        .expect("a preset shape")
        .with_permissions(Permissions::Light);
    let text = String::from_utf8(to_bytes(&shape, DEFAULT_CONNECTOR_URL))
        .expect("the generator writes UTF-8");
    let metadata = open_dds::Metadata::from_json_str(&text).expect("the metadata parses");
    let (metadata, _) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    let (catalog, _) = Catalog::new(&metadata, &McpSettings::default());
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("accept", "application/json, text/event-stream"),
        ("content-type", "application/json"),
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/list"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    let body = Bytes::from_static(
        br#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"rmcp","version":"3.12.1"}}}}"#,
    );
    let http_context = engine_types::HttpContext {
        client: reqwest::Client::new(),
        ndc_response_size_limit: None,
        ndc_flights: None,
    };
    // `role01`, with no session variables, read with the session's serde derive.
    let session = serde_json::from_value(serde_json::json!({ "role": "role01", "variables": {} }))
        .expect("a session");
    let handle = move |body: Bytes| {
        let engine = EngineContext {
            metadata: &metadata,
            http_context: &http_context,
            expose_internal_errors: engine_types::ExposeInternalErrors::Censor,
        };
        ready(mcp::handle(
            black_box(&catalog),
            engine,
            black_box(&session),
            black_box(&headers),
            body,
        ))
    };
    Input {
        handle: Box::new(handle),
        body,
    }
}

/// `handle` awaits nothing for a list method, so one poll finishes it.
fn ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("tools/list awaited something"),
    }
}

#[library_benchmark]
#[bench::models_50(setup(50))]
#[bench::models_500(setup(500))]
#[bench::models_2000(setup(2_000))]
fn compact_tools_list(input: Input) -> (Input, Response) {
    let response = (input.handle)(input.body.clone());
    assert_eq!(response.status(), http::StatusCode::OK);
    (input, response)
}

library_benchmark_group!(
    name = mcp_tools_list_presets;
    benchmarks = compact_tools_list
);

main!(library_benchmark_groups = mcp_tools_list_presets);
