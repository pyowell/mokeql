//! Instruction counts of a `tools/list` request, for the pull-request gate.
//!
//! `mcp::handle` on a well-formed 2026-07-28 `tools/list` request: the header and
//! `_meta` checks, dispatch, then the prebuilt body written around the request id.
//! The catalog, the metadata, the session and the request are built in the setup,
//! which is not counted; the response is returned, so freeing it is not counted
//! either. `admin` of the JSON:API golden tests' metadata lists its per-model
//! tools; the prebuilt body is sent as its own chunk, never copied, so the count
//! is the MCP layer's fixed cost whatever the list's size.
//!
//! `legacy_tools_list` is the same list for a 2025-11-25 client (dual-era, #106):
//! the era test, the generic envelope without `_meta`, and the 2026-07-28 body's
//! members sent as a slice. `tools_list` is the gate's check that the
//! 2026-07-28 path pays nothing for the legacy one.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace on a
//! pull request's head and on its merge base, and fails on an instruction-count
//! regression over 3%. Needs Linux, valgrind and `iai-callgrind-runner`
//! (`.github/boat/setup --bench`).

use std::future::Future;
use std::hint::black_box;
use std::path::Path;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use axum::response::Response;
use bytes::Bytes;
use hasura_authn_core::Session;
use http::{HeaderMap, HeaderValue};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use mcp::{Catalog, EngineContext, McpSettings};
use open_dds::permissions::Role;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

struct Input {
    metadata: metadata_resolve::Metadata,
    http_context: engine_types::HttpContext,
    catalog: Catalog,
    session: Session,
    headers: HeaderMap,
    body: Bytes,
}

/// Setup: the catalog and one 2026-07-28 `tools/list` request, as rmcp sends it.
fn setup() -> Input {
    setup_with(
        "2026-07-28",
        Some("tools/list"),
        br#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"rmcp","version":"3.12.1"}}}}"#,
    )
}

/// Setup: the same `tools/list` from a 2025-11-25 client, as rmcp sends it
/// after `initialize` (dual-era, #106): `MCP-Protocol-Version` only, no `_meta`.
fn setup_legacy() -> Input {
    setup_with(
        "2025-11-25",
        None,
        br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    )
}

fn setup_with(version: &'static str, method: Option<&'static str>, body: &'static [u8]) -> Input {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../jsonapi/tests/static/metadata.json");
    let text = std::fs::read_to_string(path).expect("read the fixture metadata");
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
        ("mcp-protocol-version", version),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if let Some(method) = method {
        headers.insert("mcp-method", HeaderValue::from_static(method));
    }
    let body = Bytes::from_static(body);
    Input {
        metadata,
        http_context: engine_types::HttpContext {
            client: reqwest::Client::new(),
            ndc_response_size_limit: None,
            ndc_flights: None,
        },
        catalog,
        session: Session {
            role: Role::new("admin"),
            variables: serde_json::from_str("{}").expect("no session variables"),
        },
        headers,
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
#[bench::tools_list(setup())]
#[bench::legacy_tools_list(setup_legacy())]
fn tools_list(input: Input) -> (Input, Response) {
    let engine = EngineContext {
        metadata: &input.metadata,
        http_context: &input.http_context,
        expose_internal_errors: engine_types::ExposeInternalErrors::Censor,
    };
    let response = ready(mcp::handle(
        black_box(&input.catalog),
        engine,
        black_box(&input.session),
        black_box(&input.headers),
        input.body.clone(),
    ));
    assert_eq!(response.status(), http::StatusCode::OK);
    (input, response)
}

library_benchmark_group!(
    name = mcp_tools_list;
    benchmarks = tools_list
);

main!(library_benchmark_groups = mcp_tools_list);
