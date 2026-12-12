//! Responses written by `rowset-writer` (ADR 0014 step 1, ticket #82), offline.
//!
//! Each case is one of the engine's execution tests on the custom connector, run as that test
//! runs it (its metadata, request, sessions, variables and headers), with the connector served
//! from this process instead of Docker. Two things are checked:
//!
//! - every response the engine makes is also made by the code `rowset-writer` replaced, from the
//!   same `RowSet`s, and the two give the same bytes: graphql-frontend's
//!   `process-response-differential` feature, which this package's tests turn on, panics
//!   otherwise;
//! - the responses are the test's golden file (`expected.json`), as JSON.
//!
//! Together they cover the GraphQL compiler of output shapes on nested objects and arrays,
//! relationships, `__typename`, aggregates, commands (functions and procedures, scalar, object
//! and array results), relationships to commands and forwarded response headers. Global IDs,
//! `_entities` and remote joins run on Postgres, so they are checked by the same feature in
//! `just test` (`execution.rs`, `relationship.rs`), with the Docker services.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::post};
use custom_connector::state::AppState;
use engine_types::{ExposeInternalErrors, HttpContext};
use graphql_schema::GDS;
use lang_graphql::ast::common as ast;
use lang_graphql::http::RawRequest;
use reqwest::header::{HeaderMap, HeaderName};
use serde_json::{Value, json};

const CUSTOM_V02: &str = "execute/common_metadata/custom_connector_v02_schema.json";
const COMMANDS: &str = "execute/common_metadata/command_metadata.json";

/// Each case: an execution test's directory and the common metadata its test merges in (its
/// NDC v0.2 variant, where it has two).
const CASES: &[(&str, &[&str])] = &[
    ("execute/models/select_many/nested_select", &[CUSTOM_V02]),
    (
        "execute/models/select_many/nested_select/relationship",
        &[
            CUSTOM_V02,
            "execute/models/select_many/nested_select/metadata.json",
        ],
    ),
    ("execute/commands/functions", &[CUSTOM_V02, COMMANDS]),
    (
        "execute/commands/functions/object_array_output_type/output_permissions",
        &[COMMANDS, CUSTOM_V02],
    ),
    (
        "execute/commands/procedures/object_array_output_type/output_permissions",
        &[COMMANDS, CUSTOM_V02],
    ),
    (
        "execute/commands/functions/forward_headers",
        &[COMMANDS, CUSTOM_V02],
    ),
    (
        "execute/commands/procedures/forward_headers",
        &[COMMANDS, CUSTOM_V02],
    ),
    (
        "execute/relationships/model_to_command",
        &[COMMANDS, CUSTOM_V02],
    ),
    (
        "execute/aggregates/root_field/custom_count_return_type",
        &[
            "execute/aggregates/common_metadata/custom_connector_v02_types.json",
            "execute/aggregates/common_metadata/supergraph.json",
            CUSTOM_V02,
        ],
    ),
];

#[tokio::test(flavor = "multi_thread")]
async fn responses_written_by_rowset_writer_are_todays() {
    for (case, common_metadata) in CASES {
        check_case(case, common_metadata).await;
    }
}

async fn check_case(case: &str, common_metadata: &[&str]) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let dir = root.join(case);
    // A fresh connector per case: procedures change its state.
    let connector = start_connector().await;

    let mut metadata = common::merge_with_common_metadata(
        &dir.join("metadata.json"),
        common_metadata.iter().map(|path| root.join(path)),
    )
    .expect("merge the metadata");
    point_custom_links_at(&mut metadata, &format!("http://{connector}"));
    let metadata = open_dds::traits::OpenDd::deserialize(metadata, jsonpath::JSONPath::new())
        .expect("the metadata parses");
    let (resolved, _) =
        metadata_resolve::resolve(metadata, &common::test_metadata_resolve_configuration())
            .expect("the metadata resolves");
    let resolved = Arc::new(resolved);
    let schema = GDS::build_schema(&GDS {
        metadata: resolved.clone(),
    })
    .expect("the schema builds");

    let query = read(&dir.join("request.gql")).expect("request.gql");
    let sessions = common::read_sessions(&dir.join("session_variables.json")).expect("sessions");
    let variables: Option<Vec<BTreeMap<ast::Name, Value>>> = read(&dir.join("variables.json"))
        .map(|text| serde_json::from_str(&text).expect("variables parse"));
    let headers: Vec<HeaderMap> = match read(&dir.join("headers.json")) {
        Some(text) => serde_json::from_str::<Vec<BTreeMap<String, String>>>(&text)
            .expect("headers parse")
            .into_iter()
            .map(|headers| {
                headers
                    .into_iter()
                    .map(|(name, value)| {
                        (name.parse::<HeaderName>().unwrap(), value.parse().unwrap())
                    })
                    .collect()
            })
            .collect(),
        None => sessions.iter().map(|_| HeaderMap::new()).collect(),
    };
    let expected_headers: Option<Vec<Vec<String>>> = read(&dir.join("expected_headers.json"))
        .map(|text| serde_json::from_str(&text).expect("expected headers parse"));

    let http_context = HttpContext {
        client: reqwest::Client::new(),
        ndc_response_size_limit: None,
        ndc_flights: None,
    };
    let mut responses = Vec::new();
    for (index, (session, headers)) in sessions.iter().zip(&headers).enumerate() {
        let request = RawRequest {
            operation_name: None,
            query: query.clone(),
            variables: variables.as_ref().map(|variables| variables[index].clone()),
        };
        let (_, response) = graphql_frontend::execute_query(
            ExposeInternalErrors::Expose,
            &http_context,
            &schema,
            &resolved,
            session,
            headers,
            request,
            None,
        )
        .await;
        let response = response.inner();
        if let Some(expected_headers) = &expected_headers {
            for name in &expected_headers[index] {
                assert!(
                    response.headers.contains_key(name.as_str()),
                    "{case}: header {name} not found in the response"
                );
            }
        }
        responses.push(serde_json::to_value(&response).expect("the response serializes"));
    }

    let expected: Value =
        serde_json::from_str(&read(&dir.join("expected.json")).expect("expected.json"))
            .expect("expected.json parses");
    assert_eq!(Value::Array(responses), expected, "{case}");
}

fn read(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Every `DataConnectorLink` named `custom` serves from `url`.
fn point_custom_links_at(metadata: &mut Value, url: &str) {
    for subgraph in metadata["subgraphs"].as_array_mut().into_iter().flatten() {
        for object in subgraph["objects"].as_array_mut().into_iter().flatten() {
            if object["kind"] == "DataConnectorLink" && object["definition"]["name"] == "custom" {
                object["definition"]["url"] = json!({ "singleUrl": { "value": url } });
            }
        }
    }
}

/// The custom connector's `/query` and `/mutation`, served from this process, with
/// relationships on (as the `custom_connector` service runs it).
async fn start_connector() -> SocketAddr {
    let mut state = custom_connector::state::init_app_state().expect("connector state");
    state.enable_relationship_support = true;
    let app = Router::new()
        .route("/query", post(query))
        .route("/mutation", post(mutation))
        .with_state(Arc::new(state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

async fn query(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ndc_models::QueryRequest>,
) -> custom_connector::query::Result<Json<ndc_models::QueryResponse>> {
    custom_connector::query::execute_query_request(&state, &request).map(Json)
}

async fn mutation(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ndc_models::MutationRequest>,
) -> custom_connector::query::Result<Json<ndc_models::MutationResponse>> {
    custom_connector::mutation::execute_mutation_request(&state, &request).map(Json)
}
