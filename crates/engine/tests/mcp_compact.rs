//! Compact mode's `query` and `call_command` against real connectors (#102,
//! `docs/adr/0016-crates-mcp-shape.md`, "Tool modes"): rmcp's 2026-07-28 client
//! calls them through the route on an engine whose MCP catalog is built in
//! compact mode, and each result equals its hand-written GraphQL twin on
//! `/graphql`, sent with the same token.
//!
//! - `query` with the MCP twin of the latency harness's `artists_albums_tracks`
//!   (two levels of array relationships, which per-model tools cannot
//!   express), beside a second query in the same request.
//! - `call_command` of a function of the custom connector.
//!
//! Needs the Docker services (`NEEDS_SERVICES` in `xtask/src/main.rs`):
//! ndc-postgres NDC v0.1 at `localhost:8080` (the chinook workload's metadata)
//! and the custom connector at `localhost:8102`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use jsonwebtoken::{EncodingKey, Header, encode};
use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient,
    model::{CallToolRequestParams, ClientConfig, ProtocolVersion},
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

const JWT_KEY: &str = "mcp-compact-test-secret";

const CHINOOK: &[&str] = &[
    "crates/engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json",
    "crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json",
];

const FUNCTIONS: &[&str] = &[
    "crates/engine/tests/execute/common_metadata/custom_connector_v02_schema.json",
    "crates/engine/tests/execute/common_metadata/command_metadata.json",
    "crates/engine/tests/execute/commands/functions/metadata.json",
];

/// The engine's routes with `/mcp` merged as `main.rs` merges it, under JWT
/// auth, on the subgraphs of `files`, with its MCP catalog in compact mode.
async fn start_engine(files: &[&str]) -> SocketAddr {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut version = Value::Null;
    let mut subgraphs = Vec::new();
    for file in files {
        let document: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(file)).expect("read a metadata file"),
        )
        .expect("metadata is JSON");
        version = document["version"].clone();
        subgraphs.extend(document["subgraphs"].as_array().expect("subgraphs").clone());
    }
    let metadata = json!({ "version": version, "subgraphs": subgraphs }).to_string();
    let (resolved_metadata, auth_config) = engine::resolve_metadata(
        &metadata,
        &jwt_config(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("resolve the metadata");
    let mut state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        resolved_metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        30 * 1024 * 1024,
    )
    .expect("build the engine state");
    // Compact mode is an in-process setting until the MCP settings are read
    // from metadata.
    let settings = mcp::McpSettings {
        tool_mode: mcp::ToolMode::Compact,
        ..mcp::McpSettings::default()
    };
    state.mcp_catalog = Arc::new(mcp::Catalog::new(&state.resolved_metadata, &settings).0);
    let app = engine::get_base_routes(state.clone(), 10 * 1024 * 1024)
        .merge(engine::get_mcp_route(state, &[], 10 * 1024 * 1024));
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

/// A JWT whose only role is `role`.
fn token(role: &str) -> String {
    let claims = json!({
        "sub": "1",
        "iat": 1_700_000_000_u64,
        "exp": 4_102_444_800_u64,
        "claims": {
            (mokeql_brand::JWT_DEFAULT_ROLE_CLAIM): role,
            (mokeql_brand::JWT_ALLOWED_ROLES_CLAIM): [role],
        },
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_KEY.as_bytes()),
    )
    .expect("the test JWT encodes")
}

/// One role on one engine: rmcp's client on `/mcp` and a GraphQL client on
/// `/graphql`, with the same token.
struct Twins {
    address: SocketAddr,
    token: String,
    mcp: RunningService<RoleClient, ClientConfig>,
}

impl Twins {
    async fn connect(address: SocketAddr, role: &str) -> Self {
        let token = token(role);
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("http://{address}/mcp"))
                .auth_header(token.clone()),
        );
        let mcp = ClientConfig::default()
            .serve_with_lifecycle(
                transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .expect("rmcp's 2026-07-28 client connects with server/discover");
        Self {
            address,
            token,
            mcp,
        }
    }

    async fn tools(&self) -> Vec<String> {
        let tools = self.mcp.list_tools(None).await.expect("tools/list");
        tools
            .tools
            .iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    /// `structuredContent` of a successful call of `tool`.
    async fn call(&self, tool: &'static str, arguments: Value) -> Value {
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        let result = self
            .mcp
            .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
            .await
            .unwrap_or_else(|error| panic!("tools/call {tool}: {error}"));
        assert_ne!(result.is_error, Some(true), "{tool}: {result:?}");
        assert!(result.content.is_empty(), "{tool}: {result:?}");
        result
            .structured_content
            .unwrap_or_else(|| panic!("{tool}: no structuredContent"))
    }

    /// A GraphQL query's `data`.
    async fn graphql(&self, query: &str) -> Value {
        let response = reqwest::Client::new()
            .post(format!("http://{}/graphql", self.address))
            .bearer_auth(&self.token)
            .json(&json!({ "query": query }))
            .send()
            .await
            .expect("POST /graphql");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body: Value = response.json().await.expect("a JSON body");
        assert!(body.get("errors").is_none(), "{query}: {body}");
        body["data"].clone()
    }

    async fn close(self) {
        self.mcp.cancel().await.expect("close the client");
    }
}

fn field(name: &str) -> Value {
    json!({ "field": { "fieldName": name } })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_compact_query_two_levels_deep_equals_its_graphql_twin() {
    let address = start_engine(CHINOOK).await;
    let admin = Twins::connect(address, "admin").await;
    assert_eq!(
        admin.tools().await,
        ["list_models", "describe_model", "query"]
    );

    let request = json!({ "version": "v1", "queries": {
        "artists": { "model": {
            "subgraph": "default", "modelName": "Artist",
            "orderBy": [{ "operand": field("ArtistId"), "direction": "Asc" }],
            "limit": 10,
            "selection": {
                "ArtistId": field("ArtistId"),
                "Name": field("Name"),
                "Albums": { "relationship": {
                    "relationshipName": "Albums",
                    "selection": {
                        "AlbumId": field("AlbumId"),
                        "Title": field("Title"),
                        "Tracks": { "relationship": {
                            "relationshipName": "Tracks",
                            "selection": {
                                "TrackId_opendd": field("TrackId_opendd"),
                                "Name": field("Name"),
                            },
                        } },
                    },
                } },
            },
        } },
        "albums": { "model": {
            "subgraph": "default", "modelName": "Albums",
            "orderBy": [{ "operand": field("AlbumId"), "direction": "Desc" }],
            "limit": 5,
            "selection": {
                "AlbumId": field("AlbumId"),
                "Artist": { "relationship": {
                    "relationshipName": "Artist",
                    "selection": { "Name": field("Name") },
                } },
            },
        } },
    } });
    let mcp = admin.call("query", json!({ "request": request })).await;

    let graphql = admin
        .graphql(
            "query ArtistsAlbumsTracks { \
             Artist(limit: 10, order_by: {ArtistId: Asc}) { \
               ArtistId Name Albums { AlbumId Title Tracks { TrackId_opendd Name } } } \
             Album(limit: 5, order_by: {AlbumId: Desc}) { AlbumId Artist { Name } } }",
        )
        .await;
    let artists = graphql["Artist"].as_array().expect("artists");
    assert_eq!(artists.len(), 10);
    // Every artist and album of the twin is within the default nested limit
    // of 50, so the two must be equal.
    for artist in artists {
        let albums = artist["Albums"].as_array().expect("albums");
        assert!(albums.len() <= 50, "{artist}");
        for album in albums {
            assert!(album["Tracks"].as_array().expect("tracks").len() <= 50);
        }
    }
    assert!(
        artists
            .iter()
            .any(|artist| artist["Albums"].as_array().is_some_and(|a| !a.is_empty())),
        "some artist has albums"
    );
    assert_eq!(
        mcp,
        json!({
            "artists": { "rows": graphql["Artist"] },
            "albums": { "rows": graphql["Album"] },
        })
    );
    admin.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn call_command_equals_its_graphql_twin() {
    let address = start_engine(FUNCTIONS).await;
    let admin = Twins::connect(address, "admin").await;
    let tools = admin.tools().await;
    assert_eq!(
        tools,
        ["list_models", "describe_model", "query", "call_command"]
    );

    // `command` after the other members: read once the command is known.
    let mcp = admin
        .call(
            "call_command",
            json!({
                "arguments": { "actor_id": 1 },
                "fields": ["movie_id", "name"],
                "command": "get_actor_by_id",
            }),
        )
        .await;
    let graphql = admin
        .graphql("query { getActorById(actor_id: 1) { movie_id name } }")
        .await;
    assert_eq!(mcp, json!({ "result": graphql["getActorById"] }));
    assert!(graphql["getActorById"]["name"].is_string(), "{graphql}");

    let mcp = admin
        .call("call_command", json!({ "command": "get_latest_actor_id" }))
        .await;
    let graphql = admin.graphql("query { getLatestActorId }").await;
    assert_eq!(mcp, json!({ "result": graphql["getLatestActorId"] }));
    admin.close().await;
}
