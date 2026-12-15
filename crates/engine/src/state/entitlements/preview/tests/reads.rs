use super::*;

fn graph(compact: bool) -> Value {
    let mut graph: Value = serde_json::from_str(include_str!(
        "../../../../../tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    graph["flags"] = json!({"json_session_variables":true,"require_jwt_audience_validation_if_aud_claim_present":true});
    let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
    for (i, role) in ["reviewer", "analyst"].into_iter().enumerate() {
        for index in [5, 6] {
            objects[index]["definition"]["permissions"][i]["role"] = json!(role);
        }
    }
    objects[7]["definition"]["permissions"][0]["role"] = json!("reviewer");
    let mut private = objects[4].clone();
    private["definition"]["name"] = json!("Reports");
    private["definition"]["graphql"]["selectMany"]["queryRootField"] = json!("reports");
    objects.push(private);
    let mut permission = objects[7].clone();
    permission["definition"]["modelName"] = json!("Reports");
    permission["definition"]["permissions"][0]["role"] = json!("analyst");
    objects.push(permission);
    graph["supergraph"] = json!({"objects":[{"kind":"McpConfig","version":"v1",
        "definition":{"compactThreshold":if compact {0} else {25}}}]});
    graph
}

async fn published(graph: Value) -> (Fixture, crate::EngineState) {
    enroll(graph, [3; 32]).await
}

async fn enroll(graph: Value, fingerprint: [u8; 32]) -> (Fixture, crate::EngineState) {
    let (generation, state, dir, files) = load_release(graph);
    (
        Fixture::serve(fingerprint, generation, dir, files).await,
        state,
    )
}

fn stage_release(dir: &std::path::Path, mut graph: Value, audit: Option<Value>) -> String {
    let mut provider = json!({
        "kind":"EntitlementProvider","version":"v1","definition":{
        "name":"directory","key":"principal.userId","source":{"file":{"path":"members"}},
        "mapping":[{"field":"id","type":"String","collect":true,"sessionVariable":"x-mokeql-projects"}]
    }});
    if let Some(audit) = audit {
        provider["definition"]["accessAudit"] = audit;
    }
    graph["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push(provider);
    let members = br#"{"operator":[{"id":"7"},{"id":"9"}],"reader":[{"id":"9"},{"id":"12"}]}"#;
    fs::write(dir.join("members"), members).unwrap();
    let input = graph.to_string();
    fs::write(dir.join("graph.json"), &input).unwrap();
    let mut hash = Sha256::new();
    for part in [
        b"graph.json".as_slice(),
        input.as_bytes(),
        b"members",
        members,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    fs::write(dir.join("release"), format!("{:x}", hash.finalize())).unwrap();
    input
}

fn load_release(
    graph: Value,
) -> (
    Generation,
    crate::EngineState,
    tempfile::TempDir,
    [NamedTempFile; 4],
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.json");
    let pin = dir.path().join("release");
    let [access, checks, preview, checkpoint] =
        std::array::from_fn(|_| NamedTempFile::new().unwrap());
    let audit = json!({"journal":access.path(),"checkpoint":checks.path()});
    let input = stage_release(dir.path(), graph, Some(audit));
    let mut slot = None;
    let state = crate::EngineState::from_metadata_at(
        &input,
        crate::release::Publication::new(&path, Some(&pin)).capture(&mut slot),
        &policy().to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Censor,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
        true,
    )
    .unwrap();
    let mut generation = slot.unwrap();
    generation.attach(&state);
    (
        generation,
        state,
        dir,
        [access, checks, preview, checkpoint],
    )
}

#[tokio::test]
async fn changing_the_release_cannot_reuse_the_old_connector_approval() {
    let (f, _) = published(graph(false)).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (replacement, _state, _dir, _files) =
        load_release(rows(false, listener.local_addr().unwrap()));
    f.gateway.retire();
    f.gateway.publish(replacement).unwrap();
    let body = json!({"target":"reader","query":"{notes {id}}"});
    assert_eq!(request(&f, "/graphql", body, "2026-07-28").await.0, 403);
    assert_eq!(lines(&f.preview).last().unwrap()["outcome"], "denied");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn saturated_connector_refuses_preview_without_sending() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (f, _) = published(rows(false, addr)).await;
    let url = reqwest::Url::parse(&format!("http://{addr}")).unwrap();
    let _busy = (0..engine_types::ConnectorLimits::DEFAULT.max_concurrency)
        .map(|_| execute::ndc::try_preview_permit(&url).unwrap())
        .collect::<Vec<_>>();
    let body = json!({"target":"reader","query":"{notes {id}}"});
    assert_eq!(request(&f, "/graphql", body, "2026-07-28").await.0, 403);
    assert_eq!(lines(&f.preview).last().unwrap()["outcome"], "denied");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

async fn request(f: &Fixture, path: &str, body: Value, version: &str) -> (StatusCode, Value) {
    let mut req = post_request(path, "reader").map(|_| axum::body::Body::from(body.to_string()));
    req.headers_mut()
        .insert("mcp-protocol-version", version.parse().unwrap());
    if path == "/mcp" {
        req.headers_mut()
            .insert("mcp-method", "tools/list".parse().unwrap());
    }
    let response = f.gateway.handle([3; 32], req, gateway::plan).await;
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert!(!response.headers().contains_key("etag"));
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), gateway::MAX_BYTES)
        .await
        .unwrap();
    if status != StatusCode::OK {
        assert!(bytes.is_empty());
        return (status, Value::Null);
    }
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn discovery_only_lists_identical_read_definitions_in_both_eras_and_modes() {
    for compact in [false, true] {
        let (f, _) = published(graph(compact)).await;
        for version in ["2025-11-25", "2026-07-28"] {
            let (status, body) = request(
                &f,
                "/mcp",
                json!({"target":"reader","method":"tools/list"}),
                version,
            )
            .await;
            assert_eq!(status, 200);
            let tools = body["tools"].as_array().unwrap();
            let names = tools
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect::<Vec<_>>();
            if compact {
                assert!(names.contains(&"list_models"));
                assert!(!names.contains(&"describe_model"));
            } else {
                assert_eq!(names, ["query_notes"]);
            }
            assert_eq!(body.get("resultType").is_some(), version == "2026-07-28");
            for hidden in ["Articles", "Reports", "query_articles", "query_reports"] {
                assert!(!body.to_string().contains(hidden));
            }
            let records = lines(&f.preview);
            let last = records.last().unwrap();
            assert_eq!(last["models"], json!([]));
            assert_eq!(last["outcome"], "success");
        }
    }
}

fn rows(compact: bool, address: std::net::SocketAddr) -> Value {
    let mut graph = graph(compact);
    let objects = &mut graph["subgraphs"][0]["objects"];
    let db = &mut objects[0]["definition"];
    db["url"]["singleUrl"]["value"] = json!(format!("http://{address}"));
    db["schema"]["schema"]["scalar_types"]["String"]["comparison_operators"]["_in"] =
        json!({"type":"in"});
    for (i, name) in ["operatorOnly", "targetOnly"].into_iter().enumerate() {
        let fields =
            &mut objects[0]["definition"]["schema"]["schema"]["object_types"]["row"]["fields"];
        fields[name] = fields["id"].clone();
        let row = &mut objects[2]["definition"];
        row["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":name,"type":"String!"}));
        row["dataConnectorTypeMapping"][0]["fieldMapping"][name] = json!({"column":{"name":name}});
        objects[5]["definition"]["permissions"][i]["output"]["allowedFields"] = json!(["id", name]);
        objects[6]["definition"]["permissions"][i]["select"]["filter"] = json!({"fieldComparison":{
            "field":"id","operator":"_in","value":{"sessionVariable":"x-mokeql-projects"}}});
    }
    graph
}

#[tokio::test]
async fn only_shared_rows_and_fields_reach_the_connector_in_either_mode_or_era() {
    for compact in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (f, _) = published(rows(compact, listener.local_addr().unwrap())).await;
        let log = f.preview.path().to_owned();
        let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/query",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                    let log = log.clone();
                    let send = send.clone();
                    async move {
                        assert!(!headers.contains_key("authorization"));
                        assert!(
                            fs::read_to_string(log)
                                .unwrap()
                                .lines()
                                .last()
                                .unwrap()
                                .contains("\"phase\":\"models\"")
                        );
                        let query = &body["query"];
                        assert_eq!(query["limit"], 25);
                        let terms = query["predicate"]["expressions"].as_array().unwrap();
                        assert_eq!(query["predicate"]["type"], "and");
                        assert_eq!(terms.len(), 2);
                        assert_eq!(terms[0]["value"]["value"], json!(["7", "9"]));
                        assert_eq!(terms[1]["value"]["value"], json!(["9", "12"]));
                        assert_eq!(query["fields"].as_object().unwrap().len(), 1);
                        assert_eq!(query["fields"]["id"]["column"], "id");
                        send.send(()).unwrap();
                        Json(json!([{"rows":[{"id":"9"}]}]))
                    }
                },
            ),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for version in ["2025-11-25", "2026-07-28"] {
            let (status, body) = request(
                &f,
                "/graphql",
                json!({"target":"reader","query":"query { notes { id } }"}),
                version,
            )
            .await;
            assert_eq!(status, 200);
            assert_eq!(body, json!({"data":{"notes":[{"id":"9"}]}}));
            received.try_recv().unwrap();
            let audit = lines(&f.preview);
            let last = audit.last().unwrap();
            assert_eq!(last["models"], json!(["default:Notes"]));
            assert_eq!(last["outcome"], "success");
            for query in [
                "{notes {id operatorOnly}}",
                "{notes {id targetOnly}}",
                "{articles {id}}",
                "{reports {id}}",
            ] {
                assert_eq!(
                    request(
                        &f,
                        "/graphql",
                        json!({"target":"reader","query":query}),
                        version
                    )
                    .await
                    .0,
                    403
                );
            }
            assert!(received.try_recv().is_err());
        }
    }
}

#[tokio::test]
async fn preview_command_uses_mtls_and_only_prints_the_label_and_result() {
    use clap::Parser as _;
    use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject as _};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    transport_tests::pki(dir);
    let leaf = CertificateDer::from_pem_file(dir.join("valid.pem")).unwrap();
    let (f, _) = enroll(graph(false), Sha256::digest(leaf.as_ref()).into()).await;
    let tls = transport::Tls {
        chain: dir.join("server.pem"),
        key: dir.join("server.key"),
        client_ca: dir.join("root.pem"),
        crl: dir.join("crl.pem"),
    };
    let server = transport::Listener::bind("127.0.0.1:0".parse().unwrap(), &tls).unwrap();
    let url = format!("https://{}/mcp", server.address());
    let task = tokio::spawn(server.serve(std::sync::Arc::new(f.gateway)));
    let token = bearer("mokeql:preview mokeql:read", &json!(RESOURCE));
    fs::write(dir.join("bearer"), &token).unwrap();
    fs::write(
        dir.join("identity"),
        [
            fs::read(dir.join("valid.pem")).unwrap(),
            fs::read(dir.join("valid.key")).unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    fs::write(
        dir.join("request"),
        r#"{"target":"reader","method":"tools/list"}"#,
    )
    .unwrap();
    let args = crate::preview::Args::try_parse_from([
        "preview",
        "--endpoint",
        &url,
        "--ca",
        dir.join("root.pem").to_str().unwrap(),
        "--identity",
        dir.join("identity").to_str().unwrap(),
        "--token-file",
        dir.join("bearer").to_str().unwrap(),
        "--request",
        dir.join("request").to_str().unwrap(),
    ])
    .unwrap();
    let output = args.run().await.unwrap();
    assert!(output.starts_with("Preview, intersection of operator and target\n"));
    assert!(output.contains("query_notes"));
    for hidden in [&token, "PRIVATE KEY", "reader", "reviewer", "analyst"] {
        assert!(!output.contains(hidden));
    }
    fs::write(dir.join("bearer"), "rejected-token").unwrap();
    assert_eq!(
        args.run().await.unwrap_err(),
        "preview unavailable or denied"
    );
    task.abort();
}

#[tokio::test]
async fn preview_bypasses_warm_public_results_and_never_populates_them() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tower::ServiceExt as _;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = rows(false, listener.local_addr().unwrap());
    let objects = input["subgraphs"][0]["objects"].as_array_mut().unwrap();
    objects.retain(|o| {
        !matches!(
            o["definition"]["name"]
                .as_str()
                .or(o["definition"]["modelName"].as_str()),
            Some("Articles" | "Reports")
        )
    });
    objects.push(json!({"kind":"CachePolicy","version":"v1","definition":{"target":{"model":"Notes"},"ttl":"120s","mode":"always"}}));
    let (f, state) = published(input).await;
    let app = Router::new().route(
        "/query",
        post(move || {
            let n = count.fetch_add(1, Ordering::Relaxed);
            async move { Json(json!([{"rows":[{"id":n.to_string()}]}])) }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = crate::get_base_routes(state.clone(), 8192);
    let query = "{ notes { id } }";
    let ordinary = |subject: &str, role: &str| {
        let app = public.clone();
        let claims = json!({"iss":"issuer","sub":subject,"aud":PUBLIC,"exp":4_102_444_800_u64,
            "claims":{"x-mokeql-user-id":format!("trusted-{subject}"),"x-mokeql-allowed-roles":[role],"x-mokeql-default-role":role}});
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(b"synthetic-signing-material"),
        )
        .unwrap();
        async move {
            let req = HttpRequest::post("/graphql")
                .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    1,
                ))))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(json!({"query":query}).to_string()))
                .unwrap();
            let response = app.oneshot(req).await.unwrap();
            let cache = response.headers()[mokeql_brand::CACHE_HEADER]
                .to_str()
                .unwrap()
                .to_owned();
            let bytes = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            (cache, value["data"]["notes"][0]["id"].clone())
        }
    };
    assert_eq!(
        ordinary("operator", "reviewer").await,
        ("miss".into(), json!("0"))
    );
    assert_eq!(
        ordinary("operator", "reviewer").await,
        ("hit".into(), json!("0"))
    );
    let metrics = || {
        let mut out = String::new();
        state.auth_config.write_entitlement_metrics(&mut out);
        out
    };
    let before = metrics();
    for expected in ["1", "2"] {
        let (_, result) = request(
            &f,
            "/graphql",
            json!({"query":query,"target":"reader"}),
            "2026-07-28",
        )
        .await;
        assert_eq!(result["data"]["notes"][0]["id"], expected);
    }
    assert_eq!(before, metrics());
    assert_eq!(
        ordinary("reader", "analyst").await,
        ("miss".into(), json!("3"))
    );
    assert_eq!(
        ordinary("operator", "reviewer").await,
        ("hit".into(), json!("0"))
    );
    assert_eq!(
        ordinary("reader", "analyst").await,
        ("hit".into(), json!("3"))
    );
    assert_eq!(calls.load(Ordering::Relaxed), 4);
}

#[tokio::test]
async fn no_commands_aliases_fragments_or_calls_reach_dispatch() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = rows(false, listener.local_addr().unwrap());
    let objects = input["subgraphs"][0]["objects"].as_array_mut().unwrap();
    for (name, kind, root) in [
        ("effect", "function", "Query"),
        ("change", "procedure", "Mutation"),
    ] {
        objects[0]["definition"]["schema"]["schema"][format!("{kind}s")] = json!([{
            "name":name,"arguments":{},"result_type":{"type":"named","name":"row"}
        }]);
        objects.push(json!({"kind":"Command","version":"v1","definition":{
            "name":name,"outputType":"Row!","arguments":[],"source":{"dataConnectorName":"db",
            "dataConnectorCommand":{(kind):name},"argumentMapping":{}},
            "graphql":{"rootFieldName":name,"rootFieldKind":root}
        }}));
        objects.push(json!({"kind":"CommandPermissions","version":"v1","definition":{"commandName":name,
            "permissions":[{"role":"reviewer","allowExecution":true},{"role":"analyst","allowExecution":true}]}}));
    }
    let (f, _) = published(input).await;
    let version = "2026-07-28";
    let (status, tools) = request(
        &f,
        "/mcp",
        json!({"target":"reader","method":"tools/list"}),
        version,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        tools["tools"],
        json!([]),
        "the function and both differing field enums are omitted"
    );
    for query in [
        "mutation { change {id} }",
        "subscription { notes {id} }",
        "query { effect {id} }",
        "{notes: effect {id}}",
        "{change: notes {id}}",
        "{notes {id related {id}}}",
        "query Q { notes {id} } mutation M { change {id} }",
        "query { ...X } fragment X on Query { effect {id} }",
        "{ notes { id } effect {id} }",
    ] {
        assert_eq!(
            request(
                &f,
                "/graphql",
                json!({"target":"reader","query":query}),
                version
            )
            .await
            .0,
            403
        );
    }
    for body in [
        json!({"target":"reader","method":"tools/call","params":{"name":"change","dryRun":true}}),
        json!({"target":"reader","method":"tools/call"}),
        json!({"target":"reader","method":"resources/read"}),
        json!([{"target":"reader","method":"tools/list"}]),
    ] {
        assert_eq!(request(&f, "/mcp", body, version).await.0, 403);
    }
    let audit = lines(&f.preview);
    assert_eq!(audit.iter().filter(|r| r["phase"] == "models").count(), 1);
    assert_eq!(
        audit
            .iter()
            .filter(|r| r["outcome"] == "denied" && r["phase"] == "outcome")
            .count(),
        9
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stale_verification_state_cannot_authorize_a_preview() {
    use super::super::super::authn;
    let mut config = authn::parse_auth_config(&policy().to_string()).unwrap();
    let authn::AuthConfig::V4(v4) = &mut config else {
        unreachable!()
    };
    let authn::AuthModeConfigV3::Jwt(jwt) = &mut v4.mode else {
        unreachable!()
    };
    let client = reqwest::Client::new();
    let token = bearer("mokeql:preview mokeql:read", &json!(RESOURCE));
    authn_jwt::auth::authenticate_resource(&client, jwt, &token, RESOURCE, false)
        .await
        .unwrap();
    let authn_jwt::jwt::JWTKey::Fixed(key) = &mut jwt.key else {
        unreachable!()
    };
    key.key.value = "replacement-test-key".into();
    // The ordinary config still has a hit under its old key.
    authn_jwt::auth::authenticate_resource(&client, jwt, &token, RESOURCE, false)
        .await
        .unwrap();
    let flags = open_dds::flags::OpenDdFlags::new(
        [open_dds::flags::Flag::RequireJwtAudienceValidationIfAudClaimPresent].into(),
    );
    let (auth, _) = authn::resolve_auth_config(config, &flags).unwrap();
    assert!(
        operator::Verifier::new(&auth, RESOURCE)
            .unwrap()
            .verify(&client, &token)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stricter_role_limit_is_sent_and_excess_or_unselected_data_is_withheld() {
    for role in ["reviewer", "analyst"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut input = rows(false, listener.local_addr().unwrap());
        input["supergraph"]["objects"][0]["definition"]["roles"] =
            json!({(role):{"limits":{"maxRowLimit":1,"defaultRowLimit":1}}});
        let (f, _) = published(input).await;
        let replies = std::sync::Arc::new(std::sync::Mutex::new(vec![
            json!([{"rows":[{"id":"9","secret":"private"}]}]),
            json!([{"rows":[{"id":"9"},{"id":"9"}]}]),
            json!([{"rows":[{"id":"9"}]}]),
        ]));
        let app = Router::new().route(
            "/query",
            post(move |Json(body): Json<Value>| {
                assert_eq!(body["query"]["limit"], 1);
                let reply = replies.lock().unwrap().pop().unwrap();
                async move { Json(reply) }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for status in [200, 403, 403] {
            let (actual, _) = request(
                &f,
                "/graphql",
                json!({"target":"reader","query":"{notes {id}}"}),
                "2026-07-28",
            )
            .await;
            assert_eq!(actual, status);
            let audit = lines(&f.preview);
            assert_eq!(
                audit.last().unwrap()["outcome"],
                if status == 200 { "success" } else { "failed" }
            );
            assert!(!serde_json::to_string(&audit).unwrap().contains("private"));
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "../../../../../../../scripts/preview-verification.rs"]
mod verification;

#[tokio::test]
async fn a_lifecycle_plugin_disables_both_preview_reads_before_dispatch() {
    for mut hook in [
        json!({"pre":"parse",
            "config":{"request":{"headers":{},"session":{},"rawRequest":{"query":{},"variables":{}}}}}),
        json!({"pre":"ndcRequest","connectors":["db"],
            "config":{"request":{"headers":{},"session":{},"ndcRequest":{}}}}),
        json!({"pre":"ndcResponse","connectors":["db"],
            "config":{"request":{"headers":{},"session":{},"ndcRequest":{},"ndcResponse":{}}}}),
    ] {
        hook["name"] = json!("observe");
        hook["url"] = json!({"value":"http://127.0.0.1:1/"});
        check_disabled(hook).await;
    }
}

async fn check_disabled(hook: Value) {
    let mut input = graph(false);
    input["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind":"LifecyclePluginHook","version":"v1","definition":hook
        }));
    let (f, _) = published(input).await;
    for (path, body) in [
        ("/mcp", json!({"target":"reader","method":"tools/list"})),
        (
            "/graphql",
            json!({"target":"reader","query":"{notes {id}}"}),
        ),
    ] {
        assert_eq!(request(&f, path, body, "2026-07-28").await.0, 403);
        let records = lines(&f.preview);
        let last = records.last().unwrap();
        assert_eq!(last["outcome"], "denied");
        assert_eq!(last["reason"], "policy");
        assert!(!records.iter().any(|line| line["phase"] == "models"));
    }
}
