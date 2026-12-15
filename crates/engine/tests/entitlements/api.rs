//! API source through metadata, authorization and HTTP.
use super::{fixture, graph, headers, in_process, metrics, response, sources, state};
use serde_json::{Value, json};

async fn projects(engine: &engine::EngineState, request: &axum::http::HeaderMap) -> Value {
    let session = fixture::authorize(engine, request).await.unwrap();
    session
        .variables
        .get(&"x-mokeql-projects".parse().unwrap())
        .unwrap()
        .as_value()
        .unwrap()
}

#[test]
fn api_token_reference_requires_a_case_sensitive_prefix_without_echoing_input() {
    for name in [
        "OTHER_TEST_TOKEN",
        "mokeql_TEST_TOKEN",
        "X_MOKEQL_TEST_TOKEN",
    ] {
        let mut source = sources::api_source();
        source["api"]["bearerToken"]["valueFromEnv"] = json!(name);
        let error = state(&graph(&source))
            .err()
            .expect("unsafe credential reference");
        let message = format!("{error:#}");
        assert!(message.contains("MOKEQL_"), "{message}");
        assert!(!message.contains(name));
        assert!(!message.contains("example.invalid"));
        assert!(mokeql_metadata::validation_stage(&error, "parse").contains("MOKEQL_"));
    }
}

#[test]
fn api_literal_destinations_obey_the_private_address_policy_at_load() {
    let parse = |host: &str, opt_in: Option<Value>| {
        let mut source = sources::api_source();
        source["api"]["url"] = json!(format!("https://{host}/memberships"));
        if let Some(value) = opt_in {
            source["api"]["allowPrivateAddresses"] = value;
        }
        mokeql_metadata::parse(&graph(&source).to_string())
    };
    for host in [
        "0.0.0.0",
        "127.42.0.1",
        "127.1",
        "169.254.1.2",
        "169.254.169.254",
        "100.64.0.0",
        "100.100.100.200",
        "100.127.255.255",
        "224.0.0.1",
        "255.255.255.255",
        "[::]",
        "[::1]",
        "[fe80::1]",
        "[febf::1]",
        "[ff02::1]",
        "[fd00:ec2::254]",
        "[fd00:ec2::23]",
        "[fd20:ce::254]",
        "[::ffff:169.254.169.254]",
        "[::127.0.0.1]",
        "[::ffff:100.64.0.1]",
        "[::224.0.0.1]",
        "[::ffff:255.255.255.255]",
        "[::ffff:0.0.0.0]",
    ] {
        for opt_in in [None, Some(json!(true))] {
            let error = parse(host, opt_in).expect_err(host);
            assert!(error.to_string().contains("destination"), "{error}");
            assert!(!format!("{error:?}").contains(host));
        }
    }
    for host in [
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.1.1",
        "[fc00::1]",
        "[fdff::1]",
        "[::ffff:10.0.0.1]",
        "[::192.168.1.1]",
    ] {
        assert!(parse(host, None).is_err(), "{host}");
        assert!(parse(host, Some(json!(false))).is_err(), "{host}");
        parse(host, Some(json!(true))).unwrap();
    }
    for host in [
        "100.63.255.255",
        "100.128.0.0",
        "172.32.0.1",
        "[2001:db8::1]",
    ] {
        parse(host, None).unwrap();
    }
    for bad in [json!(null), json!("true"), json!(1)] {
        assert!(parse("example.invalid", Some(bad)).is_err());
    }
}

#[test]
fn api_credentials_are_required_and_the_endpoint_is_fixed_https() {
    let source = sources::api_source();
    mokeql_metadata::parse(&graph(&source).to_string()).unwrap();
    let invalid = |source: &Value| {
        let error = state(&graph(source)).err().expect("unsafe API source");
        assert!(!format!("{error:?}").contains("private"));
    };
    invalid(&source);
    for url in [
        "http://127.0.0.1/memberships",
        "http://example.invalid",
        "https://private@example.invalid",
        "https://example.invalid/?token=private",
        "https://example.invalid/#private",
        "file:///private",
    ] {
        let mut bad = source.clone();
        bad["api"]["url"] = json!(url);
        assert!(mokeql_metadata::parse(&graph(&bad).to_string()).is_err());
        invalid(&bad);
    }
    for token in [
        Value::Null,
        json!({"value":"private"}),
        json!({"valueFromEnv":""}),
        json!({"valueFromEnv":"MOKEQL_TOKEN","forward":"private"}),
    ] {
        let mut bad = source.clone();
        bad["api"]["bearerToken"] = token;
        assert!(mokeql_metadata::parse(&graph(&bad).to_string()).is_err());
        invalid(&bad);
    }
}

#[tokio::test]
async fn api_denied_dns_lookup_redacts_the_destination_even_with_debug_logging() {
    const NAME: &str = "MOKEQL_TEST_283_BEARER";
    if std::env::var_os(NAME).is_some() {
        tracing_util::initialize_tracing(
            None,
            "test".into(),
            None,
            tracing_util::PropagateBaggage::Disable,
            tracing_util::ExportTracesStdout::Disable,
        )
        .unwrap();
        let mut source = sources::api_source();
        source["api"]["url"] = json!("https://localhost/memberships");
        source["api"]["bearerToken"]["valueFromEnv"] = json!(NAME);
        let (status, body) = response(state(&graph(&source)).unwrap()).await;
        assert_eq!(status, 403);
        assert_eq!(
            body["errors"][0]["message"],
            "Entitlement resolution denied"
        );
        tracing::debug!(target: "reqwest", "denied response {body}");
        return;
    }
    // Exercise the engine's log bridge in isolation from other tests.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "api::api_denied_dns_lookup_redacts_the_destination_even_with_debug_logging",
            "--nocapture",
        ])
        .env_clear()
        .env(NAME, "synthetic-service")
        .env("RUST_LOG", "reqwest=debug,hyper_util=debug")
        .output()
        .expect("infrastructure failure launching the DNS test");
    assert_eq!(
        output
            .status
            .code()
            .expect("infrastructure failure: signal"),
        0
    );
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert!(text.contains("denied response"), "{text}");
    for private in ["localhost", "127.0.0.1", "::1", NAME, "synthetic-service"] {
        assert!(!text.contains(private), "{text}");
    }
}

#[tokio::test]
async fn api_sends_only_its_credential_and_the_verified_principal() {
    use axum::{Json, Router, routing::post};
    let address = in_process::serve(Router::new().route(
        "/memberships",
        post(
            |headers: axum::http::HeaderMap, Json(key): Json<Value>| async move {
                assert_eq!(headers.get_all("authorization").iter().count(), 1);
                assert_eq!(headers["authorization"], "Bearer synthetic-service");
                for name in headers.keys() {
                    assert!(matches!(
                        name.as_str(),
                        "host" | "authorization" | "content-type" | "content-length" | "accept"
                    ));
                }
                let user = key["userId"].as_str().unwrap();
                assert_eq!(key, json!({"issuer":"directory","userId":user}));
                let id = match user {
                    "user-7" => "7",
                    "other" => "9",
                    _ => panic!("unexpected principal"),
                };
                Json(json!([{"issuer":"directory","userId":user,"id":id}]))
            },
        ),
    ))
    .await;
    let engine = sources::api_state(&graph(&sources::api_source()), address);
    for (who, id) in [("user-7", "7"), ("other", "9"), ("user-7", "7")] {
        let mut request = headers();
        request.insert(
            "authorization",
            format!("Bearer {}", fixture::token_for(who, 1))
                .parse()
                .unwrap(),
        );
        request.insert("cookie", "private".parse().unwrap());
        request.insert("x-mokeql-user-id", "forged".parse().unwrap());
        assert_eq!(projects(&engine, &request).await, json!([id]));
    }
    let counts = metrics(&engine).await;
    assert!(counts.contains("fill_seconds_count{source=\"api\",outcome=\"success\"} 2"));
    for private in [
        "synthetic-service",
        "user-7",
        "other",
        "private",
        "directory",
    ] {
        assert!(!counts.contains(private));
    }
}

#[tokio::test]
async fn api_rejects_partial_or_ambiguous_grants_and_never_caches_a_denial() {
    use axum::{Router, http::StatusCode, routing::post};
    use fixture::entitlements::Denied;
    use std::sync::{Arc, Mutex};
    let row = json!({"issuer":"directory","userId":"user-7","id":"7"});
    let wrong = json!({"issuer":"directory","userId":"User-7","id":"9"});
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::new()));
    let queue = replies.clone();
    let address = in_process::serve(Router::new().route(
        "/memberships",
        post(move || {
            let reply: (StatusCode, String) = queue.lock().unwrap().pop_front().unwrap();
            async move { reply }
        }),
    ))
    .await;
    let engine = sources::api_state(&graph(&sources::api_source()), address);
    for (body, reason) in [
        (
            json!([{"issuer":"directory","userId":"user-7","id":"7","private":true}]).to_string(),
            Denied::Malformed,
        ),
        (json!([row, wrong]).to_string(), Denied::Invalid),
        (
            json!([{"issuer":"elsewhere","userId":"user-7","id":"7"}]).to_string(),
            Denied::Invalid,
        ),
        (json!([{"id":"7"}]).to_string(), Denied::Invalid),
        (
            json!([{"issuer":"directory","userId":"user-7","id":7}]).to_string(),
            Denied::Malformed,
        ),
        (
            json!([{"issuer":"directory","userId":"user-7","id":null}]).to_string(),
            Denied::Malformed,
        ),
        (
            json!([{"issuer":"directory","userId":"user-7"}]).to_string(),
            Denied::Missing,
        ),
        (
            r#"[{"issuer":"directory","userId":"user-7","id":"7","id":"9"}]"#.into(),
            Denied::Malformed,
        ),
        ("[] trailing".into(), Denied::Malformed),
        ("{}".into(), Denied::Malformed),
        (" ".repeat(65537), Denied::TooLarge),
        (json!(vec![row; 1001]).to_string(), Denied::TooLarge),
    ] {
        replies.lock().unwrap().push_back((StatusCode::OK, body));
        assert_eq!(
            fixture::authorize(&engine, &headers()).await.unwrap_err(),
            reason
        );
    }
    for (code, payload) in [
        (
            StatusCode::CREATED,
            r#"[{"issuer":"directory","userId":"user-7","id":"7"}]"#,
        ),
        (StatusCode::NO_CONTENT, ""),
        (StatusCode::NOT_FOUND, "[]"),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "synthetic-service private",
        ),
    ] {
        replies.lock().unwrap().push_back((code, payload.into()));
        let (status, body) = response(engine.clone()).await;
        assert_eq!(status, 403);
        for private in ["synthetic-service", "private", "user-7"] {
            assert!(!body.to_string().contains(private));
        }
    }
    replies
        .lock()
        .unwrap()
        .push_back((StatusCode::OK, "[]".into()));
    assert_eq!(projects(&engine, &headers()).await, json!([]));
}

#[tokio::test]
async fn api_deadline_covers_a_stalled_response_body() {
    use std::time::Duration;
    let address = in_process::serve(axum::Router::new().route(
        "/memberships",
        axum::routing::post(|| async {
            axum::body::Body::from_stream(futures_util::stream::pending::<
                Result<bytes::Bytes, std::io::Error>,
            >())
        }),
    ))
    .await;
    let mut input = graph(&sources::api_source());
    input["supergraph"]["objects"][0]["definition"]["timeoutMs"] = json!(50);
    let engine = sources::api_state(&input, address);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        fixture::authorize(&engine, &headers()),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err(), fixture::entitlements::Denied::Timeout);
}

#[test]
fn api_metadata_cannot_remove_the_response_bounds() {
    for (setting, too_high) in [("maxBytesPerUser", 65537), ("maxEntriesPerUser", 1001)] {
        let mut input = graph(&sources::api_source());
        input["supergraph"]["objects"][0]["definition"][setting] = json!(too_high);
        assert!(mokeql_metadata::parse(&input.to_string()).is_err());
    }
}

#[tokio::test]
async fn api_grant_change_is_visible_after_one_fixed_ttl() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::time::{Duration, advance, pause, resume};
    let revision = Arc::new(AtomicUsize::new(7));
    let source = revision.clone();
    let address = in_process::serve(axum::Router::new().route(
        "/memberships",
        axum::routing::post(move || {
            let id = source.load(Ordering::Relaxed).to_string();
            async move { axum::Json(json!([{"issuer":"directory","userId":"user-7","id":id}])) }
        }),
    ))
    .await;
    let engine = sources::api_state(&graph(&sources::api_source()), address);
    let request = headers();
    let read = || projects(&engine, &request);
    let (a, b) = tokio::join!(read(), read());
    assert_eq!(a, json!(["7"]));
    assert_eq!(a, b);
    revision.store(9, Ordering::Relaxed);
    // Advance only between reads. Auto-advancing during socket I/O would
    // also run the source timer before the peer has a chance to respond.
    pause();
    advance(Duration::from_secs(20)).await;
    resume();
    assert_eq!(read().await, json!(["7"]));
    pause();
    advance(Duration::from_secs(10)).await;
    resume();
    assert_eq!(read().await, json!(["9"]));
    let counts = metrics(&engine).await;
    assert!(counts.contains("mokeql_entitlement_joined_total 1\n"));
    assert!(counts.contains("mokeql_entitlement_fills_total 2\n"));
    engine.auth_config.retire_entitlements();
    assert!(fixture::authorize(&engine, &request).await.is_err());
    assert!(
        metrics(&engine)
            .await
            .contains("mokeql_entitlement_entries 0\n")
    );
}

#[tokio::test]
async fn api_does_not_follow_redirects_even_on_the_same_origin() {
    use axum::{Router, response::Redirect, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let followed = Arc::new(AtomicBool::new(false));
    let reached = followed.clone();
    let peer = Router::new()
        .route(
            "/memberships",
            post(|| async { Redirect::temporary("/elsewhere") }),
        )
        .route(
            "/elsewhere",
            post(move || async move {
                reached.store(true, Ordering::SeqCst);
                "[]"
            }),
        );
    let engine = sources::api_state(
        &graph(&sources::api_source()),
        in_process::serve(peer).await,
    );
    assert_eq!(response(engine).await.0, 403);
    assert!(!followed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn api_bounds_chunked_bytes_before_parsing() {
    use axum::{Router, body::Body, routing::post};
    let peer = Router::new().route(
        "/memberships",
        post(|| async {
            // Complete JSON padded to the exact limit, then one extra byte.
            Body::from_stream(futures_util::stream::iter([
                Ok::<_, std::io::Error>(format!("[]{:65534}", "")),
                Ok(" ".to_owned()),
            ]))
        }),
    );
    let engine = sources::api_state(
        &graph(&sources::api_source()),
        in_process::serve(peer).await,
    );
    assert_eq!(
        fixture::authorize(&engine, &headers()).await.unwrap_err(),
        fixture::entitlements::Denied::TooLarge
    );
}

#[test]
fn api_resolves_only_the_configured_environment_credential_at_load() {
    // Isolate the synthetic environment from the multithreaded test runner.
    const NAME: &str = "MOKEQL_262_TEST_BEARER";
    if let Ok(value) = std::env::var(NAME) {
        let mut source = sources::api_source();
        source["api"]["bearerToken"]["valueFromEnv"] = json!(NAME);
        let input = graph(&source);
        let (_, extensions) = mokeql_metadata::parse(&input.to_string()).unwrap();
        assert!(!format!("{extensions:?}").contains(NAME));
        let loaded = state(&input);
        if value == "synthetic-test-token" {
            assert!(loaded.unwrap().auth_config.has_entitlements());
        } else {
            let error = loaded.err().expect("invalid token accepted");
            assert!(!format!("{error:?}").contains("private"));
        }
        return;
    }
    for token in ["synthetic-test-token", "", "private\r\ninjected"] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "api::api_resolves_only_the_configured_environment_credential_at_load",
            ])
            .env_clear()
            .env(NAME, token)
            .status()
            .expect("infrastructure failure launching the credential test");
        assert_eq!(
            status
                .code()
                .expect("infrastructure failure: test terminated by signal"),
            0
        );
    }
}
