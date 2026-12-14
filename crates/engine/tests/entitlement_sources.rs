//! ADR 0031 B through metadata resolution and authenticated requests.
use serde_json::{Value, json};
#[path = "entitlements/sources.rs"]
mod sources;
use sources::{auth, graph, headers, model_input, state};

#[cfg(unix)]
#[test]
fn startup_refuses_an_invalid_cache_even_without_the_experimental_flag() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("auth.json"), auth().to_string()).unwrap();
    let mut input = graph(&json!({"file":{"path":"access.json"}}));
    input["supergraph"]["objects"][0]["definition"]["ttlSeconds"] = json!(29);
    std::fs::write(dir.path().join("metadata.json"), input.to_string()).unwrap();
    std::fs::write(dir.path().join("access.json"), "{}").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_mokeql"))
        .env_clear()
        .current_dir(dir.path())
        .args([
            "--metadata-path",
            "metadata.json",
            "--authn-config-path",
            "auth.json",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("infrastructure failure launching engine");
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("engine did not reject the provider at startup");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output
            .status
            .code()
            .expect("infrastructure failure: engine terminated by signal"),
        1
    );
    let message = String::from_utf8(output.stdout).unwrap();
    assert!(message.contains("ttlSeconds"), "{message}");
}

#[test]
fn provider_targets_are_validated_before_opening_the_source() {
    for target in [
        "x-mokeql-role",
        "X-MokeQL-User-Id",
        "x-mokeql-principal",
        "x-mokeql-token-marker",
        "private-target",
    ] {
        let mut input = graph(&json!({"file":{"path":"absent.json"}}));
        input["supergraph"]["objects"][0]["definition"]["mapping"][0]["sessionVariable"] =
            json!(target);
        let error = engine::resolve_metadata(
            &input.to_string(),
            &auth().to_string(),
            &metadata_resolve::configuration::Configuration::default(),
        )
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("entitlement targets"), "{error}");
        assert!(!error.contains(target));
    }
}

#[path = "entitlements/fixture.rs"]
#[allow(dead_code)]
mod fixture;

#[tokio::test]
async fn file_replaces_claims_with_only_the_verified_users_rows() {
    let input = sources::file_input();
    let state = state(&input).unwrap();
    let session = fixture::authorize(&state, &headers()).await.unwrap();
    assert_eq!(
        session
            .variables
            .get(&"x-mokeql-projects".parse().unwrap())
            .unwrap()
            .as_value()
            .unwrap(),
        json!(["7"])
    );
}

#[test]
fn provider_cache_limits_are_checked_at_load() {
    let mut input = sources::file_input();
    for (field, value, valid) in [
        ("ttlSeconds", 29, false),
        ("ttlSeconds", 30, true),
        ("ttlSeconds", 60, true),
        ("ttlSeconds", 61, false),
        ("cacheBytes", 0, true),
        ("cacheBytes", 33_554_433, false),
    ] {
        input["supergraph"]["objects"][0]["definition"][field] = json!(value);
        assert_eq!(
            mokeql_metadata::parse(&input.to_string()).is_ok(),
            valid,
            "{field}={value}"
        );
        input["supergraph"]["objects"][0]["definition"]
            .as_object_mut()
            .unwrap()
            .remove(field);
    }
}

#[test]
fn extensions_cannot_discard_an_unbound_provider() {
    let (metadata, extensions) =
        mokeql_metadata::parse(&sources::file_input().to_string()).unwrap();
    let (resolved, _) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    assert!(extensions.resolve(&resolved).is_err());
}

#[test]
fn provider_timeout_has_an_inclusive_ten_second_ceiling() {
    let mut input = sources::file_input();
    input["supergraph"]["objects"][0]["definition"]["timeoutMs"] = json!(10_000);
    state(&input).unwrap();
    input["supergraph"]["objects"][0]["definition"]["timeoutMs"] = json!(10_001);
    let error = state(&input).err().expect("excessive timeout").to_string();
    assert!(
        error.contains("timeoutMs") && error.contains("10000"),
        "{error}"
    );
}

#[test]
fn provider_requires_unique_keys_json_lists_and_positive_limits() {
    let input = graph(&json!({"file":{"path":"tests/entitlements/memberships.json"}}));
    for (pointer, bad) in [
        ("/flags/json_session_variables", json!(false)),
        (
            "/supergraph/objects/0/definition/source/file",
            json!({"path":"tests/entitlements/memberships.json","unknown":"private"}),
        ),
        (
            "/supergraph/objects/0/definition/mapping/0/type",
            json!("private"),
        ),
    ] {
        let mut invalid = input.clone();
        *invalid.pointer_mut(pointer).unwrap() = bad;
        let error = state(&invalid).err().expect(pointer).to_string();
        assert!(!error.contains("private"), "{error}");
    }
    for key in ["timeoutMs", "maxBytesPerUser", "maxEntriesPerUser"] {
        let mut invalid = input.clone();
        invalid["supergraph"]["objects"][0]["definition"][key] = json!(0);
        assert!(state(&invalid).is_err());
    }
    let duplicate = input
        .to_string()
        .replace("\"field\":", "\"field\":\"private\",\"field\":");
    let error = mokeql_metadata::parse(&duplicate).unwrap_err().to_string();
    assert!(
        error.contains("duplicate") && !error.contains("private"),
        "{error}"
    );
    let mut repeated = input.clone();
    repeated["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push(input["supergraph"]["objects"][0].clone());
    assert!(state(&repeated).is_err());
    let mut aliased = input.clone();
    let mut alias = input["supergraph"]["objects"][0]["definition"]["mapping"][0].clone();
    alias["sessionVariable"] = json!(" X-MokeQL-PROJECTS ");
    aliased["supergraph"]["objects"][0]["definition"]["mapping"]
        .as_array_mut()
        .unwrap()
        .push(alias);
    assert!(state(&aliased).is_err());
}

#[test]
fn invalid_provider_envelope_does_not_disclose_keys() {
    let mut input = sources::file_input();
    input["supergraph"]["objects"][0] =
        json!({"kind":"EntitlementProvider","version":"v1","private":{}});
    let error = mokeql_metadata::parse(&input.to_string())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("definition") && !error.contains("private"),
        "{error}"
    );
}

#[test]
fn legacy_permissions_require_string_scalars() {
    let mut input = sources::file_input();
    input["flags"]["json_session_variables"] = json!(false);
    input["supergraph"]["objects"][0]["definition"]["mapping"][0]["collect"] = json!(false);
    for scalar in ["String", "ID", "Boolean", "Int", "Float"] {
        input["supergraph"]["objects"][0]["definition"]["mapping"][0]["type"] = json!(scalar);
        assert_eq!(
            mokeql_metadata::parse(&input.to_string()).is_ok(),
            matches!(scalar, "String" | "ID"),
            "{scalar}"
        );
    }
}

#[cfg(unix)]
#[test]
fn malformed_rows_past_either_cap_reject_the_entire_file() {
    for limits in [json!({"maxEntriesPerUser":1}), json!({"maxBytesPerUser":1})] {
        for bad in [json!(null), json!({}), json!({"id":12})] {
            let file = json!({"user-7":[{"id":"valid"},bad]});
            assert!(file_state(&file.to_string(), &limits).is_err(), "{file}");
        }
    }
}

#[cfg(unix)]
fn file_state(contents: &str, limits: &Value) -> anyhow::Result<engine::EngineState> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("memberships.json"), contents).unwrap();
    let mut input = graph(&json!({"file":{"path":"memberships.json"}}));
    input["supergraph"]["objects"][0]["definition"]
        .as_object_mut()
        .unwrap()
        .extend(limits.as_object().unwrap().clone());
    engine::EngineState::from_metadata_at(
        &input.to_string(),
        dir.path(),
        &auth().to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
        true,
    )
}

async fn response(state: engine::EngineState) -> (axum::http::StatusCode, Value) {
    graphql(state, "{ __typename }").await
}

async fn graphql(state: engine::EngineState, query: &str) -> (axum::http::StatusCode, Value) {
    use tower::ServiceExt as _;
    let mut request = axum::http::Request::post("/graphql")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            1,
        ))))
        .body(axum::body::Body::from(json!({"query":query}).to_string()))
        .unwrap();
    *request.headers_mut() = headers();
    request
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    let response = engine::get_base_routes(state, 4096)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[cfg(unix)]
#[tokio::test]
async fn cap_counts_complete_compact_output_including_keys_and_utf8() {
    let file = r#"{"user-7":[{"id":"é"},{"id":"9"}]}"#;
    let size = r#"{"x-mokeql-projects":["é","9"]}"#.len();
    let exact = file_state(file, &json!({"maxBytesPerUser":size,"maxEntriesPerUser":2})).unwrap();
    assert_eq!(response(exact).await.0, 200);
    for limits in [
        json!({"maxBytesPerUser":size-1}),
        json!({"maxEntriesPerUser":1}),
    ] {
        let (status, body) = response(file_state(file, &limits).unwrap()).await;
        assert_eq!(status, 403);
        assert_eq!(body["errors"][0]["message"], "ENTITLEMENTS_TOO_LARGE");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn repeated_fields_count_escaped_bytes_for_each_target() {
    let file = r#"{"user-7":[{"id":"\"\\\n"}]}"#;
    let size = r#"{"x-mokeql-a":"\"\\\n","x-mokeql-b":["\"\\\n"]}"#.len();
    for (limit, status) in [(size, 200), (size - 1, 403)] {
        let config = json!({"maxBytesPerUser":limit, "mapping":[
            {"field":"id","type":"String","sessionVariable":"x-mokeql-a"},
            {"field":"id","type":"String","sessionVariable":"x-mokeql-b","collect":true}
        ]});
        assert_eq!(response(file_state(file, &config).unwrap()).await.0, status);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn explicit_empty_is_not_a_missing_subject_or_an_invalid_file() {
    let empty = file_state(r#"{"user-7":[]}"#, &json!({})).unwrap();
    let session = fixture::authorize(&empty, &headers()).await.unwrap();
    assert_eq!(
        session
            .variables
            .get(&"x-mokeql-projects".parse().unwrap())
            .unwrap()
            .as_value()
            .unwrap(),
        json!([])
    );
    let (status, body) = response(file_state("{}", &json!({})).unwrap()).await;
    assert_eq!(status, 403);
    assert_eq!(
        body["errors"][0]["message"],
        "Entitlement resolution denied"
    );
    for invalid in [
        r#"{"private":[{}]}"#,
        r#"{"private":[{"id":1}]}"#,
        r#"{"private":[],"private":[]}"#,
        r#"{"private":[{"id":"a","id":"b"}]}"#,
    ] {
        let error = file_state(invalid, &json!({}))
            .err()
            .expect("invalid data")
            .to_string();
        assert!(!error.contains("private"), "{error}");
    }
    for path in ["../private.json", "/private.json"] {
        let error = state(&graph(&json!({"file":{"path":path}})))
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("relative"), "{error}");
    }
}

mod in_process;

#[tokio::test]
async fn a_single_case_variant_subject_denies_the_whole_model_lookup() {
    use axum::{Json, Router, routing::post};
    let address = in_process::serve(Router::new().route(
        "/query",
        post(|Json(query): Json<Value>| async move {
            let predicate = &query["query"]["predicate"];
            assert_eq!(predicate["value"]["value"], "user-7");
            assert_eq!(predicate["column"]["name"], "member_id");
            assert_eq!(query["query"]["fields"]["userId"]["column"], "member_id");
            Json(json!([{"rows":[
                {"userId":"user-7","id":"7"},
                {"userId":"User-7","id":"9"}
            ]}]))
        }),
    ))
    .await;
    let engine = state(&model_input(address)).unwrap();
    assert_eq!(
        fixture::authorize(&engine, &headers()).await.unwrap_err(),
        fixture::entitlements::Denied::Invalid
    );
}

#[tokio::test]
async fn all_sources_filter_the_same_rows_and_deny_the_same_overflow() {
    use axum::{Json, Router, routing::post};
    let api = in_process::serve(Router::new().route(
        "/memberships",
        post(|| async {
            Json(json!([
                {"issuer":"directory","userId":"user-7","author_id":7},
                {"issuer":"directory","userId":"user-7","author_id":12}
            ]))
        }),
    ))
    .await;
    let address = in_process::serve(Router::new().route(
        "/query",
        post(
            |headers: axum::http::HeaderMap, Json(query): Json<Value>| async move {
                let predicate = &query["query"]["predicate"];
                if predicate["column"]["name"] == "first_name" {
                    assert!(
                        !headers.contains_key("authorization")
                            && !headers.contains_key("x-mokeql-projects")
                    );
                    assert_eq!(query["collection"], "author");
                    assert_eq!(query["query"]["fields"]["author_id"]["column"], "id");
                    assert_eq!(predicate["operator"], "_eq");
                    assert_eq!(query["variables"][0]["subject"], "user-7");
                    assert_eq!(predicate["value"]["name"], "subject");
                    assert_eq!(query["query"]["fields"]["first_name"]["column"], "first_name");
                    return Json(json!([{"rows":[{"author_id":7,"first_name":"user-7"},{"author_id":12,"first_name":"user-7"}]}]));
                }
                assert_eq!(predicate["operator"], "_in");
                let allowed = predicate["value"]["value"].as_array().unwrap();
                let rows: Vec<_> = [7, 9, 12]
                    .into_iter()
                    .filter(|id| allowed.contains(&json!(id)))
                    .map(|id| json!({"author_id":id}))
                    .collect();
                Json(json!([{"rows":rows}]))
            },
        ),
    ))
    .await;
    let mut input: Value = serde_json::from_str(include_str!(
        "execute/session_variables/json_enabled/array_session_variable/metadata.json"
    ))
    .unwrap();
    let mut schema: Value = serde_json::from_str(include_str!(
        "execute/common_metadata/postgres_connector_ndc_v01_schema.json"
    ))
    .unwrap();
    let objects = input["subgraphs"][0]["objects"].as_array_mut().unwrap();
    for object in &mut *objects {
        if object["kind"] == "ModelPermissions" {
            object["definition"]["permissions"][0]["select"]["filter"]["fieldComparison"]["value"]
                ["sessionVariable"] = json!("x-mokeql-projects");
        }
    }
    let connector = schema["subgraphs"][0]["objects"].as_array_mut().unwrap();
    connector[0]["definition"]["url"]["singleUrl"]["value"] = json!(format!("http://{address}"));
    connector[0]["definition"]["schema"]["capabilities"]["capabilities"]["query"]["variables"] =
        json!({});
    objects.append(connector);
    for source in [
        json!({"file":{"path":"tests/entitlements/authors.json"}}),
        json!({"model":{"name":"default:Authors","userIdField":"first_name"}}),
        sources::api_source(),
    ] {
        input["supergraph"] = graph(&source)["supergraph"].take();
        input["supergraph"]["objects"][0]["definition"]["mapping"][0] = json!({"field":"author_id","collect":true,"type":"Int","sessionVariable":"x-mokeql-projects"});
        let bind = |input: &Value| {
            if source.get("api").is_some() {
                sources::api_state(input, api)
            } else {
                state(input).unwrap()
            }
        };
        let query = "{ AuthorMany { author_id } }";
        let (status, body) = graphql(bind(&input), query).await;
        assert_eq!(status, 200);
        assert_eq!(
            body,
            json!({"data":{"AuthorMany":[{"author_id":7},{"author_id":12}]}})
        );
        input["supergraph"]["objects"][0]["definition"]["maxEntriesPerUser"] = json!(1);
        let (status, body) = graphql(bind(&input), query).await;
        assert_eq!(status, 403);
        assert!(body.to_string().contains("ENTITLEMENTS_TOO_LARGE"));
    }
}

#[tokio::test]
async fn repeated_token_reads_again_and_never_falls_back_on_incomplete_or_unavailable_results() {
    use axum::{Json, Router, routing::post};
    use fixture::entitlements::Denied;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let attempt = std::sync::Arc::new(AtomicUsize::new(0));
    let address = in_process::serve(Router::new().route(
        "/query",
        post(move |Json(query): Json<Value>| {
            let n = attempt.fetch_add(1, Ordering::SeqCst);
            async move {
                let predicate = &query["query"]["predicate"];
                assert_eq!(predicate["value"]["value"], "user-7");
                assert_eq!(predicate["operator"], "equals");
                let body = match n {
                    0 => r#"[{"rows":[{"id":"7","userId":"user-7"}]}]"#,
                    1 => r#"[{"rows":[]}]"#,
                    2 => "[{}]",
                    3 => r#"[{"rows":[{"id":7,"userId":"user-7"}]}]"#,
                    4 => {
                        r#"[{"rows":[{"id":"7","userId":"user-7"},{"id":"8","userId":"user-7"}]}]"#
                    }
                    5 => r#"[{"rows":[{"id":"7","id":"8"}]}]"#,
                    6 => r#"[{"rows":[{"id":"7"}],"errors":["private"]}]"#,
                    _ => return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "private"),
                };
                (axum::http::StatusCode::OK, body)
            }
        }),
    ))
    .await;
    let mut input = model_input(address);
    // The emergency switch bypasses reuse without bypassing authorization.
    input["supergraph"]["objects"][0]["definition"]["cacheBytes"] = json!(0);
    input["supergraph"]["objects"][0]["definition"]["maxEntriesPerUser"] = json!(1);
    let engine = state(&input).unwrap();
    for list in [json!(["7"]), json!([])] {
        let session = fixture::authorize(&engine, &headers()).await.unwrap();
        assert_eq!(
            session
                .variables
                .get(&"x-mokeql-projects".parse().unwrap())
                .unwrap()
                .as_value()
                .unwrap(),
            list
        );
    }
    for reason in [
        Denied::Missing,
        Denied::Malformed,
        Denied::TooLarge,
        Denied::Malformed,
        Denied::Malformed,
        Denied::Unavailable,
    ] {
        assert_eq!(
            fixture::authorize(&engine, &headers()).await.unwrap_err(),
            reason
        );
    }
    let (status, body) = response(engine).await;
    assert_eq!(status, 403);
    assert!(!body.to_string().contains("private"));
}

#[tokio::test]
async fn deadline_covers_a_stalled_response_body() {
    let address = in_process::serve(axum::Router::new().route(
        "/query",
        axum::routing::post(|| async {
            axum::body::Body::from_stream(futures_util::stream::pending::<
                Result<bytes::Bytes, std::io::Error>,
            >())
        }),
    ))
    .await;
    let mut input = model_input(address);
    input["supergraph"]["objects"][0]["definition"]["timeoutMs"] = json!(25);
    let engine = state(&input).unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        fixture::authorize(&engine, &headers()),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err(), fixture::entitlements::Denied::Timeout);
}

#[tokio::test]
async fn a_model_argument_binds_the_mapped_connector_argument_only() {
    use axum::{Json, Router, routing::post};
    let address = in_process::serve(Router::new().route(
        "/query",
        post(|Json(query): Json<Value>| async move {
            assert_eq!(
                query["arguments"],
                json!({"member":{"type":"literal","value":"user-7"}})
            );
            assert_eq!(query["query"]["fields"]["userId"]["column"], "member_id");
            Json(json!([{"rows":[{"id":"7","userId":"user-7"}]}]))
        }),
    ))
    .await;
    let mut input = model_input(address);
    input["supergraph"]["objects"][0]["definition"]["source"] =
        json!({"model":{"name":"default:Memberships","argument":"userId"}});
    let objects = input["subgraphs"][0]["objects"].as_array_mut().unwrap();
    let collections = objects[0]["definition"]["schema"]["schema"]["collections"]
        .as_array_mut()
        .unwrap();
    let mut collection = collections[0].clone();
    collection["name"] = json!("memberships");
    collection["arguments"] = json!({"member":{"type":{"type":"named","name":"String"}}});
    collections.push(collection);
    objects.push(json!({"kind":"Model","version":"v2","definition":{
        "name":"Memberships","objectType":"Row","arguments":[{"name":"userId","type":"String!"}],
        "source":{"dataConnectorName":"db","collection":"memberships","argumentMapping":{"userId":"member"}}
    }}));
    let engine = state(&input).unwrap();
    let session = fixture::authorize(&engine, &headers()).await.unwrap();
    assert_eq!(
        session
            .variables
            .get(&"x-mokeql-projects".parse().unwrap())
            .unwrap()
            .as_value()
            .unwrap(),
        json!(["7"])
    );
    for invalid in [
        json!({"name":"default:Notes","argument":"missing"}),
        json!({"name":"default:Missing","userIdField":"id"}),
        json!({"name":"default:Notes","userIdField":"private"}),
        json!({"name":"default:Memberships","argument":"userId","userIdField":"id"}),
    ] {
        input["supergraph"]["objects"][0]["definition"]["source"]["model"] = invalid;
        assert!(state(&input).is_err());
    }
}

/// Same release binary, one persistent HTTP connection per arm, full response
/// consumption. Rotate the first arm so drift is shared across the pairs.
#[tokio::test]
#[ignore = "on-demand paired miss measurements on boat"]
#[allow(clippy::print_stderr)]
async fn paired_source_latency() {
    use std::time::Instant;
    let address = sources::connector().await;
    let api = sources::api_server().await;
    let mut control = model_input(address);
    control.as_object_mut().unwrap().remove("supergraph");
    let large = in_process::serve(axum::Router::new().route(
        "/query",
        axum::routing::post(|| async {
            axum::Json(json!([{"rows":vec![json!({"id":"7","userId":"user-7"});1000]}]))
        }),
    ))
    .await;
    let uncached = |mut input: Value| {
        input["supergraph"]["objects"][0]["definition"]["cacheBytes"] = json!(0);
        input
    };
    let mut arms = Vec::new();
    for (name, input) in [
        ("control", control.clone()),
        ("file off", uncached(sources::file_input())),
        ("file miss", sources::file_input()),
        ("file hit", sources::file_input()),
        ("model off", uncached(model_input(address))),
        ("model miss", model_input(address)),
        ("model hit", model_input(address)),
        ("large hit", model_input(large)),
        ("api miss", graph(&sources::api_source())),
        ("api hit", graph(&sources::api_source())),
        ("control twin", control),
    ] {
        let engine = if input
            .pointer("/supergraph/objects/0/definition/source/api")
            .is_some()
        {
            sources::api_state(&input, api)
        } else {
            state(&input).unwrap()
        };
        let app = engine::get_base_routes(engine, 4096);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("infrastructure failure binding engine");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = reqwest::Client::new();
        // Three rotating markers, all warm in the JWT verifier, exceed the two
        // live markers on the grant. Misses include lookup and publication.
        let requests = (0..if name.ends_with("miss") { 3 } else { 1 })
            .map(|nonce| {
                let mut headers = headers();
                headers.insert(
                    "authorization",
                    format!("Bearer {}", fixture::token(nonce)).parse().unwrap(),
                );
                client
                    .post(format!("http://{addr}/graphql"))
                    .headers(headers)
                    .json(&json!({"query":"{ __typename }"}))
                    .build()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        arms.push((name, client, requests, Vec::new()));
    }
    for round in 0..2_100 {
        let count = arms.len();
        for offset in 0..count {
            let (_, client, request, times) = &mut arms[(round + offset) % count];
            let request = request[round % request.len()].try_clone().unwrap();
            let start = Instant::now();
            let bytes = client
                .execute(request)
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .bytes()
                .await
                .unwrap();
            let elapsed = start.elapsed().as_nanos();
            let result: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(result["data"]["__typename"].is_string());
            if round >= 100 {
                times.push(elapsed);
            }
        }
    }
    for (name, _, _, mut times) in arms {
        times.sort_unstable();
        eprintln!(
            "{name} n={} p50={} ns p99={} ns",
            times.len(),
            times[999],
            times[1979]
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn default_limits_deny_the_whole_oversized_user_and_leave_other_users_intact() {
    for rows in [
        vec![json!({"id":"7"}); 1001],
        vec![json!({"id":"a".repeat(65_536)})],
    ] {
        let input = json!({"user-7":rows, "other":[]});
        let engine = file_state(&input.to_string(), &json!({})).unwrap();
        assert_eq!(
            fixture::authorize(&engine, &headers()).await.unwrap_err(),
            fixture::entitlements::Denied::TooLarge
        );
        let other = json!({"user-7":[],"other":rows});
        let engine = file_state(&other.to_string(), &json!({})).unwrap();
        assert!(fixture::authorize(&engine, &headers()).await.is_ok());
    }
}

#[test]
fn one_issuer_per_index_and_no_auth_replacement_after_validation() {
    let config = auth();
    let input = sources::file_input().to_string();
    let resolve = |config: &Value| {
        engine::resolve_metadata(
            &input,
            &config.to_string(),
            &metadata_resolve::configuration::Configuration::default(),
        )
    };
    let (_, mut bound) = resolve(&config).unwrap();
    assert!(bound.has_entitlements());
    assert!(bound.unbound_auth_config_mut().is_none());
    let mut ambiguous = config.clone();
    let mut alternative = config["definition"]["mode"].clone();
    alternative["jwt"]["issuer"] = json!("another");
    ambiguous["definition"]["alternativeModes"] =
        json!([{"identifier":"other","config":alternative}]);
    assert!(resolve(&ambiguous).is_err());
}

#[tokio::test]
async fn concurrent_misses_and_a_warm_hit_read_the_model_once() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let address = in_process::serve(axum::Router::new().route(
        "/query",
        axum::routing::post(move || {
            count.fetch_add(1, Ordering::Relaxed);
            async { axum::Json(json!([{"rows":[{"id":"7","userId":"user-7"}]}])) }
        }),
    ))
    .await;
    let engine = state(&model_input(address)).unwrap();
    let request = headers();
    let read = || fixture::authorize(&engine, &request);
    let (a, b, c) = tokio::join!(read(), read(), read());
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    assert_eq!(first, c.unwrap());
    assert_eq!(first, read().await.unwrap());
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // A zero storage budget must still protect the source from a stampede.
    let mut graph = model_input(address);
    graph["supergraph"]["objects"][0]["definition"]["cacheBytes"] = json!(0);
    let uncached = state(&graph).unwrap();
    let read = || fixture::authorize(&uncached, &request);
    let (a, b) = tokio::join!(read(), read());
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    read().await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert!(
        metrics(&uncached)
            .await
            .contains("mokeql_entitlement_entries 0\n")
    );
}

/// Spec 02, H5. Superposing equal-rate independent Poisson processes gives
/// exponential gaps at the aggregate rate and uniform independent subjects.
/// Compare the TTL ceiling with 32 MiB at the measured one-row weight.
#[tokio::test]
#[ignore = "on-demand routing simulation, no network or fleet"]
#[allow(clippy::print_stderr)]
async fn entitlement_hit_ratio() {
    use std::collections::VecDeque;
    const USERS: usize = 500_000;
    let engine = state(&sources::file_input()).unwrap();
    fixture::authorize(&engine, &headers()).await.unwrap();
    let weight: usize = metrics(&engine)
        .await
        .lines()
        .find_map(|line| line.strip_prefix("mokeql_entitlement_bytes "))
        .unwrap()
        .parse()
        .unwrap();
    let slots = 32 * 1024 * 1024 / weight;
    eprintln!("one-row bytes={weight} slots={slots}");
    for nodes in [1, 10] {
        for ttl in [30., 60.] {
            let mut seed = 261_u64;
            let mut random = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let mut expiry = vec![0.; nodes * USERS];
            let mut resident = vec![0.; nodes * USERS];
            let mut queues = vec![VecDeque::new(); nodes];
            let (mut total, mut hits, mut bounded) = (0_u64, 0_u64, 0_u64);
            let mut time = 0.;
            let mut node = 0;
            loop {
                time -= ((f64::from(u32::try_from(random() >> 32).unwrap()) + 1.)
                    / (f64::from(u32::MAX) + 1.))
                    .ln()
                    / 50_000.;
                if time >= 360. {
                    break;
                }
                let user = node * USERS + usize::try_from(random() % USERS as u64).unwrap();
                let hit = time < expiry[user];
                if !hit {
                    expiry[user] = time + ttl;
                }
                let cached = time < resident[user];
                if !cached {
                    let queue = &mut queues[node];
                    // Equal, non-sliding TTLs keep expiry in insertion order.
                    while let Some(&oldest) = queue.front() {
                        if queue.len() < slots && resident[oldest] > time {
                            break;
                        }
                        resident[oldest] = 0.;
                        queue.pop_front();
                    }
                    resident[user] = time + ttl;
                    queue.push_back(user);
                }
                if time >= 60. {
                    total += 1;
                    hits += u64::from(hit);
                    bounded += u64::from(cached);
                }
                node = (node + 1) % nodes;
            }
            assert!(hits >= bounded && bounded > 0);
            eprintln!(
                "nodes={nodes} ttl={ttl} requests={total} ttl_hits={hits} bounded_hits={bounded}"
            );
        }
    }
}

#[tokio::test]
async fn failed_fill_denies_all_waiters_and_retries_next_time() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let address = in_process::serve(axum::Router::new().route(
        "/query",
        axum::routing::post(move || {
            let first = count.fetch_add(1, Ordering::Relaxed) == 0;
            async move {
                axum::Json(if first {
                    json!([{}])
                } else {
                    json!([{"rows":[]}])
                })
            }
        }),
    ))
    .await;
    let engine = state(&model_input(address)).unwrap();
    let request = headers();
    let read = || fixture::authorize(&engine, &request);
    let (a, b) = tokio::join!(read(), read());
    assert_eq!(a.unwrap_err(), fixture::entitlements::Denied::Missing);
    assert_eq!(b.unwrap_err(), fixture::entitlements::Denied::Missing);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    read().await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    let report = metrics(&engine).await;
    for outcome in ["denied", "success"] {
        assert!(report.contains(&format!(
            "mokeql_entitlement_fill_seconds_count{{source=\"model\",outcome=\"{outcome}\"}} 1\n"
        )));
    }
}

async fn cached_read(app: &axum::Router, path: &str, subject: &str, nonce: u8) -> String {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt as _;
    let mut req = Request::post(path)
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            1,
        ))))
        .header(
            "authorization",
            format!("Bearer {}", fixture::token_for(subject, nonce)),
        )
        .header("content-type", "application/json");
    let body = if path == "/graphql" {
        json!({"query":"{ notes { id } }"})
    } else {
        req = req
            .header("host", "localhost")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", "query_notes");
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"query_notes",
            "arguments":{"fields":["id"],"limit":5},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}}}})
    };
    let response = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 8192).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parts.status, 200, "{json}");
    assert!(
        json["errors"].is_null() && json["error"].is_null(),
        "{json}"
    );
    parts
        .headers
        .get(mokeql_brand::CACHE_HEADER)
        .unwrap_or_else(|| panic!("no cache header on {path}: {json}"))
        .to_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn equal_grants_do_not_share_results_and_rotation_cannot_revive_an_old_list() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    for path in ["/graphql", "/mcp"] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let address = in_process::serve(axum::Router::new().route(
            "/query",
            axum::routing::post(move |axum::Json(query): axum::Json<Value>| {
                let count = count.clone();
                async move {
                    if let Some(subject) = query["query"]["predicate"]["value"]["value"].as_str() {
                        let n = count.fetch_add(1, Ordering::Relaxed);
                        let id = match n {
                            0 | 1 => "shared",
                            2 => "narrow",
                            _ => "changed",
                        };
                        return axum::Json(json!([{"rows":[{"id":id,"userId":subject}]}]));
                    }
                    axum::Json(json!([{"rows":[{"id":"row"}]}]))
                }
            }),
        ))
        .await;
        let mut input = model_input(address);
        let objects = input["subgraphs"][0]["objects"].as_array_mut().unwrap();
        objects.retain(|o| {
            o["definition"]["name"] != "Articles" && o["definition"]["modelName"] != "Articles"
        });
        objects.push(json!({"kind":"CachePolicy","version":"v1","definition":{
            "target":{"model":"Notes"},"ttl":"120s","mode":"always"
        }}));
        let state = state(&input).unwrap();
        let app = engine::get_base_routes(state.clone(), 8192).merge(engine::get_mcp_route(
            state,
            &[],
            8192,
        ));
        let read = |subject, nonce| cached_read(&app, path, subject, nonce);
        // Both tokens have exactly the same role, user-id claim and grants.
        assert_eq!(read("a", 1).await, "miss");
        assert_eq!(read("a", 1).await, "hit");
        assert_eq!(read("b", 1).await, "miss");
        assert_eq!(read("b", 1).await, "hit");
        assert_eq!(read("a", 2).await, "miss");
        for nonce in [1, 2, 1, 2] {
            assert_eq!(read("a", nonce).await, "hit");
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(30)).await;
        tokio::time::resume();
        assert_eq!(read("a", 2).await, "miss");
        assert_eq!(read("a", 1).await, "hit");
        assert_eq!(calls.load(Ordering::Relaxed), 4);
    }
}

async fn metrics(state: &engine::EngineState) -> String {
    use tower::ServiceExt as _;
    let response = engine::get_base_routes(state.clone(), 4096)
        .oneshot(
            axum::http::Request::get("/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    String::from_utf8(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn eviction_is_a_miss_and_metrics_do_not_disclose_the_binding() {
    let mut input = sources::file_input();
    input["supergraph"]["objects"][0]["definition"]["cacheBytes"] = json!(2048);
    let engine = state(&input).unwrap();
    for who in ["user-7", "user-7", "other", "user-7"] {
        let mut request = headers();
        request.insert(
            "authorization",
            format!("Bearer {}", fixture::token_for(who, 1))
                .parse()
                .unwrap(),
        );
        fixture::authorize(&engine, &request).await.unwrap();
    }
    let body = metrics(&engine).await;
    let lines = body
        .lines()
        .filter(|line| line.starts_with("mokeql_entitlement_"))
        .collect::<Vec<_>>();
    for expected in [
        "entries 1",
        "hits_total 1",
        "misses_total 3",
        "evictions_total 2",
        "fills_total 3",
        "fill_seconds_count{source=\"file\",outcome=\"success\"} 3",
    ] {
        assert!(
            lines.contains(&format!("mokeql_entitlement_{expected}").as_str()),
            "{lines:?}"
        );
    }
    let bytes: usize = lines
        .iter()
        .find_map(|l| l.strip_prefix("mokeql_entitlement_bytes "))
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=2048).contains(&bytes));
    assert!(lines.iter().any(|l| {
        l.starts_with("mokeql_entitlement_fill_seconds_sum{source=\"file\",outcome=\"success\"} ")
    }));
    for private in [
        "user",
        "editor",
        "directory",
        "other",
        "memberships",
        "projects",
        "subject",
        "marker",
    ] {
        assert!(!lines.iter().any(|l| l.contains(private)), "{lines:?}");
    }
}

#[tokio::test]
async fn a_late_model_fill_cannot_repopulate_retired_metadata() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let (start, release) = (entered.clone(), resume.clone());
    let address = in_process::serve(axum::Router::new().route(
        "/query",
        axum::routing::post(move || {
            let (start, release) = (start.clone(), release.clone());
            async move {
                start.notify_one();
                release.notified().await;
                axum::Json(json!([{"rows":[{"id":"old","userId":"user-7"}]}]))
            }
        }),
    ))
    .await;
    let old = state(&model_input(address)).unwrap();
    let request = headers();
    let read = fixture::authorize(&old, &request);
    let retire = async {
        entered.notified().await;
        old.auth_config.retire_entitlements();
        resume.notify_one();
    };
    let (result, ()) = tokio::join!(read, retire);
    assert!(result.is_ok());
    assert!(
        metrics(&old)
            .await
            .contains("mokeql_entitlement_entries 0\n")
    );
    assert!(fixture::authorize(&old, &request).await.is_err());
}

#[tokio::test]
async fn webhook_reauthenticates_and_distinguishes_absence_from_a_marker() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let hook = in_process::serve(axum::Router::new().route(
        "/",
        axum::routing::get(move || {
            let i = count.fetch_add(1, Ordering::Relaxed);
            async move {
                let mut reply =
                    json!({"x-mokeql-role":"user","x-mokeql-principal":{"subject":"user-7"}});
                if i == 2 || i == 4 {
                    reply["x-mokeql-token-marker"] = json!("trusted");
                }
                axum::Json(reply)
            }
        }),
    ))
    .await;
    let config = json!({"version":"v3","definition":{"mode":{"webhook":{
        "method":"GET","principalIssuer":"directory","url":{"value":format!("http://{hook}/")}
    }}}});
    let state = engine::EngineState::from_metadata_at(
        &sources::file_input().to_string(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        &config.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
        true,
    )
    .unwrap();
    for _ in 0..5 {
        fixture::authorize(&state, &headers()).await.unwrap();
    }
    assert_eq!(calls.load(Ordering::Relaxed), 5);
    let output = metrics(&state).await;
    assert!(output.contains("mokeql_entitlement_hits_total 3\n"));
    assert!(output.contains("mokeql_entitlement_fills_total 2\n"));
}

#[path = "entitlements/api.rs"]
mod api;
