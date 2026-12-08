//! `tools/call` against real connectors (`docs/adr/0016-crates-mcp-shape.md`, "How each tool
//! maps to `QueryRequest`" and "Writing the result: one pass from `RowSet`"): rmcp's 2026-07-28
//! client (`ClientLifecycleMode::Discover`) calls `query_<model>` and `get_<model>_by_<key>`
//! through the route, and for each call the rows equal those of its hand-written GraphQL twin
//! on `/graphql`, sent with the same token: same role, same rows, same order. A role whose
//! model permission filters rows sees the same filtered rows on both routes.
//!
//! Needs the Docker services (`NEEDS_SERVICES` in `xtask/src/main.rs`): ndc-postgres NDC v0.1
//! at `localhost:8080` (the chinook workload's metadata) and the custom connector at
//! `localhost:8102` (the `country` model of the engine's nested-relationship permission test).

use std::net::SocketAddr;
use std::path::Path;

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

const JWT_KEY: &str = "mcp-tools-call-test-secret";

/// The engine's routes with `/mcp` merged as `main.rs` merges it, under JWT auth, on the
/// subgraphs of `files` (relative to the repository root), composed in order.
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
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        resolved_metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        30 * 1024 * 1024,
    )
    .expect("build the engine state");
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

/// One role on one engine: rmcp's client on `/mcp` and a GraphQL client on `/graphql`, with
/// the same token.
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

    /// The root field `field` of a GraphQL query's `data`.
    async fn graphql(&self, query: &str, field: &str) -> Value {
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
        body["data"][field].clone()
    }

    /// `query_<model>`'s rows, which must equal the GraphQL twin's.
    async fn rows(
        &self,
        tool: &'static str,
        arguments: Value,
        query: &str,
        field: &str,
    ) -> Vec<Value> {
        let mcp = self.call(tool, arguments).await;
        let graphql = self.graphql(query, field).await;
        assert_eq!(
            mcp,
            json!({ "rows": graphql }),
            "{tool} and its twin {query}"
        );
        graphql.as_array().expect("rows").clone()
    }

    /// `get_<model>_by_<key>`'s row (or null), which must equal the GraphQL twin's.
    async fn row(&self, tool: &'static str, arguments: Value, query: &str, field: &str) -> Value {
        let mcp = self.call(tool, arguments).await;
        let graphql = self.graphql(query, field).await;
        assert_eq!(
            mcp,
            json!({ "row": graphql }),
            "{tool} and its twin {query}"
        );
        graphql
    }

    async fn close(self) {
        self.mcp.cancel().await.expect("close the client");
    }
}

/// ndc-postgres on the Chinook data, the chinook workload's metadata. `user_relationship` may
/// select only the tracks of the album "Restless and Wild" (a filter through a relationship).
#[tokio::test(flavor = "multi_thread")]
async fn rows_equal_graphql_on_ndc_postgres() {
    let address = start_engine(&[
        "crates/engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json",
        "crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json",
    ])
    .await;

    let admin = Twins::connect(address, "admin").await;
    let all = admin
        .rows(
            "query_tracks",
            json!({
                "fields": ["TrackId_opendd", "Name", "AlbumId"],
                "order_by": [{ "field": "TrackId_opendd", "direction": "asc" }],
                "limit": 20,
                "include": { "Album": { "fields": ["Title"] } },
            }),
            "query { Track(order_by: [{ TrackId_opendd: Asc }], limit: 20) \
             { TrackId_opendd Name AlbumId Album { Title } } }",
            "Track",
        )
        .await;
    assert_eq!(all.len(), 20, "{all:?}");
    let track = admin
        .row(
            "get_tracks_by_track_id_opendd",
            json!({ "track_id_opendd": 1, "fields": ["TrackId_opendd", "Name"] }),
            "query { TrackByID(TrackId_opendd: 1) { TrackId_opendd Name } }",
            "TrackByID",
        )
        .await;
    assert_eq!(track["TrackId_opendd"], 1, "{track}");
    // The default output: every visible field.
    admin
        .row(
            "get_tracks_by_track_id_opendd",
            json!({ "track_id_opendd": 2 }),
            "query { TrackByID(TrackId_opendd: 2) { TrackId_opendd Name AlbumId GenreId } }",
            "TrackByID",
        )
        .await;
    admin.close().await;

    let filtered = Twins::connect(address, "user_relationship").await;
    let some = filtered
        .rows(
            "query_tracks",
            json!({
                "fields": ["TrackId_opendd", "Name", "AlbumId"],
                "order_by": [{ "field": "TrackId_opendd", "direction": "asc" }],
                "limit": 20,
            }),
            "query { Track(order_by: [{ TrackId_opendd: Asc }], limit: 20) \
             { TrackId_opendd Name AlbumId } }",
            "Track",
        )
        .await;
    assert!(
        !some.is_empty() && some.len() < all.len(),
        "the permission filter should keep some tracks, not all: {some:?}"
    );
    let album = &some[0]["AlbumId"];
    assert!(
        some.iter().all(|track| &track["AlbumId"] == album),
        "{some:?}"
    );
    // A track the filter hides is no row on either route.
    let hidden = filtered
        .row(
            "get_tracks_by_track_id_opendd",
            json!({ "track_id_opendd": 1 }),
            "query { TrackByID(TrackId_opendd: 1) { TrackId_opendd Name AlbumId GenreId } }",
            "TrackByID",
        )
        .await;
    assert_eq!(hidden, Value::Null);
    let visible = some[0]["TrackId_opendd"].clone();
    filtered
        .row(
            "get_tracks_by_track_id_opendd",
            json!({ "track_id_opendd": visible }),
            &format!(
                "query {{ TrackByID(TrackId_opendd: {visible}) \
                 {{ TrackId_opendd Name AlbumId GenreId }} }}"
            ),
            "TrackByID",
        )
        .await;
    filtered.close().await;
}

/// The custom connector's `country` collection. `user` may select only `country_id` 2.
#[tokio::test(flavor = "multi_thread")]
async fn rows_equal_graphql_on_the_custom_connector() {
    let address = start_engine(&[
        "crates/engine/tests/execute/models/select_many/permission_filter/nested_relationships/metadata.json",
        "crates/engine/tests/execute/common_metadata/custom_connector_v02_schema.json",
    ])
    .await;
    let arguments = json!({ "fields": ["country_id", "name", "area_km2"], "limit": 50 });
    let query = "query { Country(limit: 50) { country_id name area_km2 } }";

    let admin = Twins::connect(address, "admin").await;
    let all = admin
        .rows("query_country", arguments.clone(), query, "Country")
        .await;
    assert!(all.len() > 1, "{all:?}");
    let country = admin
        .row(
            "get_country_by_country_id",
            json!({ "country_id": 1, "fields": ["country_id", "name"] }),
            "query { CountryById(country_id: 1) { country_id name } }",
            "CountryById",
        )
        .await;
    assert_eq!(country["country_id"], 1, "{country}");
    admin.close().await;

    let user = Twins::connect(address, "user").await;
    let some = user
        .rows("query_country", arguments, query, "Country")
        .await;
    assert_eq!(some.len(), 1, "{some:?}");
    assert_eq!(some[0]["country_id"], 2, "{some:?}");
    let hidden = user
        .row(
            "get_country_by_country_id",
            json!({ "country_id": 1, "fields": ["country_id", "name"] }),
            "query { CountryById(country_id: 1) { country_id name } }",
            "CountryById",
        )
        .await;
    assert_eq!(hidden, Value::Null);
    user.row(
        "get_country_by_country_id",
        json!({ "country_id": 2, "fields": ["country_id", "name"] }),
        "query { CountryById(country_id: 2) { country_id name } }",
        "CountryById",
    )
    .await;
    user.close().await;
}
