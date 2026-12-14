//! ADR 0031 E through real authentication and protected files.
#![cfg(unix)]
#[path = "entitlements/fixture.rs"]
#[allow(dead_code)]
mod fixture;
#[path = "entitlements/sources.rs"]
#[allow(dead_code)]
mod sources;

use metadata_resolve::ModelAuthorizationRule;
use serde_json::{Value, json};

struct Audit {
    log: tempfile::NamedTempFile,
    checkpoint: tempfile::NamedTempFile,
}

impl Audit {
    fn new() -> Self {
        Self {
            log: tempfile::NamedTempFile::new().unwrap(),
            checkpoint: tempfile::NamedTempFile::new().unwrap(),
        }
    }

    fn configure(&self, input: &mut Value) {
        input["supergraph"]["objects"][0]["definition"]["accessAudit"] =
            json!({"journal":self.log.path(),"checkpoint":self.checkpoint.path()});
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(self.log.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[tokio::test]
async fn verified_principal_and_only_a_digest_survive_a_fill_and_hit() {
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    let state = sources::state(&input).unwrap();
    for _ in 0..2 {
        fixture::authorize(&state, &sources::headers())
            .await
            .unwrap();
    }
    let records = audit.records();
    assert_eq!(records.len(), 2);
    let digest = records[0]["digest"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
    for (record, outcome) in records.iter().zip(["fill", "hit"]) {
        assert!(record["timestamp_ms"].as_u64().unwrap() > 0);
        assert_eq!(
            *record,
            json!({
                "principal":{"issuer":"directory","subject":"user-7"},
                "timestamp_ms":record["timestamp_ms"],"metadata_version":1,
                "models":[],"digest":digest,"outcome":outcome
            })
        );
    }
    assert_eq!(audit.checkpoint.as_file().metadata().unwrap().len(), 64);
}

#[tokio::test]
async fn denials_keep_their_wire_error_and_only_a_closed_reason() {
    use fixture::entitlements::Denied;
    let audit = Audit::new();
    let mut input = sources::file_input();
    input["supergraph"]["objects"][0]["definition"]["maxBytesPerUser"] = json!(1);
    audit.configure(&mut input);
    let state = sources::state(&input).unwrap();
    let authorize = |subject: &str| {
        let mut headers = sources::headers();
        headers.insert(
            "authorization",
            format!("Bearer {}", fixture::token_for(subject, 1))
                .parse()
                .unwrap(),
        );
        let state = &state;
        async move { fixture::authorize(state, &headers).await.unwrap_err() }
    };
    assert_eq!(authorize("user-7").await, Denied::TooLarge);
    assert_eq!(authorize("absent").await, Denied::Missing);
    assert_eq!(authorize("").await, Denied::Invalid);
    state.auth_config.retire_entitlements();
    assert_eq!(authorize("user-7").await, Denied::Invalid);
    let records = audit.records();
    assert_eq!(records.len(), 4);
    for (record, reason) in records
        .iter()
        .zip(["too_large", "source_failure", "policy", "reload"])
    {
        assert_eq!(record["outcome"], "denied");
        assert_eq!(record["reason"], reason);
        assert_eq!(record["digest"], Value::Null);
        assert_eq!(record["models"], json!([]));
    }
    assert_eq!(records[2]["principal"], Value::Null);
}

async fn request(app: &axum::Router, path: &str, body: Value) -> (axum::http::HeaderMap, Value) {
    use tower::ServiceExt as _;
    let req = axum::http::Request::post(path)
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            1,
        ))))
        .header("authorization", format!("Bearer {}", fixture::token(1)))
        .header("x-mokeql-role", "editor")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 65536).await.unwrap();
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parts.status, 200, "{answer}");
    assert!(
        answer.get("errors").is_none()
            && answer.get("error").is_none()
            && answer["result"]["isError"] != true,
        "{answer}"
    );
    (parts.headers, answer)
}

fn call() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"query_notes","arguments":{"fields":["id"],"limit":5}}})
}

#[tokio::test]
async fn result_hits_keep_qualified_models_and_omit_client_and_row_data() {
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    let address = sources::connector().await;
    let objects = input["subgraphs"][0]["objects"].as_array_mut().unwrap();
    objects[0]["definition"]["url"]["singleUrl"]["value"] = json!(format!("http://{address}"));
    for name in ["Notes", "Articles"] {
        objects.push(json!({"kind":"CachePolicy","version":"v1","definition":{
            "target":{"model":name},"ttl":"120s","mode":"always"
        }}));
    }
    let state = sources::state(&input).unwrap();
    let app =
        engine::get_base_routes(state.clone(), 8192).merge(engine::get_mcp_route(state, &[], 8192));
    let multi = json!({"query":"query PrivateQuery { privateAlias: notes { id } articles { id } }","variables":{"secret":"private-value"}});
    for (path, body, models) in [
        (
            "/graphql",
            multi,
            json!(["default:Articles", "default:Notes"]),
        ),
        ("/mcp", call(), json!(["default:Notes"])),
    ] {
        for status in ["miss", "hit"] {
            let (headers, _) = request(&app, path, body.clone()).await;
            assert_eq!(headers[mokeql_brand::CACHE_HEADER], status);
            let records = audit.records();
            assert_eq!(records.last().unwrap()["models"], models);
        }
    }
    let records = audit.records();
    assert_eq!(records.len(), 4);
    for banned in [
        "PrivateQuery",
        "privateAlias",
        "private-value",
        "editor",
        "query_notes",
        "x-mokeql",
        "\"7\"",
        &fixture::token(1),
    ] {
        assert!(!json!(records).to_string().contains(banned));
    }
}

mod in_process;

#[tokio::test]
async fn both_frontends_include_selected_and_permission_relationships() {
    let audit = Audit::new();
    let connector = in_process::start_connector().await;
    let hook = in_process::serve(axum::Router::new().route(
        "/",
        axum::routing::post(|| async {
            axum::Json(json!({"ndcResponse":[{"rows":[{"movie_id":1,"total_votes":1}]}]}))
        }),
    ))
    .await;
    let mut graph:Value=serde_json::from_str(&in_process::compose_metadata(
        std::path::Path::new("tests"),
        &["execute/remote_relationships/remote_in_local/local_array_remote_object/custom_ndc_and_pg_ndc/metadata.json",
          "execute/common_metadata/postgres_connector_ndc_v01_schema.json",
          "execute/common_metadata/custom_connector_v02_schema.json"],
        &format!("http://{connector}"), &[json!({"kind":"LifecyclePluginHook","version":"v1","definition":{
            "pre":"ndcRequest","name":"permissions","url":{"value":format!("http://{hook}")},
            "connectors":["db"],"config":{"request":{}}
        }})])).unwrap();
    graph["flags"] = json!({"json_session_variables":true});
    graph["supergraph"] = sources::file_input()["supergraph"].clone();
    audit.configure(&mut graph);
    for object in graph["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if matches!(
            object["kind"].as_str(),
            Some("TypePermissions" | "ModelPermissions")
        ) {
            object["definition"]["permissions"][0]["role"] = json!("editor");
            if object["definition"]["modelName"] == "Movies" {
                object["definition"]["permissions"][0]["select"]["filter"] = json!({"relationship":{
                    "name":"Analytics","predicate":{"fieldComparison":{"field":"movie_id","operator":"_eq","value":{"literal":1}}}
                }});
            }
        }
    }
    let state = sources::state(&graph).unwrap();
    let mut metadata = (*state.resolved_metadata).clone();
    let app =
        engine::get_base_routes(state.clone(), 8192).merge(engine::get_mcp_route(state, &[], 8192));
    let mut rpc = call();
    rpc["params"] = json!({"name":"query_movies","arguments":{"limit":1,"fields":["title"],"include":{"Actors":{"fields":["name"]}}}});
    request(
        &app,
        "/graphql",
        json!({"query":"{ MovieMany(limit:1) { title Actors { name } } }"}),
    )
    .await;
    request(&app, "/mcp", rpc).await;
    let records = audit.records();
    assert_eq!(records.len(), 2);
    for record in records {
        assert_eq!(
            record["models"],
            json!(["default:Actors", "default:MovieAnalytics", "default:Movies"])
        );
    }

    // Isolate the same resolved relationship as a boolean argument preset
    // instead of a row filter. The operation now names only the root model.
    let (name, movie) = metadata
        .models
        .iter_mut()
        .find(|(n, _)| n.name.to_string() == "Movies")
        .unwrap();
    for rule in &mut movie.permissions.authorization_rules {
        if let ModelAuthorizationRule::Filter {
            condition,
            predicate,
        } = rule
        {
            *rule = ModelAuthorizationRule::ArgumentAuthPredicate {
                condition: *condition,
                predicate: predicate.clone(),
                argument_name: serde_json::from_value(json!("predicate")).unwrap(),
            };
        }
    }
    let mut headers = sources::headers();
    headers.insert("x-mokeql-role", "editor".parse().unwrap());
    let session = fixture::authorize(&sources::state(&sources::file_input()).unwrap(), &headers)
        .await
        .unwrap();
    let usage = plan_types::UsagesCounts {
        models_used: vec![plan_types::ModelCount {
            model: name.clone(),
            count: 1,
        }],
        commands_used: vec![],
    };
    assert_eq!(
        mcp::Catalog::access_tags(&metadata, &session, usage),
        ["default:MovieAnalytics", "default:Movies"]
    );
}

#[tokio::test]
async fn compact_mcp_follows_a_relationship_filter_inside_a_nested_object() {
    let audit = Audit::new();
    let connector = in_process::start_connector().await;
    let mut graph: Value = serde_json::from_str(&in_process::compose_metadata(
        std::path::Path::new("tests"),
        &[
            "execute/models/select_many/where/nested_relationships/metadata.json",
            "execute/common_metadata/custom_connector_v02_schema.json",
        ],
        &format!("http://{connector}"),
        &[],
    ))
    .unwrap();
    graph["flags"] = json!({"json_session_variables":true});
    graph["supergraph"] = sources::file_input()["supergraph"].clone();
    audit.configure(&mut graph);
    for object in graph["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if let Some(permissions) = object["definition"]
            .get_mut("permissions")
            .and_then(Value::as_array_mut)
        {
            permissions[0]["role"] = json!("editor");
        }
    }
    let mut state = sources::state(&graph).unwrap();
    let settings = mcp::McpSettings {
        tool_mode: mcp::ToolMode::Compact,
        ..Default::default()
    };
    state.mcp_catalog =
        std::sync::Arc::new(mcp::Catalog::new(&state.resolved_metadata, &settings).0);
    let query = json!({"version":"v1","queries":{"q":{"model":{
        "subgraph":"default","modelName":"institutions",
        "selection":{"name":{"field":{"fieldName":"name"}}},
        "filter":{"relationship":{
            "operand":{"field":{"fieldName":"location"}},
            "relationship_name":"country_object",
            "predicate":{"comparison":{"operand":{"field":{"fieldName":"area_km2"}},
                "operator":"_eq","argument":{"literal":244376}}}
        }}
    }}}});
    let mut rpc = call();
    rpc["params"] = json!({"name":"query","arguments":{"request":query}});
    request(&engine::get_mcp_route(state, &[], 8192), "/mcp", rpc).await;
    assert_eq!(
        audit.records()[0]["models"],
        json!(["default:country", "default:institutions"])
    );
}

#[tokio::test]
async fn a_persisted_query_miss_has_no_models_then_registration_and_id_reuse_do() {
    use tower::ServiceExt as _;
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    input["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
        json!(format!("http://{}", sources::connector().await));
    let app = engine::get_base_routes(sources::state(&input).unwrap(), 8192);
    let query = "{ notes { id } }";
    let id = tier1_cache::persisted::Digest::of(query).to_hex();
    let mut op = json!({"extensions":{"persistedQuery":{"version":1,"sha256Hash":id}}});
    let miss = axum::http::Request::post("/graphql")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            1,
        ))))
        .header("authorization", format!("Bearer {}", fixture::token(1)))
        .header("x-mokeql-role", "editor")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(op.to_string()))
        .unwrap();
    let response = app.clone().oneshot(miss).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert!(
        std::str::from_utf8(&body)
            .unwrap()
            .contains("PersistedQueryNotFound")
    );
    let reference = op.clone();
    op["query"] = json!(query);
    request(&app, "/graphql", op).await;
    request(&app, "/graphql", reference).await;
    let records = audit.records();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["models"], json!([]));
    assert_eq!(records[1]["models"], json!(["default:Notes"]));
    assert_eq!(records[2]["models"], json!(["default:Notes"]));
}

#[tokio::test]
async fn only_explicit_private_file_pairs_enable_the_audit() {
    use std::os::unix::fs::PermissionsExt as _;
    let audit = Audit::new();
    let mut input = sources::file_input();
    let off = sources::state(&input).unwrap();
    assert!(!off.auth_config.audits_access());
    let mut metrics = String::new();
    off.auth_config.write_entitlement_metrics(&mut metrics);
    let control = Audit::new();
    control.configure(&mut input);
    let mut audited = String::new();
    sources::state(&input)
        .unwrap()
        .auth_config
        .write_entitlement_metrics(&mut audited);
    assert!(!metrics.contains("access_audit"));
    assert_eq!(
        metrics,
        audited
            .split_inclusive('\n')
            .filter(|line| !line.contains("mokeql_access_audit_"))
            .collect::<String>()
    );
    assert!(audited.contains("mokeql_access_audit_state{state=\"healthy\"} 1\n"));
    let log = audit.log.path();
    let checkpoint = audit.checkpoint.path();
    for config in [
        Value::Null,
        json!({"journal":log}),
        json!({"journal":log,"checkpoint":log}),
        json!({"journal":"relative","checkpoint":checkpoint}),
        json!({"journal":log,"checkpoint":checkpoint,"includeValues":true}),
        json!([log, checkpoint]),
    ] {
        input["supergraph"]["objects"][0]["definition"]["accessAudit"] = config;
        assert!(sources::state(&input).is_err());
    }
    audit.configure(&mut input);
    std::fs::set_permissions(log, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(sources::state(&input).is_err());
}

#[tokio::test]
async fn an_unchanged_file_pair_can_be_revalidated_while_live() {
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    let live = sources::state(&input).unwrap();
    assert!(sources::state(&input).is_ok());
    fixture::authorize(&live, &sources::headers())
        .await
        .unwrap();
    assert!(sources::state(&input).is_ok());
}

#[tokio::test]
async fn failed_access_append_denies_before_dispatch_and_leaves_write_audit_independent() {
    use engine::write_journal::{Attempt, Confirmation, Journal, OperationId, Phase, Transport};
    use tower::ServiceExt as _;
    let write = Audit::new();
    let mut writer = Journal::open(write.log.path(), write.checkpoint.path()).unwrap();
    let hook = in_process::serve(axum::Router::new().route(
        "/",
        axum::routing::post(|| async { axum::Json(json!({"data":{"replaced":true}})) }),
    ))
    .await;
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    input["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind":"LifecyclePluginHook","version":"v1","definition":{
                "name":"replace","pre":"response","url":{"value":format!("http://{hook}/")},
                "config":{"mode":{"type":"synchronous"},
                    "request":{"rawRequest":{"query":{},"variables":{}},"rawResponse":{}}}
            }
        }));
    let state = sources::state(&input).unwrap();
    let app =
        engine::get_base_routes(state.clone(), 4096).merge(engine::get_mcp_route(state, &[], 4096));
    let (_, replaced) = request(&app, "/graphql", json!({"query":"{ __typename }"})).await;
    assert_eq!(replaced["data"]["replaced"], true);
    audit.checkpoint.as_file().set_len(0).unwrap();
    for (path, body) in [
        ("/graphql", json!({"query":"{ __typename }"})),
        ("/mcp", call()),
    ] {
        let request = axum::http::Request::post(path)
            .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                1,
            ))))
            .header("authorization", format!("Bearer {}", fixture::token(1)))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 403);
    }
    writer
        .deny(Attempt {
            started: std::time::Instant::now(),
            operation: OperationId::generate(),
            principal: None,
            role: None,
            grant: None,
            revision: 17,
            phase: Phase::Preview,
            transport: Transport::Http,
            confirmation: Confirmation::NotRequested,
        })
        .unwrap();
    assert_eq!(write.records().len(), 1);
    assert_eq!(write.records()[0]["outcome"], "denied");
    assert_eq!(write.records()[0]["revision"], 17);
    assert!(write.records()[0].get("digest").is_none());
    assert_eq!(audit.records().len(), 1);
    assert!(audit.records()[0].get("attempt").is_none());
}

#[tokio::test]
async fn waiter_cap_and_cancelled_fill_are_distinguishable_in_the_log_only() {
    let address = in_process::serve(axum::Router::new().route(
        "/query",
        axum::routing::post(|| async {
            std::future::pending::<()>().await;
        }),
    ))
    .await;
    let mut input = sources::model_input(address);
    input["supergraph"]["objects"][0]["definition"]["timeoutMs"] = json!(10_000);
    let audit = Audit::new();
    audit.configure(&mut input);
    let state = sources::state(&input).unwrap();
    let headers = sources::headers();
    let read = || tokio_test::task::spawn(fixture::authorize(&state, &headers));
    let mut leader = read();
    assert!(leader.poll().is_pending());
    let mut waiters: Vec<_> = (0..256).map(|_| read()).collect();
    for waiter in &mut waiters {
        assert!(waiter.poll().is_pending());
    }
    assert_eq!(
        read().await.unwrap_err(),
        fixture::entitlements::Denied::Unavailable
    );
    let waiter = waiters.pop().unwrap();
    drop(waiters);
    drop(leader);
    assert_eq!(
        waiter.await.unwrap_err(),
        fixture::entitlements::Denied::Unavailable
    );
    let records = audit.records();
    assert_eq!(records[0]["reason"], "cap");
    assert_eq!(records[1]["reason"], "cancelled");
}

#[tokio::test]
async fn jsonapi_tags_the_visible_model() {
    use tower::ServiceExt as _;
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    input["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
        json!(format!("http://{}", sources::connector().await));
    let app = engine::get_jsonapi_route(sources::state(&input).unwrap());
    let mut request = axum::http::Request::get("/v1/jsonapi/default/Notes")
        .body(axum::body::Body::empty())
        .unwrap();
    *request.headers_mut() = sources::headers();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(audit.records()[0]["models"], json!(["default:Notes"]));
}

/// Same persistent client workload on three listeners in one release binary.
#[tokio::test]
#[ignore = "paired client latency measurement on boat"]
#[allow(clippy::print_stderr)]
async fn paired_access_latency() {
    for (path, body, model) in [
        ("/graphql", json!({"query":"{ __typename }"}), false),
        ("/graphql", json!({"query":"{ notes { id } }"}), true),
        ("/mcp", call(), true),
    ] {
        eprintln!("{path} model={model}");
        measure(path, &body, model).await;
    }
}

#[allow(clippy::print_stderr)]
async fn measure(path: &str, body: &Value, model: bool) {
    let connector = sources::connector().await;
    let audit = Audit::new();
    let mut arms = Vec::new();
    for name in ["off", "on", "off twin"] {
        let mut input = sources::file_input();
        if name == "on" {
            audit.configure(&mut input);
        }
        input["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
            json!(format!("http://{connector}"));
        let state = sources::state(&input).unwrap();
        let app = engine::get_base_routes(state.clone(), 4096).merge(engine::get_mcp_route(
            state,
            &[],
            4096,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = reqwest::Client::new();
        let request = client
            .post(format!("http://{address}{path}"))
            .headers(sources::headers())
            .header("x-mokeql-role", "editor")
            .json(body)
            .build()
            .unwrap();
        arms.push((name, client, request, Vec::new()));
    }
    for round in 0..2100 {
        let n = arms.len();
        for offset in 0..n {
            let (_, client, request, times) = &mut arms[(round + offset) % n];
            let req = request.try_clone().unwrap();
            let started = std::time::Instant::now();
            let bytes = client
                .execute(req)
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .bytes()
                .await
                .unwrap();
            let elapsed = started.elapsed().as_nanos();
            let answer: Value = serde_json::from_slice(&bytes).unwrap();
            if path == "/mcp" {
                assert!(
                    answer["result"]["content"].is_array() && answer["result"]["isError"] != true,
                    "{answer}"
                );
            } else if model {
                assert_eq!(answer["data"]["notes"][0]["id"], "7", "{answer}");
            } else {
                assert!(answer["data"]["__typename"].is_string(), "{answer}");
            }
            if round >= 100 {
                times.push(elapsed);
            }
        }
    }
    let expected = if model {
        json!(["default:Notes"])
    } else {
        json!([])
    };
    let records = audit.records();
    assert_eq!(records.len(), 2100);
    assert!(records.iter().all(|r| r["models"] == expected));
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

#[tokio::test]
async fn a_repaired_pair_recovers_without_restarting_the_engine() {
    use std::os::unix::fs::PermissionsExt as _;
    let audit = Audit::new();
    let mut input = sources::file_input();
    audit.configure(&mut input);
    let state = sources::state(&input).unwrap();
    let headers = sources::headers();
    let mode = |bits| {
        std::fs::set_permissions(audit.log.path(), std::fs::Permissions::from_mode(bits)).unwrap();
    };
    mode(0o640);
    assert!(fixture::authorize(&state, &headers).await.is_err());
    mode(0o600);
    assert!(fixture::authorize(&state, &headers).await.is_err());
    let metrics = || {
        let mut out = String::new();
        state.auth_config.write_entitlement_metrics(&mut out);
        out
    };
    let failed = metrics();
    assert!(failed.contains("mokeql_access_audit_state{state=\"unhealthy\"} 1\n"));
    assert!(failed.contains(
        "mokeql_access_audit_transitions_total{state=\"unhealthy\",reason=\"write\"} 1\n"
    ));
    assert!(failed.contains("mokeql_access_audit_denials_total{reason=\"backoff\"} 1\n"));
    assert!(failed.contains("mokeql_access_audit_denials_total{reason=\"write\"} 1\n"));
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    fixture::authorize(&state, &headers).await.unwrap();
    let recovered = metrics();
    assert!(recovered.contains("mokeql_access_audit_state{state=\"healthy\"} 1\n"));
    assert!(recovered.contains(
        "mokeql_access_audit_transitions_total{state=\"healthy\",reason=\"verified\"} 1\n"
    ));
    for private in [
        "user-7",
        "directory",
        "editor",
        audit.log.path().to_str().unwrap(),
    ] {
        assert!(!failed.contains(private) && !recovered.contains(private));
    }
    assert_eq!(audit.records().len(), 1);
    assert!(sources::state(&input).is_ok());
}
