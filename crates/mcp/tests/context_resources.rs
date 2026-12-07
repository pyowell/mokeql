//! The context resources of each role (spec 10, "Resources and prompts"):
//! `resources/list`, `resources/templates/list` and `resources/read` of
//! `mokeql://schema` and `mokeql://model/{name}`, at the crate's external seam:
//! a `Catalog` built from fixture metadata, then `mcp::handle`.
//!
//! - Snapshots of each fixture role's resource list, `mokeql://schema` and one
//!   model card, on the chinook workload's metadata, the JSON:API golden tests'
//!   (relationship-heavy) and an aggregates fixture of the engine's tests; and
//!   chinook's `Albums` card with descriptions on the model, a field and a
//!   relationship, as Markdown.
//! - Visibility: a role never lists or reads a model, field or relationship it
//!   cannot see.
//! - Every listed resource reads, with its listed size, as a cacheable,
//!   private result.
//!
//! The card sizes are in `tool_catalog.rs`'s catalog-size snapshots.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use hasura_authn_core::Session;
use http::{HeaderMap, HeaderValue, StatusCode};
use http_body_util::BodyExt;
use mcp::{Catalog, EngineContext, McpSettings, ToolMode, Warning};
use open_dds::permissions::Role;
use serde_json::{Value, json};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path:?}: {e}"))
}

/// The subgraphs of every file under one version, and the objects of any
/// file's `supergraph` (as `tool_catalog.rs` composes them).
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

/// The chinook workload's metadata.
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

/// Every OpenDD object of `metadata` of `kind`, mutably.
fn objects_mut<'v>(metadata: &'v mut Value, kind: &str) -> Vec<&'v mut Value> {
    metadata["subgraphs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .flat_map(|subgraph| subgraph["objects"].as_array_mut().unwrap().iter_mut())
        .filter(|object| object["kind"] == kind)
        .collect()
}

struct Built {
    metadata: metadata_resolve::Metadata,
    catalog: Catalog,
    warnings: Vec<Warning>,
}

fn build(metadata: &Value, settings: &McpSettings) -> Built {
    let metadata =
        open_dds::Metadata::from_json_str(&metadata.to_string()).expect("the metadata parses");
    let metadata = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves")
    .0;
    let (catalog, warnings) = Catalog::new(&metadata, settings);
    Built {
        metadata,
        catalog,
        warnings,
    }
}

/// The roles of the metadata, in order.
fn roles(built: &Built) -> Vec<String> {
    built
        .metadata
        .roles
        .iter()
        .map(|role| role.0.as_str().to_owned())
        .collect()
}

struct Reply {
    status: StatusCode,
    etag: bool,
    body: Value,
}

/// `method` for `role`, with `uri` for `resources/read`.
async fn call(built: &Built, role: &str, method: &str, uri: Option<&str>) -> Reply {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static("2026-07-28"),
    );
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
    let status = response.status();
    let etag = response.headers().contains_key("etag");
    let length: usize = response.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.len(), length, "an exact Content-Length");
    Reply {
        status,
        etag,
        body: serde_json::from_slice(&bytes).expect("a JSON reply"),
    }
}

/// The `resources` of `role`'s `resources/list`.
async fn resources(built: &Built, role: &str) -> Vec<Value> {
    let reply = call(built, role, "resources/list", None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply.body["result"]["resources"]
        .as_array()
        .expect("a resources array")
        .clone()
}

fn uris(resources: &[Value]) -> Vec<&str> {
    resources
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap())
        .collect()
}

/// The text of `uri` for `role`, checking the result's shape.
async fn read(built: &Built, role: &str, uri: &str) -> String {
    let reply = call(built, role, "resources/read", Some(uri)).await;
    assert_eq!(reply.status, StatusCode::OK, "{uri}: {}", reply.body);
    assert!(reply.etag, "{uri}");
    let result = &reply.body["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], 60_000);
    assert_eq!(result["cacheScope"], "private");
    let contents = result["contents"].as_array().expect("contents");
    assert_eq!(contents.len(), 1, "{result}");
    assert_eq!(contents[0]["uri"], uri);
    assert_eq!(contents[0]["mimeType"], "text/markdown");
    contents[0]["text"].as_str().expect("a text").to_owned()
}

/// `resources/read` of `uri` for `role` is `-32602`.
async fn assert_not_found(built: &Built, role: &str, uri: &str) {
    let reply = call(built, role, "resources/read", Some(uri)).await;
    assert_eq!(reply.status, StatusCode::OK, "{role} {uri}");
    assert_eq!(reply.body["error"]["code"], -32602, "{role} {uri}");
    assert_eq!(reply.body["id"], 1);
}

/// Per role: the resource list, `mokeql://schema` and the first model card.
/// Every listed resource reads, at its listed size.
async fn resources_of_each_role(built: &Built) -> Value {
    let mut out = serde_json::Map::new();
    for role in roles(built) {
        let listed = resources(built, &role).await;
        assert_eq!(listed[0]["uri"], "mokeql://schema", "{role}");
        for resource in &listed {
            let uri = resource["uri"].as_str().unwrap();
            assert_eq!(resource["mimeType"], "text/markdown", "{uri}");
            assert!(resource["name"].is_string() && resource["description"].is_string());
            let text = read(built, &role, uri).await;
            assert_eq!(resource["size"], text.len(), "{role} {uri}");
        }
        let card = listed.get(1).map(|card| card["uri"].as_str().unwrap());
        let mut entry = json!({
            "resources": uris(&listed),
            "schema": read(built, &role, "mokeql://schema").await,
        });
        if let Some(card) = card {
            entry["card"] = json!({ "uri": card, "text": read(built, &role, card).await });
        }
        out.insert(role, entry);
    }
    Value::Object(out)
}

#[tokio::test]
async fn chinook_resources() {
    let built = build(&chinook(), &McpSettings::default());
    assert_eq!(built.warnings, [], "chinook builds without warnings");
    insta::assert_json_snapshot!("chinook_resources", resources_of_each_role(&built).await);
}

#[tokio::test]
async fn relationship_heavy_resources() {
    let built = build(&relationships(), &McpSettings::default());
    assert_eq!(built.warnings, []);
    insta::assert_json_snapshot!(
        "relationships_resources",
        resources_of_each_role(&built).await
    );
}

#[tokio::test]
async fn aggregates_resources() {
    let built = build(&aggregates(), &McpSettings::default());
    insta::assert_json_snapshot!("aggregates_resources", resources_of_each_role(&built).await);
}

/// The model card of the note: chinook's `Albums`, with descriptions on the
/// model, a field and a relationship (chinook has none of its own). A `|` and
/// a line break in a description stay inside their table cell.
#[tokio::test]
async fn a_card_carries_the_metadata_descriptions() {
    let mut metadata = chinook();
    for model in objects_mut(&mut metadata, "Model") {
        if model["definition"]["name"] == "Albums" {
            model["definition"]["description"] =
                json!("Albums of every artist.\nOne row per release.");
        }
    }
    for object_type in objects_mut(&mut metadata, "ObjectType") {
        if object_type["definition"]["name"] == "Album" {
            for field in object_type["definition"]["fields"].as_array_mut().unwrap() {
                if field["name"] == "Title" {
                    field["description"] = json!("The album's title | as released\non the cover.");
                }
            }
        }
    }
    for relationship in objects_mut(&mut metadata, "Relationship") {
        if relationship["definition"]["sourceType"] == "Album"
            && relationship["definition"]["name"] == "Artist"
        {
            relationship["definition"]["description"] = json!("Who recorded the album.");
        }
    }
    let built = build(&metadata, &McpSettings::default());
    assert_eq!(built.warnings, []);
    let card = read(&built, "admin", "mokeql://model/Albums").await;
    insta::assert_snapshot!("chinook_admin_albums_card", card);
    assert!(card.contains("The album's title \\| as released on the cover."));
    let schema = read(&built, "admin", "mokeql://schema").await;
    insta::assert_snapshot!("chinook_admin_schema", schema);
    // The schema carries the model's first line only.
    assert!(schema.contains("Albums of every artist.\n") && !schema.contains("One row per"));

    let listed = resources(&built, "admin").await;
    let albums = listed
        .iter()
        .find(|resource| resource["uri"] == "mokeql://model/Albums")
        .unwrap();
    assert_eq!(albums["description"], "Albums of every artist.");
    assert_eq!(albums["title"], "Albums model card");
}

#[tokio::test]
async fn the_template_names_the_model_card() {
    let built = build(&chinook(), &McpSettings::default());
    let reply = call(&built, "admin", "resources/templates/list", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let templates = reply.body["result"]["resourceTemplates"]
        .as_array()
        .unwrap();
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0]["uriTemplate"], "mokeql://model/{name}");
    assert_eq!(templates[0]["mimeType"], "text/markdown");
    assert_eq!(reply.body["result"]["cacheScope"], "private");
}

/// Chinook's `user_relationship` role may select tracks but not albums,
/// artists or genres: it lists and reads `Tracks` only, and the `Tracks` card
/// and the schema name no relationship to the others. An unknown URI, or a
/// role the metadata does not know, reads nothing.
#[tokio::test]
async fn a_role_cannot_list_or_read_a_model_or_relationship_it_cannot_see() {
    let built = build(&chinook(), &McpSettings::default());
    assert_eq!(
        uris(&resources(&built, "admin").await),
        [
            "mokeql://schema",
            "mokeql://model/Artist",
            "mokeql://model/Albums",
            "mokeql://model/Tracks",
            "mokeql://model/Genres",
        ]
    );
    let admin_tracks = read(&built, "admin", "mokeql://model/Tracks").await;
    for relationship in ["`Album`", "`Genre`", "`TrackAlbums`"] {
        assert!(admin_tracks.contains(relationship), "{admin_tracks}");
    }

    let role = "user_relationship";
    assert_eq!(
        uris(&resources(&built, role).await),
        ["mokeql://schema", "mokeql://model/Tracks"]
    );
    for hidden in ["Artist", "Albums", "Genres"] {
        assert_not_found(&built, role, &format!("mokeql://model/{hidden}")).await;
    }
    let tracks = read(&built, role, "mokeql://model/Tracks").await;
    let schema = read(&built, role, "mokeql://schema").await;
    for text in [&tracks, &schema] {
        assert!(!text.contains("## Relationships"), "{text}");
        for hidden in ["Album", "Genre", "Artist", "TrackAlbums"] {
            assert!(!text.contains(&format!("`{hidden}`")), "{hidden} in {text}");
        }
    }
    assert!(!schema.contains("## Albums"), "{schema}");

    for uri in [
        "mokeql://model/tracks",
        "mokeql://model/",
        "mokeql://glossary/Tracks",
        "mokeql://context/Tracks",
    ] {
        assert_not_found(&built, "admin", uri).await;
    }
    // A role the metadata does not know has no resources.
    assert_eq!(resources(&built, "stranger").await, Vec::<Value>::new());
    assert_not_found(&built, "stranger", "mokeql://schema").await;
}

/// With `Name` hidden from `user` on `Artist`, neither `user`'s `Artist` card
/// nor its schema names it; `admin`'s do.
#[tokio::test]
async fn a_role_cannot_list_or_read_a_field_it_cannot_see() {
    let mut metadata = chinook();
    let mut hidden = 0;
    for object in objects_mut(&mut metadata, "TypePermissions") {
        if object["definition"]["typeName"] == "Artist" {
            for permission in object["definition"]["permissions"].as_array_mut().unwrap() {
                if permission["role"] == "user" {
                    permission["output"]["allowedFields"] = json!(["ArtistId"]);
                    hidden += 1;
                }
            }
        }
    }
    assert!(hidden > 0, "the fixture has user's permissions on Artist");
    let built = build(&metadata, &McpSettings::default());

    let section = |schema: &str| -> String {
        let start = schema.find("\n## Artist\n").expect("an Artist section");
        let rest = &schema[start + 1..];
        let end = rest[1..].find("\n## ").map_or(rest.len(), |end| end + 1);
        rest[..end].to_owned()
    };
    let admin_card = read(&built, "admin", "mokeql://model/Artist").await;
    assert!(admin_card.contains("| `Name` |"), "{admin_card}");
    let admin_schema = read(&built, "admin", "mokeql://schema").await;
    assert!(section(&admin_schema).contains("`Name`"), "{admin_schema}");

    let card = read(&built, "user", "mokeql://model/Artist").await;
    assert!(card.contains("| `ArtistId` |"), "{card}");
    assert!(!card.contains("`Name`"), "{card}");
    let schema = read(&built, "user", "mokeql://schema").await;
    assert!(!section(&schema).contains("`Name`"), "{schema}");
}

/// Resources do not depend on the tool mode: a role in compact mode, which
/// lists no per-model tools, still lists and reads every card.
#[tokio::test]
async fn resources_are_the_same_in_every_tool_mode() {
    let per_model = build(&chinook(), &McpSettings::default());
    let compact = build(
        &chinook(),
        &McpSettings {
            tool_mode: ToolMode::Compact,
            ..McpSettings::default()
        },
    );
    for role in roles(&per_model) {
        let listed = resources(&per_model, &role).await;
        assert_eq!(listed, resources(&compact, &role).await, "{role}");
        for uri in uris(&listed) {
            assert_eq!(
                read(&per_model, &role, uri).await,
                read(&compact, &role, uri).await
            );
        }
    }
}

/// Descriptions in a card are cut to `max_description_chars` on a character
/// boundary, with a warning naming the resource; the row limits are the
/// settings'.
#[tokio::test]
async fn card_descriptions_are_cut_and_limits_come_from_the_settings() {
    let mut metadata = chinook();
    for model in objects_mut(&mut metadata, "Model") {
        if model["definition"]["name"] == "Albums" {
            model["definition"]["description"] = json!("Ålbüms of every ärtist");
        }
    }
    let built = build(
        &metadata,
        &McpSettings {
            max_description_chars: 4,
            default_limit: 7,
            max_limit: 70,
            ..McpSettings::default()
        },
    );
    assert!(
        built.warnings.contains(&Warning::ResourceDescriptionCut {
            resource: "mokeql://model/Albums".to_owned(),
            what: "description".to_owned(),
        }),
        "{:?}",
        built.warnings
    );
    let card = read(&built, "admin", "mokeql://model/Albums").await;
    assert!(card.contains("\nÅlbü\n"), "{card}");
    assert!(
        card.contains("- Rows per query: 7 unless `limit` says otherwise, at most 70."),
        "{card}"
    );
    let listed = resources(&built, "admin").await;
    let albums = listed
        .iter()
        .find(|resource| resource["uri"] == "mokeql://model/Albums")
        .unwrap();
    assert_eq!(albums["description"], "Ålbü");
}
