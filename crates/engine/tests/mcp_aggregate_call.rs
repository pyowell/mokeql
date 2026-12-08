//! `tools/call` of `aggregate_<model>` against real connectors (ADR 0016's tool table):
//! rmcp's 2026-07-28 client calls the tool through the route, and every number it returns
//! equals the one its GraphQL twin returns on `/graphql`, sent with the same token.
//!
//! - Without `group_by`, the twin is `<Model>_aggregate` with the same `where`, `limit` and
//!   `offset` in `filter_input`.
//! - With `group_by`, GraphQL has no groups root field in this engine, so each group's twin is
//!   `<Model>_aggregate` filtered on that group's key; and the groups' keys are the distinct
//!   values of the field that `<Model>` returns.
//!
//! Needs the Docker services (`NEEDS_SERVICES` in `xtask/src/main.rs`): ndc-postgres NDC v0.2 at
//! `localhost:8082` (the engine's `aggregates/root_field/filtering` metadata on `Invoice`;
//! ndc-postgres does not group) and the custom connector at `localhost:8102` (`Actors` of
//! `tests/mcp_aggregates/actors.json`, which this ticket adds, since the chinook workload's
//! metadata has no AggregateExpression; the custom connector groups).

use std::collections::BTreeSet;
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

const JWT_KEY: &str = "mcp-aggregate-call-test-secret";

/// The engine's routes with `/mcp` merged as `main.rs` merges it, under JWT auth, on the
/// subgraphs (and supergraph objects, for the GraphqlConfig) of `files`, composed in order.
async fn start_engine(files: &[&str]) -> SocketAddr {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut version = Value::Null;
    let mut subgraphs = Vec::new();
    let mut supergraph = Vec::new();
    for file in files {
        let document: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(file)).expect("read a metadata file"),
        )
        .expect("metadata is JSON");
        version = document["version"].clone();
        if let Some(these) = document["subgraphs"].as_array() {
            subgraphs.extend(these.iter().cloned());
        }
        if let Some(these) = document["supergraph"]["objects"].as_array() {
            supergraph.extend(these.iter().cloned());
        }
    }
    let metadata = json!({
        "version": version,
        "supergraph": { "objects": supergraph },
        "subgraphs": subgraphs,
    })
    .to_string();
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

    async fn close(self) {
        self.mcp.cancel().await.expect("close the client");
    }
}

/// The MCP aggregates object, which must have exactly `expected`'s keys and values.
fn assert_aggregates(mcp: &Value, expected: &Value, context: &str) {
    assert_eq!(
        mcp,
        &json!({ "aggregates": expected }),
        "{context}: MCP and its GraphQL twin"
    );
}

/// ndc-postgres on the Chinook `Invoice` table. `user` does not see `BillingCountry`.
#[tokio::test(flavor = "multi_thread")]
async fn aggregates_equal_graphql_on_ndc_postgres() {
    let address = start_engine(&[
        "crates/engine/tests/execute/aggregates/root_field/filtering/metadata.json",
        "crates/engine/tests/execute/aggregates/common_metadata/pg_types.json",
        "crates/engine/tests/execute/aggregates/common_metadata/supergraph.json",
        "crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v02_schema.json",
        "crates/engine/tests/execute/aggregates/root_field/filtering/metadata_ndc_v02.json",
    ])
    .await;

    let admin = Twins::connect(address, "admin").await;
    // The default: a count of every row.
    let all = admin.call("aggregate_invoice", json!({})).await;
    let twin = admin
        .graphql(
            "query { Invoice_aggregate { _count } }",
            "Invoice_aggregate",
        )
        .await;
    assert_aggregates(&all, &json!({ "count": twin["_count"] }), "count");
    let rows = twin["_count"].as_u64().expect("a count");
    assert!(rows > 100, "{twin}");

    // Each kind of function, on every row, and on a filtered, limited slice of the rows.
    let aggregates = json!([
        { "function": "count" },
        { "function": "_sum", "field": "Total" },
        { "function": "_min", "field": "Total" },
        { "function": "_max", "field": "Total" },
        { "function": "count_distinct", "field": "BillingCountry" },
        { "function": "_max", "field": "InvoiceDate" },
    ]);
    let selection = "_count Total { _sum _min _max } BillingCountry { _count_distinct } \
                     InvoiceDate { _max }";
    let expect = |twin: &Value| {
        json!({
            "count": twin["_count"],
            "_sum_Total": twin["Total"]["_sum"],
            "_min_Total": twin["Total"]["_min"],
            "_max_Total": twin["Total"]["_max"],
            "count_distinct_BillingCountry": twin["BillingCountry"]["_count_distinct"],
            "_max_InvoiceDate": twin["InvoiceDate"]["_max"],
        })
    };
    let mcp = admin
        .call("aggregate_invoice", json!({ "aggregates": aggregates }))
        .await;
    let twin = admin
        .graphql(
            &format!("query {{ Invoice_aggregate {{ {selection} }} }}"),
            "Invoice_aggregate",
        )
        .await;
    assert_aggregates(&mcp, &expect(&twin), "every row");

    let mcp = admin
        .call(
            "aggregate_invoice",
            json!({
                "aggregates": aggregates,
                "where": { "BillingCountry": { "_eq": "USA" } },
            }),
        )
        .await;
    let twin = admin
        .graphql(
            &format!(
                "query {{ Invoice_aggregate(filter_input: \
                 {{ where: {{ BillingCountry: {{ _eq: \"USA\" }} }} }}) {{ {selection} }} }}"
            ),
            "Invoice_aggregate",
        )
        .await;
    assert_aggregates(&mcp, &expect(&twin), "where");
    let usa = twin["_count"].as_u64().expect("a count");
    assert!(usa > 0 && usa < rows, "{twin}");

    // A limit and an offset bound the rows aggregated (not ordered, so only the count is
    // compared: which rows a connector takes is its own).
    let mcp = admin
        .call("aggregate_invoice", json!({ "limit": 10, "offset": 5 }))
        .await;
    let twin = admin
        .graphql(
            "query { Invoice_aggregate(filter_input: { limit: 10, offset: 5 }) { _count } }",
            "Invoice_aggregate",
        )
        .await;
    assert_aggregates(
        &mcp,
        &json!({ "count": twin["_count"] }),
        "limit and offset",
    );
    assert_eq!(twin["_count"], 10, "{twin}");
    admin.close().await;

    let user = Twins::connect(address, "user").await;
    let mcp = user
        .call(
            "aggregate_invoice",
            json!({ "aggregates": [{ "function": "count" }, { "function": "_sum", "field": "Total" }] }),
        )
        .await;
    let twin = user
        .graphql(
            "query { Invoice_aggregate { _count Total { _sum } } }",
            "Invoice_aggregate",
        )
        .await;
    assert_aggregates(
        &mcp,
        &json!({ "count": twin["_count"], "_sum_Total": twin["Total"]["_sum"] }),
        "user",
    );
    user.close().await;
}

/// The groups of one call: each group's key and aggregates.
fn groups(mcp: &Value) -> Vec<(Value, Value)> {
    mcp["groups"]
        .as_array()
        .unwrap_or_else(|| panic!("no groups: {mcp}"))
        .iter()
        .map(|group| {
            let keys: Vec<&String> = group.as_object().expect("an object").keys().collect();
            assert_eq!(keys, ["group_key", "aggregates"], "{group}");
            (group["group_key"].clone(), group["aggregates"].clone())
        })
        .collect()
}

/// The custom connector's `actors`, grouped by `movie_id`. `user` may select only the actors
/// of movie 1, and does not see `name`.
#[tokio::test(flavor = "multi_thread")]
async fn groups_equal_graphql_on_the_custom_connector() {
    let address = start_engine(&[
        "crates/engine/tests/mcp_aggregates/actors.json",
        "crates/engine/tests/execute/aggregates/common_metadata/supergraph.json",
        "crates/engine/tests/execute/common_metadata/custom_connector_v02_schema.json",
    ])
    .await;

    for role in ["admin", "user"] {
        let twins = Twins::connect(address, role).await;
        let mcp = twins
            .call(
                "aggregate_actors",
                json!({
                    "group_by": ["movie_id"],
                    "aggregates": [
                        { "function": "count" },
                        { "function": "_max", "field": "id" },
                        { "function": "_min", "field": "id" },
                    ],
                }),
            )
            .await;
        let groups = groups(&mcp);

        // The groups are the distinct movies the role sees.
        let rows = twins
            .graphql("query { Actors { movie_id } }", "Actors")
            .await;
        let movies: BTreeSet<i64> = rows
            .as_array()
            .expect("rows")
            .iter()
            .map(|row| row["movie_id"].as_i64().expect("a movie_id"))
            .collect();
        let grouped: BTreeSet<i64> = groups
            .iter()
            .map(|(key, _)| key["movie_id"].as_i64().expect("a movie_id"))
            .collect();
        assert_eq!(grouped, movies, "{role}: {mcp}");
        assert_eq!(
            groups.len(),
            movies.len(),
            "{role}: a group per movie: {mcp}"
        );
        if role == "user" {
            assert_eq!(movies, BTreeSet::from([1]), "the permission keeps movie 1");
        } else {
            assert!(movies.len() > 1, "{movies:?}");
        }

        // Each group's numbers are those of the aggregate filtered on its key.
        let mut total = 0;
        for (key, aggregates) in &groups {
            let movie = &key["movie_id"];
            let twin = twins
                .graphql(
                    &format!(
                        "query {{ Actors_aggregate(filter_input: \
                         {{ where: {{ movie_id: {{ _eq: {movie} }} }} }}) \
                         {{ _count id {{ _max _min }} }} }}"
                    ),
                    "Actors_aggregate",
                )
                .await;
            assert_eq!(
                aggregates,
                &json!({
                    "count": twin["_count"],
                    "_max_id": twin["id"]["_max"],
                    "_min_id": twin["id"]["_min"],
                }),
                "{role}, movie {movie}"
            );
            total += twin["_count"].as_u64().expect("a count");
        }
        assert_eq!(total, rows.as_array().expect("rows").len() as u64, "{role}");

        // Without `group_by`, the same tool's numbers equal `Actors_aggregate`'s.
        let mcp = twins
            .call(
                "aggregate_actors",
                json!({ "aggregates": [{ "function": "count" }, { "function": "count_distinct", "field": "movie_id" }] }),
            )
            .await;
        let twin = twins
            .graphql(
                "query { Actors_aggregate { _count movie_id { _count_distinct } } }",
                "Actors_aggregate",
            )
            .await;
        assert_aggregates(
            &mcp,
            &json!({
                "count": twin["_count"],
                "count_distinct_movie_id": twin["movie_id"]["_count_distinct"],
            }),
            role,
        );
        assert_eq!(
            twin["movie_id"]["_count_distinct"].as_u64(),
            Some(movies.len() as u64),
            "{role}"
        );
        twins.close().await;
    }

    // `limit` and `offset` page through the groups.
    let admin = Twins::connect(address, "admin").await;
    let all = groups(
        &admin
            .call("aggregate_actors", json!({ "group_by": ["movie_id"] }))
            .await,
    );
    let page = groups(
        &admin
            .call(
                "aggregate_actors",
                json!({ "group_by": ["movie_id"], "limit": 1, "offset": 1 }),
            )
            .await,
    );
    assert_eq!(page.len(), 1, "{page:?}");
    assert_eq!(page[0], all[1], "the second group of {all:?}");
    admin.close().await;
}
