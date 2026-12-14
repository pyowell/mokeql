//! OAuth through the real HTTP routes, with only loopback peers.
mod in_process;

use axum::{Json, Router, routing::get};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hasura_authn::entitlements::{
    Denied, EntitlementResolver, EntitlementStage, Lookup, Resolution, TokenMarker,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, StatusCode, header::WWW_AUTHENTICATE};
use serde_json::{Value, json};

const RESOURCE: &str = "https://api.example.org/team/mcp";
const ISSUER: &str = "https://issuer.example.org";
const METADATA: &str = "https://api.example.org/.well-known/oauth-protected-resource/team/mcp";

fn config(jwks: &str, cache: bool) -> Value {
    json!({
        "version": "v4",
        "definition": {
            "mcpOAuth": {"resource": RESOURCE},
            "mode": {"jwt": {
                "issuer": ISSUER,
                "key": {"jwkFromUrl": jwks},
                "tokenLocation": {"type": "BearerAuthorization"},
                "claimsConfig": {"namespace": {"claimsFormat": "Json", "location": "/claims"}},
                "verifiedTokenCache": {"enabled": cache}
            }},
            "alternativeModes": [{"identifier":"guest", "config":{"noAuth":{"role":"admin","sessionVariables":{}}}}]
        }
    })
}

#[tokio::test]
async fn missing_credentials_lead_to_public_path_metadata() {
    let auth = config("https://issuer.example.org/keys", true);
    let address = in_process::start_engine("http://127.0.0.1:1", &auth.to_string()).await;
    let base = format!("http://{address}");
    let client = Client::new();
    let response = client
        .post(format!("{base}/mcp"))
        .header("host", "bogus.example")
        .header("x-forwarded-host", "bogus.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let challenge = response.headers()[WWW_AUTHENTICATE].to_str().unwrap();
    assert_eq!(
        challenge,
        format!(r#"Bearer resource_metadata="{METADATA}", scope="mokeql:read""#)
    );
    let url = reqwest::Url::parse(challenge.split('"').nth(1).unwrap()).unwrap();
    let doc = client
        .get(format!("{base}{}", url.path()))
        .send()
        .await
        .unwrap();
    assert_eq!(doc.status(), StatusCode::OK);
    assert_eq!(doc.headers()["content-type"], "application/json");
    let body: Value = doc.json().await.unwrap();
    assert_eq!(body["resource"], RESOURCE);
    assert_eq!(body["authorization_servers"], json!([ISSUER]));
    assert_eq!(body["scopes_supported"], json!(["mokeql:read"]));
    assert_eq!(body["bearer_methods_supported"], json!(["header"]));
}

#[test]
fn incompatible_protection_fails_at_startup() {
    let valid = config("https://issuer.example.org/keys", true);
    let resolve = |auth: &Value| {
        engine::resolve_metadata(
            include_str!("mokeql_names/metadata.json"),
            &auth.to_string(),
            &metadata_resolve::configuration::Configuration::default(),
        )
    };
    resolve(&valid).unwrap();
    for scopes in [
        json!([]),
        json!([{"role":"admin","scope":"bad scope"}]),
        json!([{"role":"admin","scope":"offline_access"}]),
        json!([{"role":"admin","scope":"a"},{"role":"admin","scope":"b"}]),
    ] {
        let mut auth = valid.clone();
        auth["definition"]["mcpOAuth"]["roleScopes"] = scopes;
        assert!(resolve(&auth).is_err());
    }
    for (path, value) in [
        (
            "/definition/mode/jwt/key",
            json!({"jwkFromUrl":"http://127.0.0.1/keys"}),
        ),
        (
            "/definition/mcpOAuth/resource",
            json!("http://api.example.org/mcp"),
        ),
        (
            "/definition/mcpOAuth/resource",
            json!("https://api.example.org/mcp?x"),
        ),
        (
            "/definition/mcpOAuth/resource",
            json!("https://api.example.org/:team/mcp"),
        ),
        (
            "/definition/mcpOAuth/resource",
            json!("https://api.example.org/other"),
        ),
        (
            "/definition/mcpOAuth/resource",
            json!("https://api.example.org/../mcp"),
        ),
        ("/definition/mode/jwt/issuer", Value::Null),
        (
            "/definition/mode/jwt/issuer",
            json!("https://user@issuer.example.org"),
        ),
        (
            "/definition/mode/jwt/key",
            json!({"jwkFromUrl":"http://issuer.example.org/keys"}),
        ),
        (
            "/definition/mode/jwt/key",
            json!({"fixed":{"algorithm":"HS256","key":{"value":"fixture"}}}),
        ),
        (
            "/definition/mode/jwt/tokenLocation",
            json!({"type":"Cookie","name":"jwt"}),
        ),
        (
            "/definition/mode",
            json!({"noAuth":{"role":"admin","sessionVariables":{}}}),
        ),
    ] {
        let mut auth = valid.clone();
        *auth.pointer_mut(path).unwrap() = value;
        assert!(resolve(&auth).is_err(), "{path}");
    }
}

// Public Ed25519 test vectors 1 and 2 from RFC 8032 §7.1, in PKCS#8.
const FIRST: &str = "MFMCAQEwBQYDK2VwBCIEIJ1hsZ3v_VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9goSMDIQDXWpgBgrEKt9VL_tPJZAc6DuFy89qmIyWvAhpo9wdRGg";
const SECOND: &str = "MFMCAQEwBQYDK2VwBCIEIEzNCJso_5banbbDRuwRTg9bijGfNaumJNqM9u1PuKb7oSMDIQA9QBfD6EOJWpK3CqdNG368nJgszy7ElozAzVXxKvRmDA";

fn claims() -> Value {
    json!({
        "iss": ISSUER, "aud": RESOURCE, "scope": "mokeql:read",
        "exp": jsonwebtoken::get_current_timestamp()+3600,
        "claims": {"x-mokeql-default-role":"admin","x-mokeql-allowed-roles":["admin"]}
    })
}

fn sign(payload: &Value, key: &str, kid: &str) -> String {
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(kid.to_owned());
    let bytes = URL_SAFE_NO_PAD.decode(key).unwrap();
    encode(&header, payload, &EncodingKey::from_ed_der(&bytes)).unwrap()
}

fn jwks(second: bool) -> Json<Value> {
    let (kid, x) = if second {
        ("second", "PUAXw-hDiVqStwqnTRt-vJyYLM8uxJaMwM1V8Sr0Zgw")
    } else {
        ("first", "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo")
    };
    Json(json!({"keys":[{"kty":"OKP","alg":"EdDSA","crv":"Ed25519","kid":kid,"x":x}]}))
}

async fn issuer() -> String {
    let address =
        in_process::serve(Router::new().route("/keys", get(|| async { jwks(false) }))).await;
    format!("http://{address}/keys")
}

fn post(client: &Client, base: &str, method: &str, modern: bool) -> reqwest::RequestBuilder {
    let mut params = json!({});
    let mut request = client.post(format!("{base}/mcp"));
    if modern {
        request = request
            .header("mcp-method", method)
            .header("mcp-protocol-version", "2026-07-28");
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}
        });
    } else if method == "initialize" {
        params = json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"test","version":"1"},"capabilities":{}});
    } else {
        request = request.header("mcp-protocol-version", "2025-11-25");
    }
    if method == "tools/call" {
        if modern {
            request = request.header("mcp-name", "get_session_info");
        }
        params["name"] = json!("get_session_info");
        params["arguments"] = json!({"userId":123,"fields":["token","expiry"]});
    }
    request.json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
}

async fn protected(auth: &Value) -> String {
    with_connector(auth, "http://127.0.0.1:1").await
}

// Resolve a real HTTPS configuration first. Substitute the loopback transport
// only in this test's in-memory state, keeping production resolution strict.
async fn with_connector(auth: &Value, connector: &str) -> String {
    serve_protected(auth, connector, None).await
}

fn protected_state(
    auth: &Value,
    connector: &str,
    stage: Option<EntitlementStage>,
) -> engine::EngineState {
    let mut metadata: Value = serde_json::from_str(include_str!(
        "execute/common_metadata/custom_connector_v02_schema.json"
    ))
    .unwrap();
    let objects = metadata["subgraphs"][0]["objects"].as_array_mut().unwrap();
    objects[0]["definition"]["url"]["singleUrl"]["value"] = json!(connector);
    for source in [
        include_str!("execute/commands/functions/forward_headers/metadata.json"),
        include_str!(
            "execute/remote_relationships/remote_in_local/local_array_remote_object/custom_ndc_and_pg_ndc/metadata.json"
        ),
        include_str!("execute/common_metadata/postgres_connector_ndc_v01_schema.json"),
    ] {
        let document: Value = serde_json::from_str(source).unwrap();
        objects.extend(
            document["subgraphs"][0]["objects"]
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
    }
    let mut https = auth.clone();
    https["definition"]["mode"]["jwt"]["key"]["jwkFromUrl"] =
        json!("https://issuer.example.org/keys");
    let (metadata, mut resolved) = engine::resolve_metadata(
        &metadata.to_string(),
        &https.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    *resolved.unbound_auth_config_mut().unwrap() = serde_json::from_value(auth.clone()).unwrap();
    if let Some(stage) = stage {
        let (configured, warnings) = resolved.with_entitlements(stage).unwrap();
        engine::print_warnings(warnings);
        resolved = configured;
    }
    engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        resolved,
        metadata,
        "x-mokeql-auth-mode".to_owned(),
        1024 * 1024,
    )
    .unwrap()
}

async fn serve_protected(auth: &Value, connector: &str, stage: Option<EntitlementStage>) -> String {
    let state = protected_state(auth, connector, stage);
    let app = engine::get_base_routes(state.clone(), 1024 * 1024).merge(engine::get_mcp_route(
        state,
        &[],
        1024 * 1024,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    format!("http://{address}")
}

#[tokio::test]
async fn both_eras_authenticate_discovery_and_list_the_allowed_catalog() {
    let client = Client::new();
    let mut payload = claims();
    payload["aud"] = json!(["another", RESOURCE]);
    let token = sign(&payload, FIRST, "first");
    for cache in [true, false] {
        let base = protected(&config(&issuer().await, cache)).await;
        for (modern, discover) in [(true, "server/discover"), (false, "initialize")] {
            for method in [discover, "tools/list"] {
                let request = || post(&client, &base, method, modern);
                let missing = request().send().await.unwrap();
                assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
                let response = request().bearer_auth(&token).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let body: Value = response.json().await.unwrap();
                assert!(body["result"].is_object(), "{body}");
                if method == "tools/list" {
                    assert!(
                        body["result"]["tools"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|tool| tool["name"] == "query_movies")
                    );
                }
            }
        }
    }
}

async fn invalid_token(request: reqwest::RequestBuilder, token: &str) {
    let response = request.bearer_auth(token).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let challenge = response.headers()[WWW_AUTHENTICATE].to_str().unwrap();
    assert!(challenge.contains(METADATA) && challenge.contains(r#"error="invalid_token""#));
    assert!(!challenge.contains(token));
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], -32600);
    assert!(!body.to_string().contains(token));
}

#[tokio::test]
async fn graphql_verification_cannot_warm_a_protected_request() {
    let client = Client::new();
    for cache in [true, false] {
        let base = protected(&config(&issuer().await, cache)).await;
        let mut payload = claims();
        payload.as_object_mut().unwrap().remove("aud");
        let token = sign(&payload, FIRST, "first");
        let graphql = client
            .post(format!("{base}/graphql"))
            .bearer_auth(&token)
            .json(&json!({"query":"{ __typename }"}))
            .send()
            .await
            .unwrap();
        let body: Value = graphql.json().await.unwrap();
        assert_eq!(body["data"]["__typename"], "Query", "{body}");
        for modern in [true, false] {
            invalid_token(post(&client, &base, "tools/list", modern), &token).await;
        }
    }
}

#[tokio::test]
async fn reject_invalid_signatures_and_registration_claims_in_both_eras() {
    let client = Client::new();
    for cache in [true, false] {
        let base = protected(&config(&issuer().await, cache)).await;
        let mut tokens = vec![sign(&claims(), SECOND, "first")];
        let now = jsonwebtoken::get_current_timestamp();
        for (name, value) in [
            ("iss", Some(json!([ISSUER]))),
            ("iss", None),
            ("iss", Some(json!("https://other.example"))),
            ("aud", None),
            ("aud", Some(json!("https://api.example.org/mcp"))),
            ("aud", Some(json!(["other"]))),
            ("exp", None),
            ("exp", Some(json!(now - 1))),
            ("exp", Some(json!(now))),
            ("nbf", Some(json!(now + 60))),
            ("nbf", Some(json!("soon"))),
        ] {
            let mut payload = claims();
            if let Some(value) = value {
                payload[name] = value;
            } else {
                payload.as_object_mut().unwrap().remove(name);
            }
            tokens.push(sign(&payload, FIRST, "first"));
        }
        for token in tokens {
            for modern in [true, false] {
                invalid_token(post(&client, &base, "tools/list", modern), &token).await;
            }
        }
    }
}

#[tokio::test]
async fn read_scope_is_required_even_for_discovery_and_cached_tokens() {
    let client = Client::new();
    for cache in [true, false] {
        let base = protected(&config(&issuer().await, cache)).await;
        for (modern, method) in [(true, "server/discover"), (false, "initialize")] {
            for scope in [
                Some("mokeql:read"),
                None,
                Some("mokeql:reader"),
                Some("mokeql:read"),
            ] {
                let mut payload = claims();
                if let Some(scope) = scope {
                    payload["scope"] = json!(scope);
                } else {
                    payload.as_object_mut().unwrap().remove("scope");
                }
                let response = post(&client, &base, method, modern)
                    .bearer_auth(sign(&payload, FIRST, "first"))
                    .send()
                    .await
                    .unwrap();
                if scope == Some("mokeql:read") {
                    assert_eq!(response.status(), StatusCode::OK);
                } else {
                    insufficient(response, "mokeql:read").await;
                }
            }
        }
    }
}

async fn insufficient(response: reqwest::Response, required: &str) {
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let challenge = response.headers()[WWW_AUTHENTICATE].to_str().unwrap();
    assert!(challenge.contains(METADATA) && challenge.contains(r#"error="insufficient_scope""#));
    assert!(challenge.contains(&format!(r#"scope="{required}""#)));
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        -32600
    );
}

#[tokio::test]
async fn the_resolved_role_needs_both_allowed_membership_and_its_scopes() {
    let client = Client::new();
    for cache in [true, false] {
        let mut auth = config(&issuer().await, cache);
        auth["definition"]["mcpOAuth"]["roleScopes"] = json!([
            {"role":"admin","scope":"movies:read"}, {"role":"user1","scope":"other:read"}
        ]);
        let base = protected(&auth).await;
        let mut payload = claims();
        payload["claims"]["x-mokeql-allowed-roles"] = json!(["admin", "user1", "user2"]);
        payload["scope"] = json!("other:read");
        for modern in [true, false] {
            let send = |role: &str| {
                post(&client, &base, "tools/list", modern)
                    .header("x-mokeql-role", role)
                    .bearer_auth(sign(&payload, FIRST, "first"))
                    .send()
            };
            insufficient(send("admin").await.unwrap(), "mokeql:read movies:read").await;
            insufficient(send("user1").await.unwrap(), "mokeql:read other:read").await;
        }
        payload["scope"] = json!("movies:read mokeql:read");
        let token = sign(&payload, FIRST, "first");
        let request = || post(&client, &base, "tools/list", true).bearer_auth(&token);
        assert_eq!(request().send().await.unwrap().status(), StatusCode::OK);
        insufficient(
            request()
                .header("x-mokeql-role", "user1")
                .send()
                .await
                .unwrap(),
            "mokeql:read other:read",
        )
        .await;
        for role in ["user2", "forbidden"] {
            let denied = request()
                .header("x-mokeql-role", role)
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            assert!(!denied.headers().contains_key(WWW_AUTHENTICATE));
        }
    }
}

#[tokio::test]
async fn origin_and_bearer_transport_precede_session_and_dispatch() {
    let base = protected(&config(&issuer().await, true)).await;
    let client = Client::new();
    let request = || post(&client, &base, "tools/list", true);
    let token = sign(&claims(), FIRST, "first");
    let denied = request()
        .header("origin", "https://bad.example")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(!denied.headers().contains_key(WWW_AUTHENTICATE));
    for attempt in [
        request().header("x-mokeql-auth-mode", "guest"),
        request().header("cookie", format!("jwt={token}")),
    ] {
        let response = attempt.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            !response.headers()[WWW_AUTHENTICATE]
                .to_str()
                .unwrap()
                .contains("error=")
        );
    }
    for attempt in [
        request().bearer_auth(&token).bearer_auth(&token),
        request()
            .bearer_auth(&token)
            .query(&[("access_token", &token)]),
        request().query(&[("access_token", &token)]),
    ] {
        let response = attempt.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(
            response.headers()[WWW_AUTHENTICATE]
                .to_str()
                .unwrap()
                .contains(r#"error="invalid_request""#)
        );
        assert!(!response.text().await.unwrap().contains(&token));
    }
}

// The custom link presets _headers from both authorization and cookie.
#[tokio::test]
async fn calls_do_not_forward_credentials_even_with_header_presets() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let connector = in_process::serve(Router::new().route("/query",axum::routing::post(
        move |headers: axum::http::HeaderMap, Json(query): Json<Value>| async move {
            tx.send((headers,query)).await.unwrap();
            Json(json!([{"rows":[{"__value":{"headers":{},"response":{"token":"fixture","expiry":"later"}}}]}]))
        }
    ))).await;
    let client = Client::new();
    let token = sign(&claims(), FIRST, "first");
    for cache in [true, false] {
        let auth = config(&issuer().await, cache);
        let base = with_connector(&auth, &format!("http://{connector}")).await;
        for modern in [true, false] {
            let response = post(&client, &base, "tools/call", modern)
                .bearer_auth(&token)
                .header("cookie", format!("session={token}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = response.json().await.unwrap();
            assert_eq!(
                body["result"]["structuredContent"]["result"]["token"], "fixture",
                "{body}"
            );
            let (headers, query) = rx.try_recv().unwrap();
            assert!(query["arguments"]["_headers"]["value"].is_object());
            assert!(!headers.contains_key("authorization") && !headers.contains_key("cookie"));
            assert!(!query.to_string().contains(&token));
        }
    }
}

#[tokio::test]
async fn a_signed_but_disallowed_default_role_is_not_a_token_challenge() {
    let base = protected(&config(&issuer().await, true)).await;
    let mut payload = claims();
    payload["claims"]["x-mokeql-allowed-roles"] = json!(["user1"]);
    let response = post(&Client::new(), &base, "tools/list", true)
        .bearer_auth(sign(&payload, FIRST, "first"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!response.headers().contains_key(WWW_AUTHENTICATE));
}

#[tokio::test]
async fn rotation_revokes_the_previous_key_with_or_without_a_token_cache() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let rotated = Arc::new(AtomicBool::new(false));
    let flag = rotated.clone();
    let keys = in_process::serve(Router::new().route(
        "/keys",
        get(move || async move { jwks(flag.load(Ordering::SeqCst)) }),
    ))
    .await;
    let url = format!("http://{keys}/keys");
    let old = sign(&claims(), FIRST, "first");
    let new = sign(&claims(), SECOND, "second");
    let client = Client::new();
    let bases = [
        protected(&config(&url, true)).await,
        protected(&config(&url, false)).await,
    ];
    for base in &bases {
        let response = post(&client, base, "tools/list", true)
            .bearer_auth(&old)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    // The existing JWKS client suppresses unknown-kid refreshes for 10 s.
    rotated.store(true, Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    for base in &bases {
        let response = post(&client, base, "tools/list", false)
            .bearer_auth(&new)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        invalid_token(post(&client, base, "tools/list", true), &old).await;
    }
}

#[tokio::test]
async fn ordinary_modes_do_not_publish_metadata_or_require_oauth() {
    let hook = in_process::serve(Router::new().route(
        "/",
        axum::routing::post(|| async { Json(json!({"x-mokeql-role":"admin"})) }),
    ))
    .await;
    let webhook = json!({"version":"v3","definition":{"mode":{"webhook":{
        "method":"POST","url":{"value":format!("http://{hook}/")}
    }}}});
    let mut jwt = config(&issuer().await, true);
    jwt["definition"]
        .as_object_mut()
        .unwrap()
        .remove("mcpOAuth");
    let mut payload = claims();
    payload.as_object_mut().unwrap().remove("scope");
    payload.as_object_mut().unwrap().remove("aud");
    let client = Client::new();
    for (auth, bearer) in [
        (in_process::noauth_config(), false),
        (webhook.to_string(), false),
        (jwt.to_string(), true),
    ] {
        let address = in_process::start_engine("http://127.0.0.1:1", &auth).await;
        let base = format!("http://{address}");
        let response = client
            .get(format!("{base}/.well-known/oauth-protected-resource/mcp"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let mut request = post(&client, &base, "tools/list", true);
        if bearer {
            request = request.bearer_auth(sign(&payload, FIRST, "first"));
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.json::<Value>().await.unwrap()["result"]["tools"].is_array());
    }
}

// Use a child process so no other test sees a changed environment.
#[test]
fn environment_resource_activates_only_compatible_configuration() {
    const VAR: &str = "MOKEQL_MCP_OAUTH_RESOURCE";
    if std::env::var_os(VAR).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "environment_resource_activates_only_compatible_configuration",
            ])
            .env(VAR, "https://api.example.org/mcp")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let resolve = |auth: &str| {
        engine::resolve_metadata(
            include_str!("mokeql_names/metadata.json"),
            auth,
            &metadata_resolve::configuration::Configuration::default(),
        )
    };
    let mut auth = config("https://issuer.example.org/keys", true);
    assert!(resolve(&auth.to_string()).is_err());
    assert!(resolve(&in_process::noauth_config()).is_err());
    auth["definition"]
        .as_object_mut()
        .unwrap()
        .remove("mcpOAuth");
    let (_, resolved) = resolve(&auth.to_string()).unwrap();
    assert_eq!(
        resolved.mcp_oauth().unwrap().0.resource,
        "https://api.example.org/mcp"
    );
}

#[tokio::test]
async fn public_jwks_cannot_supply_a_shared_signing_secret() {
    let fixture = b"public test material";
    let keys = in_process::serve(Router::new().route("/keys",get(move || async move {
        Json(json!({"keys":[{"kty":"oct","alg":"HS256","kid":"shared","k":URL_SAFE_NO_PAD.encode(fixture)}]}))
    }))).await;
    let base = protected(&config(&format!("http://{keys}/keys"), true)).await;
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("shared".into());
    let token = encode(&header, &claims(), &EncodingKey::from_secret(fixture)).unwrap();
    invalid_token(post(&Client::new(), &base, "tools/list", true), &token).await;
}

#[tokio::test]
async fn unavailable_keys_do_not_prompt_clients_to_renew_credentials() {
    let keys =
        in_process::serve(Router::new().route("/keys", get(|| async { StatusCode::BAD_GATEWAY })))
            .await;
    let base = protected(&config(&format!("http://{keys}/keys"), true)).await;
    let token = sign(&claims(), FIRST, "first");
    for modern in [true, false] {
        let response = post(&Client::new(), &base, "tools/list", modern)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!response.headers().contains_key(WWW_AUTHENTICATE));
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], -32603);
        assert!(!body.to_string().contains(&token));
    }
}

#[tokio::test]
async fn protected_discovery_keeps_the_principal_private_on_hits_and_misses() {
    let auth = config(&issuer().await, true);
    let (_, mut resolved) = engine::resolve_metadata(
        include_str!("mokeql_names/metadata.json"),
        &config("https://issuer.example.org/keys", true).to_string(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    *resolved.unbound_auth_config_mut().unwrap() = serde_json::from_value(auth.clone()).unwrap();
    let client = Client::new();
    let base = protected(&auth).await;
    let mut payload = claims();
    let mut original = None;
    for subject in [None, Some("opaque-reader"), Some("another-reader")] {
        if let Some(value) = subject {
            payload["sub"] = json!(value);
        }
        let token = sign(&payload, FIRST, "first");
        for _ in 0..2 {
            let (auth, _) = resolved
                .authenticate_mcp(
                    &client,
                    &token,
                    &axum::http::HeaderMap::new(),
                    |_, _| Ok(()),
                )
                .await
                .unwrap();
            assert_eq!(
                auth.identity.principal().map(|p| (p.issuer(), p.subject())),
                subject.map(|s| (ISSUER, s))
            );
        }
        let response = post(&client, &base, "tools/list", true)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let etag = response.headers()["etag"].clone();
        let list = (etag, response.bytes().await.unwrap());
        assert_eq!(original.get_or_insert_with(|| list.clone()), &list);
        let spoof = post(&client, &base, "tools/list", true)
            .bearer_auth(&token)
            .header("x-mokeql-principal", "forged")
            .send()
            .await
            .unwrap();
        // Protected session resolution converts every rejection to forbidden.
        assert_eq!(spoof.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn protected_discovery_and_calls_require_entitlements_even_on_verification_hits() {
    struct AllowOneToken([u8; 32]);
    impl EntitlementResolver for AllowOneToken {
        fn resolve(&self, lookup: Lookup<'_>) -> Resolution<'_> {
            let allowed = lookup.marker == Some(TokenMarker::Jwt(self.0))
                && lookup.principal.subject() == "member";
            Box::pin(async move {
                if !allowed {
                    return Err(Denied::Invalid);
                }
                Ok([("x-mokeql-projects".parse().unwrap(), json!([7]))].into())
            })
        }
    }
    let auth = config(&issuer().await, true);
    let mut payload = claims();
    let missing = sign(&payload, FIRST, "first");
    payload["sub"] = json!("member");
    let allowed = sign(&payload, FIRST, "first");
    payload["nonce"] = json!("new");
    let denied = sign(&payload, FIRST, "first");
    let stage = EntitlementStage::new(
        1,
        ["x-mokeql-projects"],
        AllowOneToken(authn_jwt::auth::token_digest(&allowed)),
    )
    .unwrap();
    let base = serve_protected(&auth, "http://127.0.0.1:1", Some(stage)).await;
    let client = Client::new();
    for method in ["server/discover", "tools/list", "tools/call"] {
        for token in [&missing, &denied] {
            let response = post(&client, &base, method, true)
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let body = response.text().await.unwrap();
            assert!(!body.contains("member") && !body.contains(token));
        }
    }
    payload["scope"] = json!("other:read");
    let under_scoped = sign(&payload, FIRST, "first");
    let response = post(&client, &base, "tools/list", true)
        .bearer_auth(under_scoped)
        .send()
        .await
        .unwrap();
    insufficient(response, "mokeql:read").await;
    let list = |base: &str| post(&client, base, "tools/list", true).bearer_auth(&allowed);
    let before = list(&protected(&auth).await)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    for _ in 0..2 {
        let response = list(&base).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.bytes().await.unwrap(), before);
    }
}

#[tokio::test]
async fn owner_uses_only_the_resource_verified_bearer_after_scope_and_header_stripping() {
    use axum::{
        Extension,
        body::Body,
        http::{HeaderMap, Request},
    };
    use engine::owner::{self, Authority, Credential, Lifetime, Principal, Signal};
    use std::{
        sync::Arc,
        time::{Duration, SystemTime},
    };
    use tower::ServiceExt as _;

    struct Issuer([u8; 32], Signal);
    impl Authority for Issuer {
        fn lookup(&self, principal: &Principal, marker: &[u8; 32]) -> Option<Lifetime> {
            assert_eq!(
                (principal.issuer(), principal.subject()),
                (ISSUER, "member")
            );
            assert_eq!(*marker, self.0);
            Some(Lifetime::token(self.1.clone()))
        }
    }

    let mut payload = claims();
    payload["sub"] = json!("member");
    let token = sign(&payload, FIRST, "first");
    let (revoke, signal) = Signal::new(SystemTime::now() + Duration::from_secs(120));
    let state = protected_state(&config(&issuer().await, true), "http://127.0.0.1:1", None);
    let app = owner::route(
        state,
        &[],
        4096,
        Arc::new(Issuer(authn_jwt::auth::token_digest(&token), signal)),
        |headers: HeaderMap, owner: Option<Extension<Credential>>| async move {
            assert!(!headers.contains_key("authorization"));
            if owner.is_some() {
                StatusCode::OK
            } else {
                StatusCode::NO_CONTENT
            }
        },
    );
    let send = |token: &str| {
        app.clone().oneshot(
            Request::post("/mcp")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    for _ in 0..2 {
        assert_eq!(send(&token).await.unwrap().status(), StatusCode::OK);
    }
    payload["scope"] = json!("");
    assert_eq!(
        send(&sign(&payload, FIRST, "first"))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    revoke.close();
    assert_eq!(send(&token).await.unwrap().status(), StatusCode::NO_CONTENT);
}
