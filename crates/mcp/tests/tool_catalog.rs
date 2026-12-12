//! The per-model tools of each role's `tools/list` (ADR 0016, "Which models,
//! fields and relationships a role sees" and "Compiled tools"), at the crate's
//! external seam: a `Catalog` built from fixture metadata, then `tools/list`
//! through `mcp::handle`.
//!
//! - Catalog-size snapshots (spec 14) per fixture role: tool count, the byte
//!   size of each list body and the tool names, on the chinook workload's
//!   metadata, the JSON:API golden tests' (19 models, 30 relationships, six
//!   commands) and an aggregates fixture of the engine's tests. The chinook
//!   `admin` list is snapshotted whole, so a schema change shows in review.
//! - Visibility: a role never lists a model, field, include or function it
//!   cannot see.
//! - Tool mode, description cutting, and that every `$ref` of every schema
//!   resolves inside its own tool.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use hasura_authn_core::Session;
use http::{HeaderMap, HeaderValue, StatusCode};
use http_body_util::BodyExt;
use mcp::{Catalog, EngineContext, McpSettings, ToolMode, Warning};
use open_dds::permissions::Role;
use serde_json::{Value, json};

/// Spec 02, "Other system targets": `tools/list` size.
const MAX_BYTES_PER_TOOL: usize = 2_560;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path:?}: {e}"))
}

/// The subgraphs of every file, in order, under one version, as the latency
/// harness composes a workload's metadata; and the objects of any file's
/// `supergraph`, as the engine's tests merge their common metadata.
fn compose(files: &[PathBuf]) -> Value {
    let mut version = None;
    let mut subgraphs = Vec::new();
    let mut supergraph = Vec::new();
    for file in files {
        let document = read_json(file);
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

/// The chinook workload's metadata (`crates/latency-harness/workloads/chinook.json`).
fn chinook() -> Value {
    let workload = read_json(&repo().join("crates/latency-harness/workloads/chinook.json"));
    let files: Vec<PathBuf> = workload["stack"]["engine"]["metadata"]
        .as_array()
        .expect("the workload's metadata files")
        .iter()
        .map(|file| repo().join(file.as_str().expect("a path")))
        .collect();
    compose(&files)
}

/// The JSON:API golden tests' metadata: the relationship-heavy fixture.
fn relationships() -> Value {
    read_json(&repo().join("crates/jsonapi/tests/static/metadata.json"))
}

/// An engine fixture with an AggregateExpression on its model.
fn aggregates() -> Value {
    let tests = repo().join("crates/engine/tests/execute");
    compose(&[
        tests.join("aggregates/root_field/simple_select/metadata.json"),
        tests.join("aggregates/common_metadata/pg_types.json"),
        tests.join("aggregates/common_metadata/supergraph.json"),
        tests.join("common_metadata/postgres_connector_ndc_v02_schema.json"),
        tests.join("aggregates/root_field/simple_select/metadata_ndc_v02.json"),
    ])
}

fn resolve(metadata: &Value) -> metadata_resolve::Metadata {
    let metadata =
        open_dds::Metadata::from_json_str(&metadata.to_string()).expect("the metadata parses");
    metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves")
    .0
}

struct Built {
    metadata: metadata_resolve::Metadata,
    catalog: Catalog,
    warnings: Vec<Warning>,
}

fn build(metadata: &Value, settings: &McpSettings) -> Built {
    let metadata = resolve(metadata);
    let (catalog, warnings) = Catalog::new(&metadata, settings);
    Built {
        metadata,
        catalog,
        warnings,
    }
}

/// A list result of `role`: the result object and the byte size of its prebuilt body.
async fn list(built: &Built, role: &str, method: &str) -> (Value, usize) {
    respond(built, role, method, None).await
}

/// A result of `method` for `role`, with `uri` for `resources/read`: the result
/// object and the byte size of its prebuilt body.
async fn respond(built: &Built, role: &str, method: &str, uri: Option<&str>) -> (Value, usize) {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("content-type", "application/json"),
        ("mcp-protocol-version", "2026-07-28"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert("mcp-method", HeaderValue::from_str(method).unwrap());
    let mut params = json!({ "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    } });
    if let Some(uri) = uri {
        headers.insert("mcp-name", HeaderValue::from_str(uri).unwrap());
        params["uri"] = json!(uri);
    }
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
        &Session {
            role: Role::new(role),
            variables: serde_json::from_str("{}").unwrap(),
        },
        &headers,
        Bytes::from(body.to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "{method} for {role}");
    let length: usize = response.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.len(), length, "an exact Content-Length");
    let head = br#"{"jsonrpc":"2.0","id":1,"result":"#;
    assert!(bytes.starts_with(head) && bytes.ends_with(b"}"));
    let reply: Value = serde_json::from_slice(&bytes).expect("a JSON reply");
    (reply["result"].clone(), bytes.len() - head.len() - 1)
}

async fn tools(built: &Built, role: &str) -> Vec<Value> {
    let (result, _) = list(built, role, "tools/list").await;
    result["tools"].as_array().expect("a tools array").clone()
}

fn tool<'t>(tools: &'t [Value], name: &str) -> &'t Value {
    tools
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("no tool {name} in {:?}", names(tools)))
}

fn names(tools: &[Value]) -> Vec<&str> {
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("an array: {value}"))
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect()
}

/// Per role: tool count, list body sizes, bytes per tool, tool names, and the
/// byte size of each context resource's `resources/read` body.
async fn sizes(built: &Built) -> Value {
    let mut roles = Vec::new();
    for role in &built.metadata.roles {
        let role = role.0.as_str();
        let mut bytes = serde_json::Map::new();
        for method in [
            "server/discover",
            "tools/list",
            "resources/list",
            "resources/templates/list",
        ] {
            bytes.insert(method.into(), json!(list(built, role, method).await.1));
        }
        let (result, tools_bytes) = list(built, role, "tools/list").await;
        let tools = result["tools"].as_array().unwrap();
        let mut resources = serde_json::Map::new();
        let (listed, _) = list(built, role, "resources/list").await;
        for resource in listed["resources"].as_array().unwrap() {
            let uri = resource["uri"].as_str().unwrap();
            let (_, read_bytes) = respond(built, role, "resources/read", Some(uri)).await;
            resources.insert(uri.into(), json!(read_bytes));
        }
        roles.push(json!({
            "role": role,
            "tools": tools.len(),
            "bytes": bytes,
            "bytes_per_tool": tools_bytes.checked_div(tools.len()),
            "names": names(tools),
            "resources/read": resources,
        }));
    }
    json!(roles)
}

#[tokio::test]
async fn chinook_catalog_sizes() {
    let built = build(&chinook(), &McpSettings::default());
    assert_eq!(built.warnings, [], "chinook builds without warnings");
    let sizes = sizes(&built).await;
    insta::assert_json_snapshot!("chinook_catalog_sizes", sizes);
    for role in sizes.as_array().unwrap() {
        if let Some(per_tool) = role["bytes_per_tool"].as_u64() {
            assert!(
                usize::try_from(per_tool).unwrap() <= MAX_BYTES_PER_TOOL,
                "tools/list is {per_tool} bytes per tool for {}",
                role["role"]
            );
        }
    }
}

#[tokio::test]
async fn chinook_admin_tools_list() {
    let built = build(&chinook(), &McpSettings::default());
    insta::assert_json_snapshot!("chinook_admin_tools", tools(&built, "admin").await);
}

#[tokio::test]
async fn relationship_heavy_catalog_sizes() {
    let built = build(&relationships(), &McpSettings::default());
    insta::assert_json_snapshot!(
        "relationships_catalog_warnings",
        built
            .warnings
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    insta::assert_json_snapshot!("relationships_catalog_sizes", sizes(&built).await);
}

#[tokio::test]
async fn aggregates_catalog_sizes() {
    let built = build(&aggregates(), &McpSettings::default());
    insta::assert_json_snapshot!("aggregates_catalog_sizes", sizes(&built).await);
    let tools = tools(&built, "admin").await;
    let aggregate = tool(&tools, "aggregate_invoice");
    insta::assert_json_snapshot!("aggregates_admin_aggregate_invoice", aggregate);
    let schema = &aggregate["inputSchema"];
    assert!(schema["properties"]["aggregates"].is_object(), "{schema}");
    // ndc-postgres does not group (no `query.aggregates.group_by`), so the
    // tool offers no `group_by` (#99).
    assert!(schema["properties"].get("group_by").is_none(), "{schema}");
}

/// mcpfs shows top-level arguments as CLI options. Commands keep their
/// metadata descriptions, which can be absent (e.g. `author_id` and `id`).
#[tokio::test]
async fn every_query_and_aggregate_option_has_a_description() {
    let settings = McpSettings {
        tool_mode: ToolMode::PerModel,
        ..McpSettings::default()
    };
    for metadata in [chinook(), relationships(), aggregates()] {
        let built = build(&metadata, &settings);
        for role in &built.metadata.roles {
            let role = role.0.as_str();
            for tool in tools(&built, role).await {
                let name = tool["name"].as_str().unwrap();
                if !name.starts_with("query_") && !name.starts_with("aggregate_") {
                    continue;
                }
                for (argument, schema) in tool["inputSchema"]["properties"].as_object().unwrap() {
                    assert!(
                        schema["description"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty()),
                        "{role} {name} --{argument} has no description"
                    );
                }
            }
        }
    }
}

/// Unlike Invoice, Actors supports both filtering and grouping.
#[tokio::test]
async fn aggregate_help_explains_filtering_and_group_offsets() {
    let tests = repo().join("crates/engine/tests");
    let metadata = compose(&[
        tests.join("mcp_aggregates/actors.json"),
        tests.join("execute/common_metadata/custom_connector_v02_schema.json"),
    ]);
    let built = build(&metadata, &McpSettings::default());
    let tools = tools(&built, "admin").await;
    let options = &tool(&tools, "aggregate_actors")["inputSchema"]["properties"];
    let filter = options["where"]["description"].as_str().unwrap();
    for operator in ["_and", "_or", "_not"] {
        assert!(filter.contains(operator), "{filter}");
    }
    assert_eq!(
        options["offset"]["description"],
        "Rows to skip, or groups with group_by."
    );
}

/// Every `$ref` points at a `$defs` entry of the same tool; every tool is
/// read-only, closed-world, has no `outputSchema` and a name MCP allows.
#[tokio::test]
async fn every_schema_is_self_contained() {
    fn refs<'v>(value: &'v Value, out: &mut Vec<&'v str>) {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    match (key.as_str(), value) {
                        ("$ref", Value::String(target)) => out.push(target),
                        _ => refs(value, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| refs(item, out)),
            _ => {}
        }
    }
    for metadata in [chinook(), relationships(), aggregates()] {
        let built = build(&metadata, &McpSettings::default());
        for role in &built.metadata.roles {
            for tool in tools(&built, role.0.as_str()).await {
                let name = tool["name"].as_str().unwrap();
                assert!(
                    !name.is_empty()
                        && name.len() <= 128
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "{name}"
                );
                assert_eq!(
                    tool["annotations"],
                    json!({"readOnlyHint": true, "openWorldHint": false})
                );
                assert!(tool.get("outputSchema").is_none(), "{name}");
                let schema = &tool["inputSchema"];
                assert_eq!(schema["type"], "object", "{name}");
                assert_eq!(schema["additionalProperties"], false, "{name}");
                let defs = &schema["$defs"];
                let mut found = Vec::new();
                refs(schema, &mut found);
                for target in found {
                    let def = target
                        .strip_prefix("#/$defs/")
                        .unwrap_or_else(|| panic!("{name}: {target}"));
                    assert!(defs.get(def).is_some(), "{name}: {target} is not in $defs");
                }
            }
        }
    }
}

/// Chinook's `user_relationship` role may select tracks but not albums or
/// genres: `query_tracks` names no relationship, in `include` or in `where`.
#[tokio::test]
async fn a_role_never_lists_a_relationship_whose_target_it_cannot_select() {
    let built = build(&chinook(), &McpSettings::default());
    let admin = tools(&built, "admin").await;
    let admin_tracks = &tool(&admin, "query_tracks")["inputSchema"];
    assert_eq!(
        keys(&admin_tracks["properties"]["include"]["properties"]),
        ["Album", "Genre", "TrackAlbums"]
    );

    let tools = tools(&built, "user_relationship").await;
    assert_eq!(
        names(&tools),
        ["query_tracks", "get_tracks_by_track_id_opendd"]
    );
    for tool in &tools {
        let schema = &tool["inputSchema"];
        assert!(schema["properties"].get("include").is_none(), "{schema}");
        let text = schema.to_string();
        for hidden in [
            "\"Album\"",
            "\"Genre\"",
            "TrackAlbums",
            "Albums_where",
            "Genres_where",
        ] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }
    let tracks = &tool(&tools, "query_tracks")["inputSchema"];
    let filterable = keys(&tracks["$defs"]["where"]["properties"]);
    assert!(
        filterable.iter().all(|key| [
            "TrackId_opendd",
            "Name",
            "AlbumId",
            "GenreId",
            "_and",
            "_or",
            "_not"
        ]
        .contains(key)),
        "{filterable:?}"
    );
}

/// With `Name` hidden from `user` on `Artist`, no tool of `user` names it:
/// not in `fields`, `where`, `order_by`, the flat arguments, or the `Artist`
/// include of `query_albums`.
#[tokio::test]
async fn a_hidden_field_is_never_listed() {
    let mut metadata = chinook();
    let mut hidden = 0;
    for subgraph in metadata["subgraphs"].as_array_mut().unwrap() {
        for object in subgraph["objects"].as_array_mut().unwrap() {
            if object["kind"] == "TypePermissions" && object["definition"]["typeName"] == "Artist" {
                for permission in object["definition"]["permissions"].as_array_mut().unwrap() {
                    if permission["role"] == "user" {
                        permission["output"]["allowedFields"] = json!(["ArtistId"]);
                        hidden += 1;
                    }
                }
            }
        }
    }
    assert!(hidden > 0, "the fixture has user's permissions on Artist");
    let built = build(&metadata, &McpSettings::default());

    let admin = tools(&built, "admin").await;
    let admin_artist = &tool(&admin, "query_artist")["inputSchema"]["properties"];
    assert_eq!(
        strings(&admin_artist["fields"]["items"]["enum"]),
        ["ArtistId", "Name"]
    );

    let user = tools(&built, "user").await;
    let artist = &tool(&user, "query_artist")["inputSchema"];
    assert_eq!(
        strings(&artist["properties"]["fields"]["items"]["enum"]),
        ["ArtistId"]
    );
    assert_eq!(
        strings(&artist["properties"]["order_by"]["items"]["properties"]["field"]["enum"]),
        ["ArtistId"]
    );
    assert!(
        artist["$defs"]["where"]["properties"].get("Name").is_none(),
        "{artist}"
    );
    assert!(!artist.to_string().contains("\"Name\""), "{artist}");

    let albums = &tool(&user, "query_albums")["inputSchema"];
    assert_eq!(
        strings(
            &albums["properties"]["include"]["properties"]["Artist"]["properties"]["fields"]["items"]
                ["enum"]
        ),
        ["ArtistId"]
    );
    assert!(
        albums["$defs"]["Artist_where"]["properties"]
            .get("Name")
            .is_none(),
        "{albums}"
    );
}

/// Functions follow `allowExecution` per role; the procedure never appears.
#[tokio::test]
async fn functions_follow_their_permissions_and_procedures_never_appear() {
    let built = build(&relationships(), &McpSettings::default());
    let functions = [
        "get_article_by_id",
        "get_author_by_id",
        "get_latest_article",
        "get_latest_article_id",
        "get_movie_by_id",
    ];
    let listed = |tools: &[Value]| -> Vec<String> {
        names(tools)
            .into_iter()
            .filter(|name| functions.contains(name) || name.contains("update_article"))
            .map(ToOwned::to_owned)
            .collect()
    };
    let admin = tools(&built, "admin").await;
    assert_eq!(listed(&admin), functions);
    let user_1 = tools(&built, "user_1").await;
    let user_1_functions = listed(&user_1);
    assert!(
        user_1_functions.iter().all(|name| [
            "get_article_by_id",
            "get_author_by_id",
            "get_movie_by_id"
        ]
        .contains(&name.as_str())),
        "{user_1_functions:?}"
    );
    assert_eq!(listed(&tools(&built, "user_2").await), Vec::<String>::new());

    // A function with an argument takes it; one that returns an object takes `fields`.
    let by_id = &tool(&admin, "get_article_by_id")["inputSchema"];
    assert_eq!(strings(&by_id["required"]), ["article_id"]);
    assert!(by_id["properties"]["fields"].is_object(), "{by_id}");
    let latest_id = &tool(&admin, "get_latest_article_id")["inputSchema"];
    assert_eq!(latest_id["properties"], json!({}));
}

/// `auto` gives a role per-model tools up to `compact_threshold` models it
/// sees, and compact mode above it: `list_models`, `describe_model` and
/// `query` (chinook has no function, so no `call_command`).
#[tokio::test]
async fn tool_mode_and_the_compact_threshold() {
    let metadata = chinook();
    let count = |settings: McpSettings| {
        let metadata = metadata.clone();
        async move {
            let built = build(&metadata, &settings);
            (
                tools(&built, "admin").await.len(),
                tools(&built, "user_relationship").await.len(),
            )
        }
    };
    let default = count(McpSettings::default()).await;
    assert!(default.0 > 0 && default.1 > 0, "{default:?}");

    // admin sees four models, user_relationship one.
    let auto_three = count(McpSettings {
        tool_mode: ToolMode::Auto,
        compact_threshold: 3,
        ..McpSettings::default()
    })
    .await;
    assert_eq!(auto_three, (3, default.1));
    let auto_four = count(McpSettings {
        tool_mode: ToolMode::Auto,
        compact_threshold: 4,
        ..McpSettings::default()
    })
    .await;
    assert_eq!(auto_four, default);

    let per_model = count(McpSettings {
        tool_mode: ToolMode::PerModel,
        compact_threshold: 0,
        ..McpSettings::default()
    })
    .await;
    assert_eq!(per_model, default);
    let compact = count(McpSettings {
        tool_mode: ToolMode::Compact,
        ..McpSettings::default()
    })
    .await;
    assert_eq!(compact, (3, 3));
}

/// The limits in the schema are the settings'.
#[tokio::test]
async fn limits_come_from_the_settings() {
    let built = build(
        &chinook(),
        &McpSettings {
            default_limit: 7,
            max_limit: 70,
            ..McpSettings::default()
        },
    );
    let tools = tools(&built, "admin").await;
    let limit = &tool(&tools, "query_albums")["inputSchema"]["properties"]["limit"];
    assert_eq!(
        *limit,
        json!({
            "type": "integer", "minimum": 0, "maximum": 70, "default": 7,
            "description": "Max rows to return."
        })
    );
}

/// A description over `max_description_chars` is cut on a character boundary,
/// with a warning.
#[tokio::test]
async fn descriptions_are_cut_on_a_character_boundary() {
    let mut metadata = chinook();
    for subgraph in metadata["subgraphs"].as_array_mut().unwrap() {
        for object in subgraph["objects"].as_array_mut().unwrap() {
            if object["kind"] == "Model" && object["definition"]["name"] == "Albums" {
                object["definition"]["description"] = json!("Ålbüms of every ärtist");
            }
        }
    }
    let built = build(
        &metadata,
        &McpSettings {
            max_description_chars: 4,
            ..McpSettings::default()
        },
    );
    assert_eq!(
        built.warnings,
        [
            Warning::DescriptionCut {
                tool: "query_albums".to_owned(),
                what: "description".to_owned(),
            },
            // The same description in the model's card (#101).
            Warning::ResourceDescriptionCut {
                resource: "mokeql://model/Albums".to_owned(),
                what: "description".to_owned(),
            },
        ]
    );
    let tools = tools(&built, "admin").await;
    assert_eq!(tool(&tools, "query_albums")["description"], "Ålbü");
    // Generated descriptions are not cut.
    assert_eq!(
        tool(&tools, "query_artist")["description"],
        "Rows of the Artist model."
    );
}

/// Flat equality arguments: the unique identifier and relationship source
/// fields, in snake_case; `get_<model>_by_<key>` per unique identifier.
#[tokio::test]
async fn flat_and_key_arguments() {
    let built = build(&chinook(), &McpSettings::default());
    let tools = tools(&built, "admin").await;
    let tracks = &tool(&tools, "query_tracks")["inputSchema"]["properties"];
    let flat: BTreeSet<&str> = keys(tracks)
        .into_iter()
        .filter(|key| {
            ![
                "fields", "where", "order_by", "limit", "offset", "include", "args",
            ]
            .contains(key)
        })
        .collect();
    assert_eq!(
        flat,
        BTreeSet::from(["track_id_opendd", "album_id", "genre_id"])
    );
    let get = &tool(&tools, "get_tracks_by_track_id_opendd")["inputSchema"];
    assert_eq!(strings(&get["required"]), ["track_id_opendd"]);
    assert_eq!(get["properties"]["track_id_opendd"]["type"], "integer");
}
