//! Function tools against the custom connector (`docs/adr/0016-crates-mcp-shape.md`, the
//! `<command>` row of "How each tool maps to `QueryRequest`"): rmcp's 2026-07-28 client
//! (`ClientLifecycleMode::Discover`) calls each function through the route, and its
//! `structuredContent` equals `{"result": …}` of the GraphQL twin's root field, sent on
//! `/graphql` with the same token. A role without `allowExecution` on a function neither lists
//! nor can call it, and the procedure of the fixture is in no role's list.
//!
//! Needs the Docker services (`NEEDS_SERVICES` in `xtask/src/main.rs`): the custom connector at
//! `localhost:8102`, with the engine's command tests' metadata.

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

const JWT_KEY: &str = "mcp-command-tools-test-secret";

/// The engine's command tests: functions returning a scalar, a custom scalar, an object, a list
/// of scalars and an object behind the link's `responseHeaders`, and a procedure. Roles `admin`,
/// `user`, `user_1` and `user_2`.
const METADATA: &[&str] = &[
    "crates/engine/tests/execute/common_metadata/custom_connector_v02_schema.json",
    "crates/engine/tests/execute/common_metadata/command_metadata.json",
    "crates/engine/tests/execute/commands/functions/metadata.json",
    "crates/engine/tests/execute/commands/functions/scalar_array_output_type/metadata.json",
    "crates/engine/tests/execute/commands/functions/forward_headers/metadata.json",
    "crates/engine/tests/execute/commands/procedures/scalar_output_type/metadata.json",
];

/// The engine's routes with `/mcp` merged as `main.rs` merges it, under JWT auth.
async fn start_engine() -> SocketAddr {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut version = Value::Null;
    let mut subgraphs = Vec::new();
    for file in METADATA {
        let document: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(file)).expect("read a metadata file"),
        )
        .expect("metadata is JSON");
        version = document["version"].clone();
        subgraphs.extend(document["subgraphs"].as_array().expect("subgraphs").clone());
    }
    let metadata = json!({ "version": version, "subgraphs": subgraphs }).to_string();
    let jwt_config = json!({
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
    .to_string();
    let (resolved_metadata, auth_config) = engine::resolve_metadata(
        &metadata,
        &jwt_config,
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

    /// The names of the tools the role lists.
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

    /// A call of a tool the role does not list: refused as an unknown tool.
    async fn refused(&self, tool: &'static str) {
        let result = self.mcp.call_tool(CallToolRequestParams::new(tool)).await;
        assert!(result.is_err(), "{tool} is callable: {result:?}");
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

    /// The function's result, which must equal its GraphQL twin's.
    async fn result(
        &self,
        tool: &'static str,
        arguments: Value,
        query: &str,
        field: &str,
    ) -> Value {
        let mcp = self.call(tool, arguments).await;
        let graphql = self.graphql(query, field).await;
        assert_eq!(
            mcp,
            json!({ "result": graphql }),
            "{tool} and its twin {query}"
        );
        graphql
    }

    async fn close(self) {
        self.mcp.cancel().await.expect("close the client");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn function_results_equal_graphql_on_the_custom_connector() {
    let address = start_engine().await;

    let admin = Twins::connect(address, "admin").await;
    let id = admin
        .result(
            "get_latest_actor_id",
            json!({}),
            "query { getLatestActorId }",
            "getLatestActorId",
        )
        .await;
    assert!(id.is_number(), "{id}");
    admin
        .result(
            "get_latest_actor_name",
            json!({}),
            "query { getLatestActorName }",
            "getLatestActorName",
        )
        .await;
    let actor = admin
        .result(
            "get_actor_by_id",
            json!({ "actor_id": 1 }),
            "query { getActorById(actor_id: 1) { actor_id name movie_id } }",
            "getActorById",
        )
        .await;
    assert_eq!(actor["actor_id"], 1, "{actor}");
    admin
        .result(
            "get_actor_by_id",
            json!({ "actor_id": 1, "fields": ["movie_id", "name"] }),
            "query { getActorById(actor_id: 1) { movie_id name } }",
            "getActorById",
        )
        .await;
    let names = admin
        .result(
            "get_actor_names_by_movie_id",
            json!({ "movie_id": 1 }),
            "query { getActorNamesByMovieId(movie_id: 1) }",
            "getActorNamesByMovieId",
        )
        .await;
    assert!(
        names.as_array().is_some_and(|names| names.len() > 1),
        "{names}"
    );
    // The connector answers `{"headers", "response"}`: the value is read from `response`.
    let session = admin
        .result(
            "get_session_info",
            json!({ "userId": 123, "fields": ["token", "expiry"] }),
            "query { getSessionInfo(userId: 123) { token expiry } }",
            "getSessionInfo",
        )
        .await;
    assert!(session["token"].is_string(), "{session}");
    admin.close().await;

    // `user` may execute `get_actor_by_id` and `get_session_info` only.
    let user = Twins::connect(address, "user").await;
    let tools = user.tools().await;
    for function in ["get_actor_by_id", "get_session_info"] {
        assert!(tools.iter().any(|tool| tool == function), "{tools:?}");
    }
    for function in [
        "get_latest_actor_id",
        "get_latest_actor_name",
        "get_actor_names_by_movie_id",
    ] {
        assert!(!tools.iter().any(|tool| tool == function), "{tools:?}");
        user.refused(function).await;
    }
    user.result(
        "get_actor_by_id",
        json!({ "actor_id": 2, "fields": ["name"] }),
        "query { getActorById(actor_id: 2) { name } }",
        "getActorById",
    )
    .await;
    user.close().await;

    // `user_2` may not execute `get_actor_names_by_movie_id` (nor the procedure).
    let user_2 = Twins::connect(address, "user_2").await;
    assert!(
        !user_2
            .tools()
            .await
            .iter()
            .any(|tool| tool == "get_actor_names_by_movie_id")
    );
    user_2.refused("get_actor_names_by_movie_id").await;
    user_2.close().await;
}

/// `noop_procedure` is executable by `admin` and `user_1`, and listed for no role.
#[tokio::test(flavor = "multi_thread")]
async fn the_procedure_is_in_no_roles_list() {
    let address = start_engine().await;
    for role in ["admin", "user", "user_1", "user_2"] {
        let client = Twins::connect(address, role).await;
        let tools = client.tools().await;
        assert!(
            !tools.iter().any(|tool| tool.contains("noop")),
            "{role}: {tools:?}"
        );
        client.refused("noop_procedure").await;
        client.close().await;
    }
}
