//! MokeQL's role names, end to end through the engine's own router: a request
//! selects its role with the `x-mokeql-role` header, and a JWT authenticates
//! with the `x-mokeql-default-role` and `x-mokeql-allowed-roles` claims. The
//! upstream spellings select nothing and authenticate nothing: there are no
//! aliases (docs/adr/0003-x-mokeql-headers-only.md).
//!
//! The names are spelled out here rather than taken from `mokeql-brand`, so a
//! change to a constant that clients would notice fails this test.
//!
//! Needs no services. The test only introspects the query root each role
//! sees (`notes` for `user`; `notes` and `articles` for `editor`), so the
//! data connector in `mokeql_names/metadata.json` is never called.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::{Value, json};
use tower::ServiceExt;

/// The prefix MokeQL's names have.
const MOKEQL_PREFIX: &str = "x-mokeql-";

/// The prefix upstream's names have; MokeQL accepts none of them.
const UPSTREAM_PREFIX: &str = "x-hasura-";

/// The HS256 key in `mokeql_names/auth_config.json`.
const JWT_KEY: &str = "mokeql-names-test-secret";

const QUERY_ROOT_FIELDS: &str = "{ __schema { queryType { fields { name } } } }";

/// The engine's router, as the binary serves it, on the test metadata with
/// JWT authentication.
fn router() -> axum::Router {
    let configuration = metadata_resolve::configuration::Configuration::default();
    let (metadata, auth_config) = engine::resolve_metadata(
        include_str!("mokeql_names/metadata.json"),
        include_str!("mokeql_names/auth_config.json"),
        &configuration,
    )
    .expect("the test metadata and auth config resolve");
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        metadata,
        "x-mokeql-auth-mode".to_string(),
        1_000_000,
    )
    .expect("the engine state builds");
    engine::get_base_routes(state, 1_000_000)
}

/// A JWT whose `/claims` object has the default role `user` and the allowed
/// roles `user` and `editor`, under claim names starting with `prefix`.
fn token(prefix: &str) -> String {
    let mut role_claims = serde_json::Map::new();
    role_claims.insert(format!("{prefix}default-role"), json!("user"));
    role_claims.insert(format!("{prefix}allowed-roles"), json!(["user", "editor"]));
    let claims = json!({
        "sub": "1",
        "iat": 1_700_000_000_u64,
        "exp": 4_102_444_800_u64,
        "claims": role_claims,
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_KEY.as_bytes()),
    )
    .expect("the test JWT encodes")
}

/// Posts the query-root introspection query with `token` and, if given, the
/// header `role_header` set to `role`. Returns the status and the body.
async fn introspect(token: &str, role_header: Option<(&str, &str)>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/graphql")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some((name, role)) = role_header {
        request = request.header(name, role);
    }
    let mut request = request
        .body(Body::from(
            json!({ "query": QUERY_ROOT_FIELDS }).to_string(),
        ))
        .expect("the request builds");
    // What `into_make_service_with_connect_info` adds when the binary serves.
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));

    let response = router().oneshot(request).await.expect("the router answers");
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    let body = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
    (status, body)
}

/// The sorted names of the query root fields in a successful response.
fn root_fields(status: StatusCode, body: &Value) -> Vec<String> {
    assert_eq!(status, StatusCode::OK, "{body}");
    let fields = body["data"]["__schema"]["queryType"]["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("no query root fields in {body}"));
    let mut names: Vec<String> = fields
        .iter()
        .map(|field| field["name"].as_str().expect("a field name").to_string())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn the_x_mokeql_role_header_selects_the_role() {
    let role_header = format!("{MOKEQL_PREFIX}role");
    let (status, body) = introspect(&token(MOKEQL_PREFIX), Some((&role_header, "editor"))).await;
    assert_eq!(root_fields(status, &body), ["articles", "notes"]);
}

#[tokio::test]
async fn without_a_role_header_the_default_role_claim_applies() {
    let (status, body) = introspect(&token(MOKEQL_PREFIX), None).await;
    assert_eq!(root_fields(status, &body), ["notes"]);
}

#[tokio::test]
async fn the_upstream_role_header_does_not_select_the_role() {
    let role_header = format!("{UPSTREAM_PREFIX}role");
    let (status, body) = introspect(&token(MOKEQL_PREFIX), Some((&role_header, "editor"))).await;
    // Still the default role, `user`: the header is not the role header.
    assert_eq!(root_fields(status, &body), ["notes"]);
}

#[tokio::test]
async fn the_x_mokeql_role_header_is_checked_against_the_allowed_roles_claim() {
    let role_header = format!("{MOKEQL_PREFIX}role");
    let (status, body) = introspect(&token(MOKEQL_PREFIX), Some((&role_header, "intruder"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn a_jwt_with_only_upstream_role_claims_does_not_authenticate() {
    let role_header = format!("{MOKEQL_PREFIX}role");
    for role in [None, Some((role_header.as_str(), "user"))] {
        let (status, body) = introspect(&token(UPSTREAM_PREFIX), role).await;
        assert!(!status.is_success(), "{status}: {body}");
        assert!(body["data"].is_null(), "{body}");
        // Refused for the missing claim, not for some other fault.
        let message = body["errors"][0]["message"].as_str().unwrap_or_default();
        assert!(message.contains("x-mokeql-default-role"), "{body}");
    }
}
