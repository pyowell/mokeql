//! MokeQL's names, end to end through the engine's own router: a request
//! selects its role with the `x-mokeql-role` header, a JWT authenticates with
//! the `x-mokeql-default-role` and `x-mokeql-allowed-roles` claims, the
//! `X-MokeQL-Auth-Mode` header picks an alternative auth mode, and requests to
//! a data connector carry `x-mokeql-connector-name`. The upstream spellings
//! select nothing and authenticate nothing, and the engine sends none of
//! them: there are no aliases (docs/adr/0003-x-mokeql-headers-only.md).
//!
//! The names are spelled out here rather than taken from `mokeql-brand`, so a
//! change to a constant that clients would notice fails this test. Only the
//! router is built with `mokeql_brand::AUTH_MODE_HEADER`, as the binary is by
//! default; a test of the binary's `--help` checks that default.
//!
//! Needs no services. Most tests only introspect the query root each role
//! sees (`notes` for `user`; `notes` and `articles` for `editor`), so the data
//! connector in `mokeql_names/metadata.json` is never called; the connector
//! header test serves that connector from this process.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderName, Request, StatusCode, header};
use axum::routing::post;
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

const METADATA: &str = include_str!("mokeql_names/metadata.json");

const AUTH_CONFIG: &str = include_str!("mokeql_names/auth_config.json");

/// The header a token goes in.
const AUTHORIZATION: &str = "authorization";

const QUERY_ROOT_FIELDS: &str = "{ __schema { queryType { fields { name } } } }";

/// The engine's router, as the binary serves it, on the test metadata with
/// JWT authentication.
fn router() -> axum::Router {
    router_on(METADATA, AUTH_CONFIG)
}

/// The engine's router, as the binary serves it by default, on `metadata`
/// with `auth_config`.
fn router_on(metadata: &str, auth_config: &str) -> axum::Router {
    let configuration = metadata_resolve::configuration::Configuration::default();
    let (metadata, auth_config) = engine::resolve_metadata(metadata, auth_config, &configuration)
        .expect("the test metadata and auth config resolve");
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_string(),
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

/// Posts the GraphQL `query` to `router` with `headers`. Returns the status
/// and the body.
async fn post_graphql(
    router: axum::Router,
    query: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/graphql")
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request
        .body(Body::from(json!({ "query": query }).to_string()))
        .expect("the request builds");
    // What `into_make_service_with_connect_info` adds when the binary serves.
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));

    let response = router.oneshot(request).await.expect("the router answers");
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

/// Posts the query-root introspection query with `token` and, if given, the
/// header `role_header` set to `role`. Returns the status and the body.
async fn introspect(token: &str, role_header: Option<(&str, &str)>) -> (StatusCode, Value) {
    let authorization = format!("Bearer {token}");
    let mut headers = vec![(AUTHORIZATION, authorization.as_str())];
    headers.extend(role_header);
    post_graphql(router(), QUERY_ROOT_FIELDS, &headers).await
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

/// `mokeql_names/auth_config.json` (JWT) with one alternative mode, `guest`:
/// no authentication, as `editor`.
fn auth_config_with_guest_mode() -> String {
    let mut config: Value = serde_json::from_str(AUTH_CONFIG).expect("the auth config is JSON");
    config["definition"]["alternativeModes"] = json!([{
        "identifier": "guest",
        "config": { "noAuth": { "role": "editor", "sessionVariables": {} } }
    }]);
    config.to_string()
}

/// The binary's `--help`, with `AUTH_MODE_HEADER` unset so the default shows.
fn engine_help() -> String {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_engine"))
        .arg("--help")
        .env_remove("AUTH_MODE_HEADER")
        .output()
        .expect("the engine binary runs");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).expect("the help is UTF-8")
}

#[test]
fn the_binary_defaults_the_auth_mode_header_to_x_mokeql_auth_mode() {
    let help = engine_help();
    assert!(help.contains("[default: X-MokeQL-Auth-Mode]"), "{help}");
    let upstream_header = format!("{UPSTREAM_PREFIX}auth-mode");
    assert!(!help.to_lowercase().contains(&upstream_header), "{help}");
}

#[tokio::test]
async fn the_x_mokeql_auth_mode_header_picks_the_alternative_mode() {
    let router = router_on(METADATA, &auth_config_with_guest_mode());
    let (status, body) = post_graphql(
        router,
        QUERY_ROOT_FIELDS,
        &[("X-MokeQL-Auth-Mode", "guest")],
    )
    .await;
    // `guest` runs as `editor`, with no token.
    assert_eq!(root_fields(status, &body), ["articles", "notes"]);
}

#[tokio::test]
async fn the_upstream_auth_mode_header_does_not_pick_the_alternative_mode() {
    let router = router_on(METADATA, &auth_config_with_guest_mode());
    let mode_header = format!("{UPSTREAM_PREFIX}auth-mode");
    let authorization = format!("Bearer {}", token(MOKEQL_PREFIX));
    let (status, body) = post_graphql(
        router,
        QUERY_ROOT_FIELDS,
        &[
            (mode_header.as_str(), "guest"),
            (AUTHORIZATION, authorization.as_str()),
        ],
    )
    .await;
    // The default mode, JWT, with the token's default role `user`, not `guest`.
    assert_eq!(root_fields(status, &body), ["notes"]);
}

/// The headers of every request the connector served.
type Received = Arc<Mutex<Vec<HeaderMap>>>;

/// Serves the test metadata's connector `db` from this process: it records
/// the headers of each `/query` and returns no rows. Returns its URL.
async fn start_connector(received: Received) -> String {
    async fn query(State(received): State<Received>, headers: HeaderMap) -> axum::Json<Value> {
        received.lock().expect("the lock").push(headers);
        axum::Json(json!([{ "rows": [] }]))
    }
    let app = axum::Router::new()
        .route("/query", post(query))
        .with_state(received);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the connector");
    let address = listener.local_addr().expect("connector address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}")
}

/// The test metadata with the URL of its connector `db` replaced.
fn metadata_with_connector_url(url: &str) -> String {
    let mut metadata: Value = serde_json::from_str(METADATA).expect("the metadata is JSON");
    for subgraph in metadata["subgraphs"].as_array_mut().into_iter().flatten() {
        for object in subgraph["objects"].as_array_mut().into_iter().flatten() {
            if object["kind"] == "DataConnectorLink" && object["definition"]["name"] == "db" {
                object["definition"]["url"] = json!({ "singleUrl": { "value": url } });
            }
        }
    }
    metadata.to_string()
}

#[tokio::test]
async fn connector_requests_carry_x_mokeql_connector_name_and_no_upstream_header() {
    let received = Received::default();
    let url = start_connector(received.clone()).await;
    let router = router_on(&metadata_with_connector_url(&url), AUTH_CONFIG);
    let authorization = format!("Bearer {}", token(MOKEQL_PREFIX));
    let (status, body) = post_graphql(
        router,
        "{ notes { id } }",
        &[(AUTHORIZATION, authorization.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "data": { "notes": [] } }));

    let received = received.lock().expect("the lock").clone();
    let [headers] = received.as_slice() else {
        panic!("one connector request expected, got {received:?}");
    };
    // `<subgraph>:<connector>`.
    assert_eq!(
        headers
            .get(format!("{MOKEQL_PREFIX}connector-name"))
            .map(|value| value.to_str().expect("an ASCII value")),
        Some("default:db"),
        "{headers:?}"
    );
    // The NDC protocol's own version header (`ndc_models::VERSION_HEADER_NAME`,
    // defined by the NDC spec, which connectors read to check the version) is
    // the one upstream-prefixed name the engine still sends: renaming or
    // dropping it is an open question on #16, outside this rename.
    let upstream: Vec<&str> = headers
        .keys()
        .map(HeaderName::as_str)
        .filter(|name| name.starts_with(UPSTREAM_PREFIX))
        .filter(|name| !name.eq_ignore_ascii_case(ndc_models::VERSION_HEADER_NAME))
        .collect();
    assert!(upstream.is_empty(), "{upstream:?} in {headers:?}");
}
