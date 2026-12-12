//! `resources/read` of a model card against `tools/list` of the same size, in
//! `mcp::handle` (#101): both are answered from prebuilt bytes, so their times
//! should be within 10 % of each other.
//!
//! ```text
//! .github/boat/run cargo bench --locked -p mcp --bench resources_read
//! ```
//!
//! The setup builds the chinook workload's catalog with a description on one
//! field of `Track`, padded so that `admin`'s `Tracks` card and
//! `user_relationship`'s `tools/list` (the two tools of `Tracks`) are replies of
//! exactly the same size. Each is then
//! one well-formed 2026-07-28 request, as rmcp sends it, polled once: header
//! and `_meta` checks, dispatch, and the reply around the prebuilt body.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use axum::response::Response;
use bytes::Bytes;
use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use hasura_authn_core::Session;
use http::{HeaderMap, HeaderValue, StatusCode};
use mcp::{Catalog, EngineContext, McpSettings};
use open_dds::permissions::Role;
use serde_json::{Value, json};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).expect("read a fixture");
    serde_json::from_str(&text).expect("a JSON fixture")
}

/// The chinook workload's metadata files, as one metadata document.
fn chinook() -> Value {
    let workload = read_json(&repo().join("crates/latency-harness/workloads/chinook.json"));
    let mut version = None;
    let mut subgraphs = Vec::new();
    for file in workload["stack"]["engine"]["metadata"].as_array().unwrap() {
        let document = read_json(&repo().join(file.as_str().unwrap()));
        version.get_or_insert_with(|| document["version"].clone());
        subgraphs.extend(document["subgraphs"].as_array().unwrap().iter().cloned());
    }
    json!({ "version": version.unwrap(), "subgraphs": subgraphs })
}

struct Fixture {
    metadata: metadata_resolve::Metadata,
    catalog: Catalog,
}

fn fixture(metadata: &Value) -> Fixture {
    let metadata =
        open_dds::Metadata::from_json_str(&metadata.to_string()).expect("the metadata parses");
    let (metadata, _) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    // The padding is longer than the default cut.
    let settings = McpSettings {
        max_description_chars: 100_000,
        ..McpSettings::default()
    };
    let (catalog, _) = Catalog::new(&metadata, &settings);
    Fixture { metadata, catalog }
}

/// One request, ready to send.
struct Request {
    session: Session,
    headers: HeaderMap,
    body: Bytes,
}

fn request(role: &str, method: &str, uri: Option<&str>) -> Request {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("accept", "application/json, text/event-stream"),
        ("content-type", "application/json"),
        ("mcp-protocol-version", "2026-07-28"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert("mcp-method", HeaderValue::from_str(method).unwrap());
    let mut params = json!({ "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "rmcp", "version": "3.12.1" },
    } });
    if let Some(uri) = uri {
        headers.insert("mcp-name", HeaderValue::from_str(uri).unwrap());
        params["uri"] = json!(uri);
    }
    Request {
        session: Session {
            role: Role::new(role),
            variables: serde_json::from_str("{}").unwrap(),
        },
        headers,
        body: Bytes::from(
            json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params }).to_string(),
        ),
    }
}

/// `handle` awaits nothing for these methods, so one poll finishes it.
fn ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("a prebuilt reply awaited something"),
    }
}

fn send(
    fixture: &Fixture,
    http_context: &engine_types::HttpContext,
    request: &Request,
) -> Response {
    ready(mcp::handle(
        &fixture.catalog,
        EngineContext {
            metadata: &fixture.metadata,
            http_context,
            expose_internal_errors: engine_types::ExposeInternalErrors::Censor,
        },
        &request.session,
        &request.headers,
        request.body.clone(),
    ))
}

/// The byte size of a reply's body, from its exact `Content-Length`.
fn size(response: &Response) -> usize {
    assert_eq!(response.status(), StatusCode::OK);
    response.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[allow(clippy::print_stderr, reason = "the bench names the pair it measures")]
/// Chinook with a description of `pad` bytes on `Track.Name`: only the cards
/// carry field descriptions, so it grows the `Tracks` card and nothing else.
fn padded_chinook(pad: usize) -> Value {
    let mut metadata = chinook();
    for subgraph in metadata["subgraphs"].as_array_mut().unwrap() {
        for object in subgraph["objects"].as_array_mut().unwrap() {
            if object["kind"] == "ObjectType" && object["definition"]["name"] == "Track" {
                for field in object["definition"]["fields"].as_array_mut().unwrap() {
                    if field["name"] == "Name" && pad > 0 {
                        field["description"] = json!("a".repeat(pad));
                    }
                }
            }
        }
    }
    metadata
}

#[allow(clippy::print_stderr, reason = "the bench names the pair it measures")]
fn bench_resources_read(c: &mut Criterion) {
    let http_context = engine_types::HttpContext {
        client: reqwest::Client::new(),
        ndc_response_size_limit: None,
        ndc_flights: None,
    };
    // `user_relationship` lists the two tools of `Tracks`; `admin` reads the
    // `Tracks` card, padded to the same reply size.
    let list = request("user_relationship", "tools/list", None);
    let card = request("admin", "resources/read", Some("mokeql://model/Tracks"));
    let plain = fixture(&chinook());
    let list_size = size(&send(&plain, &http_context, &list));
    let card_size = size(&send(&plain, &http_context, &card));
    let padded = fixture(&padded_chinook(list_size - card_size));
    assert_eq!(size(&send(&padded, &http_context, &list)), list_size);
    assert_eq!(size(&send(&padded, &http_context, &card)), list_size);
    eprintln!(
        "resources/read admin mokeql://model/Tracks against tools/list user_relationship, \
         both {list_size} bytes"
    );

    let mut group = c.benchmark_group("mcp_handle");
    group.bench_function(BenchmarkId::new("resources_read", list_size), |b| {
        b.iter(|| send(&padded, &http_context, &card));
    });
    group.bench_function(BenchmarkId::new("tools_list", list_size), |b| {
        b.iter(|| send(&padded, &http_context, &list));
    });
    group.finish();
}

criterion_group!(benches, bench_resources_read);
criterion_main!(benches);
