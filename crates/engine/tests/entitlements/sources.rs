//! Synthetic one-row sources shared by the request tests and instruction bench.
use super::fixture;
use serde_json::{Value, json};

pub fn graph(source: &Value) -> Value {
    let mut graph: Value =
        serde_json::from_str(include_str!("../mokeql_names/metadata.json")).unwrap();
    graph["flags"] = json!({"json_session_variables":true});
    graph["supergraph"] = json!({"objects":[{
        "kind":"EntitlementProvider", "version":"v1", "definition":{
            "name":"memberships","key":"principal.userId","source":source,
            "mapping":[{"field":"id","collect":true,"type":"String","sessionVariable":"x-mokeql-projects"}]
        }
    }]});
    graph
}

pub fn auth() -> Value {
    fixture::jwt_config(true)
}

pub fn state(input: &Value) -> anyhow::Result<engine::EngineState> {
    engine::EngineState::from_metadata_at(
        &input.to_string(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        &auth().to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
        true,
    )
}

pub fn headers() -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", fixture::token(1)).parse().unwrap(),
    );
    headers.insert("x-mokeql-projects", "[9]".parse().unwrap());
    headers
}

pub fn model_input(address: std::net::SocketAddr) -> Value {
    let mut input = graph(&json!({"model":{"name":"default:Notes","userIdField":"userId"}}));
    let db = &mut input["subgraphs"][0]["objects"][0]["definition"];
    db["url"]["singleUrl"]["value"] = json!(format!("http://{address}"));
    db["schema"]["schema"]["scalar_types"]["String"]["comparison_operators"] =
        json!({"equals":{"type":"equal"}});
    let fields = &mut db["schema"]["schema"]["object_types"]["row"]["fields"];
    fields["member_id"] = fields["id"].clone();
    let row = &mut input["subgraphs"][0]["objects"][2]["definition"];
    row["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"userId","type":"String!"}));
    row["dataConnectorTypeMapping"][0]["fieldMapping"]["userId"] =
        json!({"column":{"name":"member_id"}});
    input
}

pub async fn connector() -> std::net::SocketAddr {
    let app = axum::Router::new().route(
        "/query",
        axum::routing::post(|| async {
            axum::Json(json!([{"rows":[{"id":"7","userId":"user-7"}]}]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("infrastructure failure binding entitlement connector");
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

pub fn file_input() -> Value {
    graph(&json!({"file":{"path":"tests/entitlements/memberships.json"}}))
}

pub fn api_source() -> Value {
    json!({"api":{"url":"https://example.invalid/memberships",
        "bearerToken":{"valueFromEnv":"MOKEQL_TEST_262_MISSING"}}})
}

// Only the test constructor can substitute a loopback URL and fake credential.
// Bind the parsed declaration through the same interface as startup and reload.
pub fn api_state(input: &Value, address: std::net::SocketAddr) -> engine::EngineState {
    use mokeql_metadata::entitlements::{Api, Source};
    let (_, extensions) = mokeql_metadata::parse(&input.to_string()).unwrap();
    let mut provider = extensions.provider.unwrap();
    assert!(matches!(provider.source, Source::Api(_)));
    provider.source = Source::Api(Api::loopback(address));
    let mut graph = input.clone();
    graph.as_object_mut().unwrap().remove("supergraph");
    let (metadata, auth) = engine::resolve_metadata(
        &graph.to_string(),
        &auth().to_string(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    let (auth, _) = engine::EngineState::bind_entitlements(
        auth,
        &provider,
        &metadata,
        std::path::Path::new("."),
        1,
    )
    .unwrap();
    engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
    )
    .unwrap()
}

pub async fn api_server() -> std::net::SocketAddr {
    let app = axum::Router::new().route(
        "/memberships",
        axum::routing::post(|| async {
            axum::Json(json!([{"issuer":"directory","userId":"user-7","id":"7"}]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("infrastructure failure binding entitlement API");
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}
