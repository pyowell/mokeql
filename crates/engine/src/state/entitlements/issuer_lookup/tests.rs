use super::*;
use axum::{Json, Router, http::HeaderMap, routing::post};
use serde_json::{Value, json};

#[tokio::test]
async fn absent_lookup_denies_preview() {
    let lookup = IssuerLookup::bind("directory", None).unwrap();
    let result = lookup.verify("reader", "north", deadline()).await;
    assert_eq!(result.err(), Some(Denied));
}

fn settings() -> Value {
    json!({
        "expectedTenant":"north",
        "resource":"reports",
        "roleScopes":{"analyst":["mokeql:read","reports:read"]},
        "endpoint":{"url":"https://issuer.invalid/lookup",
                    "bearerToken":{"valueFromEnv":"MOKEQL_TEST_PREVIEW"}}
    })
}

fn evidence() -> Value {
    json!({
        "issuer":"directory", "userId":"reader", "tenant":"north", "active":true,
        "defaultRole":"analyst", "scopes":["reports:read","mokeql:read"],
        "resource":"reports", "x-mokeql-user-id":"employee-7"
    })
}

// The dev-dependency's test-loopback feature supplies only a synthetic credential.
async fn test_issuer(body: String) -> IssuerLookup {
    serve_issuer(post(
        move |headers: HeaderMap, Json(request): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer synthetic-service");
            assert_eq!(request, json!({"issuer":"directory","userId":"reader"}));
            body
        },
    ))
    .await
}

async fn serve_issuer(handler: axum::routing::MethodRouter) -> IssuerLookup {
    let app = Router::new().route("/memberships", handler);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = Config::parse(settings().to_string().as_bytes()).unwrap();
    config.0.endpoint = Api::loopback(listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    IssuerLookup::bind("directory", Some(config)).unwrap()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

#[tokio::test]
async fn exact_active_identity_has_the_issuer_default_role_and_resource_scopes() {
    let lookup = test_issuer(evidence().to_string()).await;
    let identity = lookup.verify("reader", "north", deadline()).await.unwrap();
    assert_eq!(identity.principal.issuer(), "directory");
    assert_eq!(identity.principal.subject(), "reader");
    assert_eq!(identity.tenant, "north");
    assert_eq!(identity.role, Role::new("analyst"));
    assert_eq!(identity.scopes, ["reports:read", "mokeql:read"]);
    assert_eq!(identity.user_id, "employee-7");
}

#[test]
fn a_binding_requires_an_explicit_tenant_resource_and_role_scope_policy() {
    for (key, bad) in [
        ("expectedTenant", json!(" ")),
        ("resource", json!("reports\n")),
        ("roleScopes", json!({})),
        ("roleScopes", json!({"":[] })),
        ("roleScopes", json!({"reader":[]})),
        ("roleScopes", json!({"reader":["a b"]})),
        ("roleScopes", json!({"reader":["a","a"]})),
        ("roleScopes", json!({"reader":["offline_access"]})),
    ] {
        let mut value = settings();
        value[key] = bad;
        assert!(
            Config::parse(value.to_string().as_bytes()).is_err(),
            "{key}"
        );
    }
    for key in ["expectedTenant", "resource", "endpoint", "roleScopes"] {
        let mut value = settings();
        value.as_object_mut().unwrap().remove(key);
        assert!(Config::parse(value.to_string().as_bytes()).is_err());
    }
}

async fn denied(body: String) {
    let lookup = test_issuer(body).await;
    let result = lookup.verify("reader", "north", deadline()).await;
    assert_eq!(result.err(), Some(Denied));
}

#[tokio::test]
async fn canonically_equivalent_subjects_are_distinct() {
    let nfc = "caf\u{e9}";
    let nfd = "cafe\u{301}";
    let mut reply = evidence();
    reply["userId"] = json!(nfd);
    let lookup = serve_issuer(post(move || async move { Json(reply) })).await;
    assert!(lookup.verify(nfd, "north", deadline()).await.is_ok());
    let result = lookup.verify(nfc, "north", deadline()).await;
    assert_eq!(result.err(), Some(Denied));
}

#[tokio::test]
async fn null_and_numeric_fields_never_supply_identity_evidence() {
    for key in evidence().as_object().unwrap().keys() {
        for bad in [Value::Null, json!(1)] {
            let mut reply = evidence();
            reply[key] = bad;
            denied(reply.to_string()).await;
        }
    }
}

#[tokio::test]
async fn rejects_missing_mismatched_inactive_or_insufficient_evidence() {
    for key in evidence().as_object().unwrap().keys() {
        let mut reply = evidence();
        reply.as_object_mut().unwrap().remove(key);
        denied(reply.to_string()).await;
    }
    for (key, bad) in [
        ("issuer", json!("directory/")),
        ("userId", json!("Reader")),
        ("userId", json!("reader ")),
        ("tenant", json!("south")),
        ("tenant", json!("North")),
        ("active", json!(false)),
        ("active", json!("true")),
        ("defaultRole", json!("admin")),
        ("resource", json!("other")),
        ("scopes", json!("mokeql:read reports:read")),
        (
            "scopes",
            json!(["mokeql:read", "reports:read", "offline_access"]),
        ),
        ("scopes", json!(["reports:read"])),
        ("scopes", json!(["mokeql:read", "REPORTS:read"])),
        (
            "scopes",
            json!(["mokeql:read", "reports:read", "two words"]),
        ),
        (
            "scopes",
            json!(["mokeql:read", "reports:read", "reports:read"]),
        ),
        ("x-mokeql-user-id", json!("\n")),
        ("x-mokeql-projects", json!([1])),
    ] {
        let mut reply = evidence();
        reply[key] = bad;
        denied(reply.to_string()).await;
    }
}

#[tokio::test]
async fn rejects_ambiguous_or_malformed_replies_including_positional_arrays() {
    let valid = evidence().to_string();
    for body in [
        String::new(),
        "{".into(),
        format!("{valid} null"),
        valid.replacen('{', r#"{"active":false,"#, 1),
        json!([evidence(), evidence()]).to_string(),
        json!([
            "directory",
            "reader",
            "north",
            true,
            "analyst",
            "reports",
            ["reports:read", "mokeql:read"],
            "employee-7"
        ])
        .to_string(),
    ] {
        denied(body).await;
    }
}

#[test]
fn binding_rejects_an_unpinned_issuer_before_any_lookup() {
    for issuer in ["", " ", "directory\n", "directory "] {
        let mut config = Config::parse(settings().to_string().as_bytes()).unwrap();
        config.0.endpoint = Api::loopback("127.0.0.1:1".parse().unwrap());
        assert!(IssuerLookup::bind(issuer, Some(config)).is_err());
    }
}

#[tokio::test]
async fn grant_and_issuer_must_attest_the_same_tenant_even_for_one_tenant() {
    let lookup = test_issuer(evidence().to_string()).await;
    for tenant in ["", "south", "north "] {
        assert!(lookup.verify("reader", tenant, deadline()).await.is_err());
    }
}

#[test]
fn rejects_insecure_or_unavailable_bindings_without_echoing_details() {
    for (key, bad) in [
        ("url", json!("http://issuer.invalid")),
        ("url", json!("https://127.0.0.1")),
        ("url", json!("https://issuer.invalid/?secret")),
        ("bearerToken", json!({"value":"synthetic"})),
        ("bearerToken", json!({"valueFromEnv":"OTHER_TEST_290"})),
        ("bearerToken", json!({"fixture":null})),
        (
            "bearerToken",
            json!({"valueFromEnv":"MOKEQL_TEST_290_MISSING"}),
        ),
    ] {
        let mut value = settings();
        value["endpoint"][key] = bad;
        let result = Config::parse(value.to_string().as_bytes())
            .and_then(|config| IssuerLookup::bind("directory", Some(config)));
        assert_eq!(result.err().unwrap().to_string(), "Preview denied");
    }
}

#[tokio::test]
async fn denies_missing_redirected_and_oversized_replies_before_decoding() {
    use axum::body::Body;
    use axum::http::StatusCode;
    for status in [
        StatusCode::NOT_FOUND,
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::NO_CONTENT,
    ] {
        let lookup = serve_issuer(post(move || async move { (status, Json(evidence())) })).await;
        assert!(lookup.verify("reader", "north", deadline()).await.is_err());
    }
    let valid = evidence().to_string();
    let at_limit = format!("{valid}{}", " ".repeat(65_536 - valid.len()));
    let lookup = test_issuer(at_limit.clone()).await;
    assert!(lookup.verify("reader", "north", deadline()).await.is_ok());
    denied(format!("{at_limit} ")).await;

    // No Content-Length. The last chunk alone puts the response over budget.
    let chunked = serve_issuer(post(move || async move {
        Body::from_stream(futures_util::stream::iter(
            [at_limit, " ".to_owned()].map(Ok::<_, std::io::Error>),
        ))
    }))
    .await;
    assert!(chunked.verify("reader", "north", deadline()).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_slow_body_cannot_extend_the_source_or_attempt_deadline() {
    let (started, mut bodies) = tokio::sync::mpsc::channel(1);
    let lookup = serve_issuer(post(move || async move {
        axum::body::Body::from_stream(futures_util::stream::once(async move {
            started.send(()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok::<_, std::io::Error>(evidence().to_string())
        }))
    }))
    .await;
    assert!(
        lookup
            .verify("reader", "north", Instant::now())
            .await
            .is_err()
    );
    for (budget, limit) in [(5000, 500), (50, 50)] {
        let start = Instant::now();
        let reply = lookup.verify("reader", "north", start + Duration::from_millis(budget));
        tokio::pin!(reply);
        // Keep the paused clock from auto-advancing while sockets connect.
        loop {
            tokio::select! {
                _ = &mut reply => panic!("lookup completed before the body started"),
                signal = bodies.recv() => { signal.unwrap(); break; }
                () = tokio::task::yield_now() => {}
            }
        }
        tokio::time::advance(Duration::from_millis(limit - 1)).await;
        assert!(futures_util::poll!(&mut reply).is_pending());
        assert_eq!(reply.await.err(), Some(Denied));
        assert!(start.elapsed() <= Duration::from_millis(limit + 1));
    }
}

#[test]
fn issuer_must_use_a_separate_url_and_credential_from_entitlements() {
    let config = Config::parse(settings().to_string().as_bytes()).unwrap();
    for (url, name, expected) in [
        ("https://issuer.invalid/lookup", "MOKEQL_OTHER", false),
        ("https://other.invalid/lookup", "MOKEQL_TEST_PREVIEW", false),
        ("https://other.invalid/lookup", "MOKEQL_OTHER", true),
    ] {
        let api: Api =
            serde_json::from_value(json!({"url":url,"bearerToken":{"valueFromEnv":name}})).unwrap();
        assert_eq!(config.0.endpoint.independent_of(&api), expected);
    }
}
