//! The `/mcp` route as the `mokeql` binary serves it (`docs/adr/0016-crates-mcp-shape.md`,
//! "The interface with the engine" and steps 1 to 3 of "The request path, in order"):
//! `405` for GET and DELETE, the route's own body limit, the `Origin` check before
//! authentication, rmcp's 2026-07-28 client (`ClientLifecycleMode::Discover`)
//! connecting, listing, and reading the context resources through the real route,
//! and, on the dual-era route (#106), rmcp's `ClientLifecycleMode::Auto` and a
//! 2025-11-25 client (`ClientLifecycleMode::Initialize`). The status and error
//! rules after authentication are `crates/mcp/tests/request_path.rs`'s.
//!
//! Offline: discover, the lists and a refused call call no connector. The metadata
//! is the JSON:API golden tests' (`crates/jsonapi/tests/static`), whose roles are
//! `admin`, `user_1` and `user_2`, except for rmcp's tests, which list the chinook
//! workload's tools
//! (`crates/latency-harness/workloads/chinook.json`).

use std::net::SocketAddr;
use std::path::Path;

use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::StatusCode;
use rmcp::{
    ClientLifecycleMode, ClientServiceExt,
    model::{
        CacheScope, CallToolRequestParams, ClientConfig, ProtocolVersion,
        ReadResourceRequestParams, ResourceContents,
    },
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

const VERSION: &str = "2026-07-28";
const JWT_KEY: &str = "mcp-route-test-secret";

/// The engine's routes with `/mcp` merged as `main.rs` merges it, on the JSON:API
/// golden tests' metadata.
async fn start_engine(
    auth_config: &str,
    cors_allow_origin: &[String],
    request_body_limit: usize,
) -> SocketAddr {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../jsonapi/tests/static/metadata.json");
    let metadata = std::fs::read_to_string(path).expect("read the metadata");
    start_engine_on(
        &metadata,
        auth_config,
        cors_allow_origin,
        request_body_limit,
    )
    .await
}

/// The chinook workload's metadata, its files' subgraphs composed in order as the
/// latency harness composes them.
fn chinook_metadata() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &Path| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("read a file"))
            .expect("a JSON file")
    };
    let workload = read(&root.join("crates/latency-harness/workloads/chinook.json"));
    let mut version = Value::Null;
    let mut subgraphs = Vec::new();
    for file in workload["stack"]["engine"]["metadata"]
        .as_array()
        .expect("the workload's metadata files")
    {
        let document = read(&root.join(file.as_str().expect("a path")));
        version = document["version"].clone();
        subgraphs.extend(document["subgraphs"].as_array().expect("subgraphs").clone());
    }
    json!({ "version": version, "subgraphs": subgraphs }).to_string()
}

async fn start_engine_on(
    metadata: &str,
    auth_config: &str,
    cors_allow_origin: &[String],
    request_body_limit: usize,
) -> SocketAddr {
    let (resolved_metadata, auth_config) = engine::resolve_metadata(
        &metadata,
        auth_config,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("resolve the metadata");
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Censor,
        auth_config,
        resolved_metadata,
        "x-mokeql-auth-mode".to_owned(),
        30 * 1024 * 1024,
    )
    .expect("build the engine state");
    let app = engine::get_base_routes(state.clone(), request_body_limit)
        .merge(engine::get_jsonapi_route(state.clone()))
        .merge(engine::get_mcp_route(
            state,
            cors_allow_origin,
            request_body_limit,
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the engine");
    let address = listener.local_addr().expect("engine address");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    address
}

fn noauth_config() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/auth/noauth_config_v3.json"),
    )
    .expect("read the auth config")
}

fn jwt_config() -> String {
    json!({
        "version": "v4",
        "definition": {
            "mode": {
                "jwt": {
                    "claimsConfig": {
                        "namespace": { "claimsFormat": "Json", "location": "/claims" }
                    },
                    "tokenLocation": { "type": "BearerAuthorization" },
                    "key": {
                        "fixed": { "algorithm": "HS256", "key": { "value": JWT_KEY } }
                    }
                }
            }
        }
    })
    .to_string()
}

/// A JWT for the role `user_1`.
fn token() -> String {
    let claims = json!({
        "sub": "1",
        "iat": 1_700_000_000_u64,
        "exp": 4_102_444_800_u64,
        "claims": {
            (mokeql_brand::JWT_DEFAULT_ROLE_CLAIM): "user_1",
            (mokeql_brand::JWT_ALLOWED_ROLES_CLAIM): ["user_1"],
        },
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_KEY.as_bytes()),
    )
    .expect("the test JWT encodes")
}

/// A well-formed 2026-07-28 `tools/list` request.
fn tools_list(client: &reqwest::Client, address: SocketAddr) -> reqwest::RequestBuilder {
    client
        .post(format!("http://{address}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", VERSION)
        .header("mcp-method", "tools/list")
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
                "params": { "_meta": {
                    "io.modelcontextprotocol/protocolVersion": VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {},
                } },
            })
            .to_string(),
        )
}

#[tokio::test]
async fn get_and_delete_are_method_not_allowed() {
    let address = start_engine(&noauth_config(), &[], 10 * 1024 * 1024).await;
    let client = reqwest::Client::new();
    let url = format!("http://{address}/mcp");
    for response in [
        client.get(&url).send().await.expect("GET /mcp"),
        client.delete(&url).send().await.expect("DELETE /mcp"),
    ] {
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert!(!response.headers().contains_key("mcp-session-id"));
    }
    // Before Origin and authentication: a GET from a refused origin is still 405.
    let response = client
        .get(&url)
        .header("origin", "https://example.com")
        .send()
        .await
        .expect("GET /mcp");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn the_route_sets_its_own_body_limit() {
    // Below axum's 2 MB default, so only the route's own limit can refuse it.
    let limit = 4 * 1024;
    let address = start_engine(&noauth_config(), &[], limit).await;
    let client = reqwest::Client::new();

    let response = tools_list(&client, address)
        .send()
        .await
        .expect("POST /mcp");
    assert_eq!(response.status(), StatusCode::OK);
    let timing = response
        .headers()
        .get("server-timing")
        .expect("Server-Timing on /mcp")
        .to_str()
        .expect("an ASCII header")
        .to_owned();
    assert!(timing.contains("authentication_middleware"), "{timing}");
    assert!(timing.contains("total"), "{timing}");
    let body: Value = response.json().await.expect("a JSON body");
    assert!(body["result"]["tools"].is_array(), "{body}");

    let oversized = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
            },
            "padding": "x".repeat(limit),
        },
    });
    let response = tools_list(&client, address)
        .body(oversized.to_string())
        .send()
        .await
        .expect("POST /mcp");
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn origin_is_checked_before_authentication() {
    let address = start_engine(&jwt_config(), &[], 10 * 1024 * 1024).await;
    let client = reqwest::Client::new();

    // A refused origin with no credentials: 403, not the auth error.
    let response = tools_list(&client, address)
        .header("origin", "https://example.com")
        .send()
        .await
        .expect("POST /mcp");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(body["error"]["code"], -32600, "{body}");

    // A loopback origin with no credentials reaches authentication, whose error is
    // a JSON-RPC error with no id.
    let response = tools_list(&client, address)
        .header("origin", "http://localhost:6274")
        .send()
        .await
        .expect("POST /mcp");
    assert!(response.status().is_client_error(), "{}", response.status());
    assert_ne!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(body["jsonrpc"], "2.0", "{body}");
    assert_eq!(body["id"], Value::Null, "{body}");
    assert_eq!(body["error"]["code"], -32600, "{body}");

    // With a token, and with no Origin at all (a non-browser agent): answered.
    let response = tools_list(&client, address)
        .bearer_auth(token())
        .send()
        .await
        .expect("POST /mcp");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_listed_origin_replaces_loopback() {
    let address = start_engine(
        &noauth_config(),
        &["https://ide.example.com".to_owned()],
        10 * 1024 * 1024,
    )
    .await;
    let client = reqwest::Client::new();
    for (origin, status) in [
        ("https://ide.example.com", StatusCode::OK),
        ("http://localhost:3000", StatusCode::FORBIDDEN),
    ] {
        let response = tools_list(&client, address)
            .header("origin", origin)
            .send()
            .await
            .expect("POST /mcp");
        assert_eq!(response.status(), status, "{origin}");
    }
}

#[tokio::test]
async fn rmcp_discovers_lists_and_reads_through_the_route() {
    let address =
        start_engine_on(&chinook_metadata(), &noauth_config(), &[], 10 * 1024 * 1024).await;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{address}/mcp")),
    );
    let client = ClientConfig::default()
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("rmcp's 2026-07-28 client connects with server/discover");

    let info = client.peer_info().expect("the discover result");
    assert_eq!(info.protocol_version, ProtocolVersion::V_2026_07_28);
    assert!(info.capabilities.tools.is_some(), "{info:?}");
    assert!(info.capabilities.resources.is_some(), "{info:?}");
    assert!(info.capabilities.prompts.is_none(), "{info:?}");
    let server = info.server_info.as_ref().expect("serverInfo in _meta");
    assert_eq!(server.name, "MokeQL");

    let tools = client.list_tools(None).await.expect("tools/list");
    // The chinook workload's tools for `admin`, which rmcp parses.
    let names: Vec<&str> = tools.tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names, CHINOOK_ADMIN_TOOLS, "{tools:?}");
    for tool in &tools.tools {
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(true), "{}", tool.name);
        assert_eq!(annotations.open_world_hint, Some(false), "{}", tool.name);
        assert_eq!(tool.input_schema.get("type"), Some(&json!("object")));
    }
    assert_eq!(tools.ttl_ms, Some(60_000), "{tools:?}");
    assert_eq!(tools.cache_scope, Some(CacheScope::Private), "{tools:?}");
    assert!(tools.next_cursor.is_none());

    // The context resources of `admin`: the schema and a card per model (#101).
    let resources = client.list_resources(None).await.expect("resources/list");
    let uris: Vec<&str> = resources
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(
        uris,
        [
            "mokeql://schema",
            "mokeql://model/Artist",
            "mokeql://model/Albums",
            "mokeql://model/Tracks",
            "mokeql://model/Genres",
        ],
        "{resources:?}"
    );
    assert_eq!(resources.cache_scope, Some(CacheScope::Private));
    assert_eq!(resources.ttl_ms, Some(60_000));

    let templates = client
        .list_resource_templates(None)
        .await
        .expect("resources/templates/list");
    let template_uris: Vec<&str> = templates
        .resource_templates
        .iter()
        .map(|template| template.uri_template.as_str())
        .collect();
    assert_eq!(template_uris, ["mokeql://model/{name}"], "{templates:?}");

    // rmcp reads each listed resource, with the size the list gave.
    for resource in &resources.resources {
        let read = client
            .read_resource(ReadResourceRequestParams::new(resource.uri.clone()))
            .await
            .unwrap_or_else(|error| panic!("resources/read {}: {error}", resource.uri));
        assert_eq!(read.cache_scope, Some(CacheScope::Private));
        let [
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            },
        ] = read.contents.as_slice()
        else {
            panic!("one text content: {read:?}");
        };
        assert_eq!(uri, &resource.uri);
        assert_eq!(mime_type.as_deref(), Some("text/markdown"));
        assert_eq!(
            resource.size,
            Some(u64::try_from(text.len()).unwrap()),
            "{}",
            resource.uri
        );
    }
    let albums = client
        .read_resource(ReadResourceRequestParams::new("mokeql://model/Albums"))
        .await
        .expect("the Albums card");
    let ResourceContents::TextResourceContents { text, .. } = &albums.contents[0] else {
        panic!("a text card");
    };
    assert!(text.starts_with("# Albums\n"), "{text}");
    assert!(text.contains("| `Title` | `String` |"), "{text}");
    // A model it cannot see, or a URI with no resource, is an error.
    client
        .read_resource(ReadResourceRequestParams::new("mokeql://model/Nope"))
        .await
        .expect_err("no such card");

    client.cancel().await.expect("close the client");
}

/// The chinook workload's tools for `admin`, in listing order.
const CHINOOK_ADMIN_TOOLS: [&str; 8] = [
    "query_artist",
    "get_artist_by_artist_id",
    "query_albums",
    "get_albums_by_album_id",
    "query_tracks",
    "get_tracks_by_track_id_opendd",
    "query_genres",
    "get_genres_by_genre_id",
];

/// rmcp's `ClientLifecycleMode::Auto` (#106): it probes with `server/discover`,
/// which the dual-era route answers, so it stays on 2026-07-28.
#[tokio::test]
async fn rmcp_auto_stays_on_2026_07_28() {
    let address =
        start_engine_on(&chinook_metadata(), &noauth_config(), &[], 10 * 1024 * 1024).await;
    let client = ClientConfig::default()
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(
                StreamableHttpClientTransportConfig::with_uri(format!("http://{address}/mcp")),
            ),
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                legacy_version: Some(ProtocolVersion::V_2025_11_25),
            },
        )
        .await
        .expect("rmcp's Auto client connects");
    let info = client.peer_info().expect("the discover result");
    assert_eq!(info.protocol_version, ProtocolVersion::V_2026_07_28);

    let tools = client.list_tools(None).await.expect("tools/list");
    let names: Vec<&str> = tools.tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names, CHINOOK_ADMIN_TOOLS, "{tools:?}");
    assert_eq!(tools.cache_scope, Some(CacheScope::Private), "{tools:?}");

    client.cancel().await.expect("close the client");
}

/// rmcp on 2025-11-25 (`ClientLifecycleMode::Initialize`, as mcpfs and other
/// legacy clients connect): `initialize`, `notifications/initialized`, then the
/// lists, a resource and a tool call, with no session id (#106).
#[tokio::test]
async fn rmcp_on_2025_11_25_initializes_and_works_statelessly() {
    let address =
        start_engine_on(&chinook_metadata(), &noauth_config(), &[], 10 * 1024 * 1024).await;
    let mut config = ClientConfig::default();
    config.protocol_version = ProtocolVersion::V_2025_11_25;
    let client = config
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(
                StreamableHttpClientTransportConfig::with_uri(format!("http://{address}/mcp")),
            ),
            ClientLifecycleMode::Initialize,
        )
        .await
        .expect("rmcp's 2025-11-25 client initializes");
    let info = client.peer_info().expect("the initialize result");
    assert_eq!(info.protocol_version, ProtocolVersion::V_2025_11_25);
    assert!(info.capabilities.tools.is_some(), "{info:?}");
    assert!(info.capabilities.resources.is_some(), "{info:?}");
    assert!(info.capabilities.prompts.is_none(), "{info:?}");
    let server = info.server_info.as_ref().expect("serverInfo");
    assert_eq!(server.name, "MokeQL");

    // The lists, without 2026-07-28's `ttlMs` and `cacheScope`.
    let tools = client.list_tools(None).await.expect("tools/list");
    let names: Vec<&str> = tools.tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names, CHINOOK_ADMIN_TOOLS, "{tools:?}");
    assert_eq!(tools.ttl_ms, None, "{tools:?}");
    assert_eq!(tools.cache_scope, None, "{tools:?}");
    let resources = client.list_resources(None).await.expect("resources/list");
    assert_eq!(resources.resources.len(), 5, "{resources:?}");
    assert_eq!(resources.cache_scope, None);
    let albums = client
        .read_resource(ReadResourceRequestParams::new("mokeql://model/Albums"))
        .await
        .expect("the Albums card");
    assert_eq!(albums.cache_scope, None);
    let ResourceContents::TextResourceContents { text, .. } = &albums.contents[0] else {
        panic!("a text card");
    };
    assert!(text.starts_with("# Albums\n"), "{text}");

    // A call the decode refuses: an error result with one text block, which
    // needs no connector.
    let mut arguments = serde_json::Map::new();
    arguments.insert("bogus".to_owned(), json!(1));
    let result = client
        .call_tool(CallToolRequestParams::new("query_albums").with_arguments(arguments))
        .await
        .expect("tools/call");
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let text = &result.content[0].as_text().expect("a text block").text;
    assert!(text.contains("unknown argument `bogus`"), "{text}");

    client.cancel().await.expect("close the client");
}
