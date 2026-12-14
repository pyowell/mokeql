//! ADR 0031 F. Exercise the guide's permission through POST /graphql.
mod in_process;

use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tower::ServiceExt as _;

#[tokio::test]
async fn webhook_list_narrows_the_authors_query() {
    let app = pilot(&[7], None).await;
    let (status, body) = query(app, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"data":{"AuthorMany":[{"author_id":7}]}}));
}

#[tokio::test]
async fn empty_webhook_list_matches_no_authors() {
    let app = pilot(&[], None).await;
    let (status, body) = query(app, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"data":{"AuthorMany":[]}}));
}

#[tokio::test]
async fn client_cannot_widen_memberships_or_supply_a_principal() {
    let app = pilot(&[7], None).await;
    let spoof = [("x-mokeql-allowed-author-ids", "[7,9,12]")];
    let (status, body) = query(app.clone(), &spoof).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"data":{"AuthorMany":[{"author_id":7}]}}));

    let (status, _) = query(app, &[("x-mokeql-principal", "forged")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn file_provider_replaces_the_webhook_list_for_the_verified_subject() {
    let provider = json!({
        "kind":"EntitlementProvider", "version":"v1",
        "definition":{
            "name":"memberships", "key":"principal.userId",
            "source":{"file":{"path":"tests/entitlements/authors.json"}},
            "mapping":[{"field":"author_id","type":"Int","collect":true,
                        "sessionVariable":"x-mokeql-allowed-author-ids"}]
        }
    });
    let app = pilot(&[9], Some(provider)).await;
    let (status, body) = query(app, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"data":{"AuthorMany":[{"author_id":7},{"author_id":12}]}})
    );
}

async fn pilot(ids: &[i32], provider: Option<Value>) -> Router {
    let reply = json!({
        "x-mokeql-role": "user",
        "x-mokeql-principal": {"subject":"user-7"},
        "x-mokeql-allowed-author-ids": ids
    });
    let hook = in_process::serve(Router::new().route(
        "/verify",
        get(move |headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer example-token");
            assert!(!headers.contains_key("x-mokeql-allowed-author-ids"));
            Json(reply)
        }),
    ))
    .await;
    let auth = json!({"version":"v3","definition":{"mode":{"webhook":{
        "method":"GET",
        "url":{"value":format!("http://{hook}/verify")},
        "principalIssuer":"https://auth.example.com",
        "customHeadersConfig":{"headers":{"forward":["Authorization"]}}
    }}}});

    let connector = in_process::serve(Router::new().route("/query", post(authors))).await;
    let mut metadata: Value = serde_json::from_str(include_str!(
        "execute/session_variables/json_enabled/array_session_variable/metadata.json"
    ))
    .unwrap();
    let mut schema: Value = serde_json::from_str(include_str!(
        "execute/common_metadata/postgres_connector_ndc_v01_schema.json"
    ))
    .unwrap();
    let objects = metadata["subgraphs"][0]["objects"].as_array_mut().unwrap();
    let permission = objects
        .iter_mut()
        .find(|object| object["kind"] == "ModelPermissions")
        .unwrap();
    let filter = &mut permission["definition"]["permissions"][0]["select"]["filter"];
    filter["fieldComparison"]["value"]["sessionVariable"] = json!("x-mokeql-allowed-author-ids");
    let links = schema["subgraphs"][0]["objects"].as_array_mut().unwrap();
    links[0]["definition"]["url"]["singleUrl"]["value"] = json!(format!("http://{connector}"));
    objects.append(links);
    if let Some(provider) = provider {
        metadata["supergraph"] = json!({"objects":[provider]});
    }

    let state = engine::EngineState::from_metadata_at(
        &metadata.to_string(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        &auth.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
        false,
    )
    .unwrap();
    engine::get_base_routes(state, 4096)
}

// This synthetic connector knows only its three rows and the incoming NDC predicate.
async fn authors(Json(request): Json<Value>) -> Json<Value> {
    assert_eq!(request["collection"], "author");
    let predicate = &request["query"]["predicate"];
    assert_eq!(predicate["column"]["name"], "id");
    assert_eq!(predicate["operator"], "_in");
    let allowed = predicate["value"]["value"].as_array().unwrap();
    let rows: Vec<_> = [7, 9, 12]
        .into_iter()
        .filter(|id| allowed.contains(&json!(id)))
        .map(|id| json!({"author_id":id}))
        .collect();
    Json(json!([{"rows":rows}]))
}

async fn query(app: Router, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut request = Request::post("/graphql")
        .header("content-type", "application/json")
        .header("authorization", "Bearer example-token")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            1,
        ))));
    for &(name, value) in headers {
        request = request.header(name, value);
    }
    let body = json!({"query":"{ AuthorMany { author_id } }"});
    let request = request
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
