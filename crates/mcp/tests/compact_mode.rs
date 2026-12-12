//! Compact mode (ADR 0016, "Tool modes", #102) at the crate's external seam: a
//! `Catalog` built from metadata, then requests through `mcp::handle`.
//!
//! - Which tools each mode lists, on the chinook workload's metadata and the
//!   500-model, 10-role light synthetic supergraph.
//! - `tools/list` in compact mode does not grow with the model count: the
//!   50-, 500- and 2,000-model light presets (10 roles) write one shared
//!   snapshot, `compact_tools_list_sizes`, so their byte sizes are equal. The
//!   2,000-model preset takes most of a minute to resolve in a debug build,
//!   so its test runs in release builds only:
//!
//!   ```text
//!   .github/boat/run cargo nextest run --release --locked -p mcp --test compact_mode
//!   ```
//! - `list_models` and `describe_model` answered from prebuilt bytes, and
//!   refused arguments as `isError` results.

use std::path::Path;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode};
use http_body_util::BodyExt;
use mcp::{Catalog, EngineContext, McpSettings, ToolMode};
use serde_json::{Value, json};
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Permissions, Shape, to_bytes};

const COMPACT_TOOLS: [&str; 3] = ["list_models", "describe_model", "query"];

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path:?}: {e}"))
}

/// The chinook workload's metadata (`crates/latency-harness/workloads/chinook.json`),
/// composed as `tool_catalog.rs` composes it.
fn chinook() -> Value {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workload = read_json(&repo.join("crates/latency-harness/workloads/chinook.json"));
    let mut version = None;
    let mut subgraphs = Vec::new();
    let mut supergraph = Vec::new();
    for file in workload["stack"]["engine"]["metadata"]
        .as_array()
        .expect("the workload's metadata files")
    {
        let document = read_json(&repo.join(file.as_str().expect("a path")));
        version.get_or_insert_with(|| document["version"].clone());
        if let Some(these) = document["subgraphs"].as_array() {
            subgraphs.extend(these.iter().cloned());
        }
        if let Some(objects) = document["supergraph"]["objects"].as_array() {
            supergraph.extend(objects.iter().cloned());
        }
    }
    let mut composed = json!({ "version": version.expect("a file"), "subgraphs": subgraphs });
    if !supergraph.is_empty() {
        composed["supergraph"] = json!({ "objects": supergraph });
    }
    composed
}

/// The light synthetic supergraph of `models` models and 10 roles.
fn light(models: usize) -> Value {
    let shape = Shape::new(models, 10)
        .expect("a preset shape")
        .with_permissions(Permissions::Light);
    serde_json::from_slice(&to_bytes(&shape, DEFAULT_CONNECTOR_URL)).expect("the generator's JSON")
}

struct Built {
    metadata: metadata_resolve::Metadata,
    catalog: Catalog,
}

fn build(metadata: &Value, settings: &McpSettings) -> Built {
    let metadata =
        open_dds::Metadata::from_json_str(&metadata.to_string()).expect("the metadata parses");
    let (metadata, _) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    let (catalog, _) = Catalog::new(&metadata, settings);
    Built { metadata, catalog }
}

fn compact() -> McpSettings {
    McpSettings {
        tool_mode: ToolMode::Compact,
        ..McpSettings::default()
    }
}

/// The result of `method` for `role` with `params` (beside `_meta`), and the
/// byte size of the reply body.
async fn respond(
    built: &Built,
    role: &str,
    method: &str,
    name: Option<&str>,
    mut params: Value,
) -> (Value, usize) {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static("2026-07-28"),
    );
    headers.insert("mcp-method", HeaderValue::from_str(method).unwrap());
    if let Some(name) = name {
        headers.insert("mcp-name", HeaderValue::from_str(name).unwrap());
    }
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let http_context = engine_types::HttpContext {
        client: reqwest::Client::new(),
        ndc_response_size_limit: None,
        ndc_flights: None,
    };
    let response = mcp::handle(
        &built.catalog,
        EngineContext {
            metadata: &built.metadata,
            http_context: &http_context,
            expose_internal_errors: engine_types::ExposeInternalErrors::Censor,
        },
        // A session of `role` with no variables, read with its serde derive.
        &serde_json::from_value(json!({ "role": role, "variables": {} })).expect("a session"),
        &headers,
        Bytes::from(body.to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "{method} for {role}");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let reply: Value = serde_json::from_slice(&bytes).expect("a JSON reply");
    (reply["result"].clone(), bytes.len())
}

async fn tools(built: &Built, role: &str) -> (Vec<Value>, usize) {
    let (result, bytes) = respond(built, role, "tools/list", None, json!({})).await;
    (
        result["tools"].as_array().expect("a tools array").clone(),
        bytes,
    )
}

fn names(tools: &[Value]) -> Vec<&str> {
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

async fn call(built: &Built, role: &str, tool: &str, arguments: Value) -> Value {
    respond(
        built,
        role,
        "tools/call",
        Some(tool),
        json!({ "name": tool, "arguments": arguments }),
    )
    .await
    .0
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("a text block")
}

#[tokio::test]
async fn each_mode_lists_its_tools_on_chinook() {
    let metadata = chinook();
    let per_model = build(&metadata, &McpSettings::default());
    let (admin, _) = tools(&per_model, "admin").await;
    assert!(
        names(&admin).contains(&"query_albums"),
        "{:?}",
        names(&admin)
    );

    let built = build(&metadata, &compact());
    for role in &built.metadata.roles {
        let (listed, _) = tools(&built, &role.0).await;
        // The chinook metadata has no function: no `call_command`.
        assert_eq!(names(&listed), COMPACT_TOOLS, "{role}");
    }
    insta::assert_json_snapshot!(
        "chinook_admin_compact_tools",
        tools(&built, "admin").await.0
    );

    // `auto` past the threshold: admin sees four models, user_relationship one.
    let auto = build(
        &metadata,
        &McpSettings {
            tool_mode: ToolMode::Auto,
            compact_threshold: 3,
            ..McpSettings::default()
        },
    );
    assert_eq!(names(&tools(&auto, "admin").await.0), COMPACT_TOOLS);
    let (user, _) = tools(&auto, "user_relationship").await;
    assert_eq!(
        names(&user),
        ["query_tracks", "get_tracks_by_track_id_opendd"]
    );
}

/// Per role: the tool names and the byte size of the `tools/list` reply.
async fn compact_sizes(built: &Built) -> Value {
    let mut roles = Vec::new();
    for role in &built.metadata.roles {
        let (listed, bytes) = tools(built, &role.0).await;
        roles.push(json!({ "role": role.0, "names": names(&listed), "bytes": bytes }));
    }
    json!(roles)
}

/// Every role of a light preset sees every model, past the default threshold:
/// the default settings (`auto`) list the compact tools.
async fn preset_sizes(models: usize) -> Value {
    let built = build(&light(models), &McpSettings::default());
    let sizes = compact_sizes(&built).await;
    for role in sizes.as_array().unwrap() {
        assert_eq!(role["names"], json!(COMPACT_TOOLS), "{models} models");
    }
    sizes
}

#[tokio::test]
async fn compact_tools_list_on_50_models() {
    insta::assert_json_snapshot!("compact_tools_list_sizes", preset_sizes(50).await);
}

#[tokio::test]
async fn compact_tools_list_on_500_models() {
    insta::assert_json_snapshot!("compact_tools_list_sizes", preset_sizes(500).await);
}

#[tokio::test]
#[cfg_attr(
    debug_assertions,
    ignore = "resolving 2,000 models takes most of a minute in a debug build"
)]
async fn compact_tools_list_on_2000_models() {
    insta::assert_json_snapshot!("compact_tools_list_sizes", preset_sizes(2_000).await);
}

#[tokio::test]
async fn per_model_mode_lists_every_model_of_the_500_model_preset() {
    let built = build(
        &light(500),
        &McpSettings {
            tool_mode: ToolMode::PerModel,
            ..McpSettings::default()
        },
    );
    let (admin, _) = tools(&built, "admin").await;
    assert!(admin.len() >= 1_000, "{} tools", admin.len());
}

#[tokio::test]
async fn list_models_and_describe_model_answer_from_the_catalog() {
    let built = build(&chinook(), &compact());

    let list = call(&built, "admin", "list_models", json!({})).await;
    assert!(list.get("isError").is_none(), "{list}");
    for model in ["Artist", "Albums", "Tracks", "Genres"] {
        assert!(text(&list).contains(&format!("`{model}`")), "{list}");
    }
    let list = call(&built, "user_relationship", "list_models", json!({})).await;
    assert!(text(&list).contains("`Tracks`"), "{list}");
    assert!(!text(&list).contains("`Albums`"), "{list}");

    let card = call(
        &built,
        "admin",
        "describe_model",
        json!({ "model": "Albums" }),
    )
    .await;
    let (read, _) = respond(
        &built,
        "admin",
        "resources/read",
        Some("mokeql://model/Albums"),
        json!({ "uri": "mokeql://model/Albums" }),
    )
    .await;
    assert_eq!(text(&card), read["contents"][0]["text"], "the card");

    let refused = call(
        &built,
        "user_relationship",
        "describe_model",
        json!({ "model": "Albums" }),
    )
    .await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        text(&refused).contains("unknown model `Albums`"),
        "{refused}"
    );

    let refused = call(
        &built,
        "admin",
        "query",
        json!({ "request": { "version": "v1", "queries": { "a": { "model": {
            "subgraph": "default", "modelName": "Albums", "limit": 5000,
            "selection": { "t": { "field": { "fieldName": "Title" } } },
        } } } } }),
    )
    .await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(
        text(&refused),
        "query `a`: limit 5000 is over the maximum of 1000"
    );
}
