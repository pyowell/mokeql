//! Exercise validation with the test-only API adapter. No metadata can enable loopback.
use super::*;
use axum::{Json, Router, http::StatusCode, routing::post};
use mokeql_metadata::entitlements::Api;
use serde_json::{Value, json};

pub(super) fn review_files(dir: &Path, source: &Value) -> (PathBuf, PathBuf, PathBuf) {
    let metadata = dir.join("metadata.json");
    let auth = dir.join("auth.json");
    let probes = dir.join("probes.json");
    let mut config: Value = serde_json::from_str(include_str!(
        "../../../../tests/mokeql_names/auth_config.json"
    ))
    .unwrap();
    config["definition"]["mode"]["jwt"]["issuer"] = json!("directory");
    fs::write(&auth, config.to_string()).unwrap();
    fs::write(&probes,json!({"visibility":{"model":"default:Notes","field":"id","role":"user","sessionVariable":"x-mokeql-projects"},"narrow":{"subject":"sample","rows":[{"id":"private"}]},"empty":"empty","missing":"absent"}).to_string()).unwrap();
    let mut graph: Value =
        serde_json::from_str(include_str!("../../../../tests/mokeql_names/metadata.json")).unwrap();
    graph["flags"] = json!({"json_session_variables":true});
    let objects = &mut graph["subgraphs"][0]["objects"];
    objects[0]["definition"]["schema"]["schema"]["scalar_types"]["String"]["comparison_operators"]
        ["_in"] = json!({"type":"in"});
    objects[6]["definition"]["permissions"][0]["select"]["filter"] = json!({"fieldComparison":{"field":"id","operator":"_in","value":{"sessionVariable":"x-mokeql-projects"}}});
    graph["supergraph"] = json!({"objects":[{"kind":"EntitlementProvider","version":"v1","definition":{
        "name":"membership","key":"principal.userId",
        "mapping":[{"field":"id","type":"String","collect":true,"sessionVariable":"x-mokeql-projects"}],
        "source":source
    }}]});
    fs::write(&metadata, graph.to_string()).unwrap();
    (metadata, auth, probes)
}

#[tokio::test]
async fn api_probes_require_exact_rows_and_a_real_not_found_response() {
    let dir = tempfile::tempdir().unwrap();
    let (metadata, auth, probes) = review_files(
        dir.path(),
        &json!({"api":{"url":"https://example.invalid/","bearerToken":{"valueFromEnv":"MOKEQL_UNSET"}}}),
    );
    let row = json!({"issuer":"directory","userId":"sample","id":"private"});
    let ok = StatusCode::OK;
    let missing = StatusCode::NOT_FOUND;
    for (narrow, absent, expected) in [
        (json!([row]), missing, Ok("api narrow=1 empty=1 missing=1")),
        (json!([]), missing, Err("grant empty")),
        (json!([row, row]), missing, Err("grant overbroad")),
        (
            json!([{"userId":"wrong","issuer":"directory","id":"private"}]),
            missing,
            Err("grant malformed"),
        ),
        (json!([row]), ok, Err("grant unexpected")),
        (
            json!([row]),
            StatusCode::BAD_GATEWAY,
            Err("source unavailable"),
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("infrastructure failure binding API");
        let mut release = Release::load(&metadata).unwrap();
        release.provider.as_mut().unwrap().source =
            Source::Api(Api::loopback(listener.local_addr().unwrap()));
        let app = Router::new().route(
            "/memberships",
            post(move |Json(body): Json<Value>| {
                let rows = narrow.clone();
                async move {
                    match body["userId"].as_str() {
                        Some("sample") => (ok, Json(rows)),
                        Some("empty") => (ok, Json(json!([]))),
                        Some("absent") => (absent, Json(json!([]))),
                        _ => (StatusCode::BAD_REQUEST, Json(Value::Null)),
                    }
                }
            }),
        );
        let peer = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let report = release.validate(&auth, &probes).await;
        assert_eq!(report.as_deref().map_err(|e| *e), expected);
        peer.abort();
    }
}
