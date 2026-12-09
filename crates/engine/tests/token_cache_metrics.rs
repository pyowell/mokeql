//! `GET /metrics` reports the verified-token cache's counters (#166),
//! through the engine's own router: a JWT's first request misses and stores
//! it, the second hits.
//!
//! Needs no services: the requests only introspect the query root, so the
//! data connector of `mokeql_names/metadata.json` is never called. The
//! counters are the process's totals, and this binary has one test, so they
//! are this test's alone.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::json;
use tower::ServiceExt;

const METADATA: &str = include_str!("mokeql_names/metadata.json");

/// JWT authentication with the HS256 key below.
const AUTH_CONFIG: &str = include_str!("mokeql_names/auth_config.json");
const JWT_KEY: &str = "mokeql-names-test-secret";

fn router() -> axum::Router {
    let configuration = metadata_resolve::configuration::Configuration::default();
    let (metadata, auth_config) = engine::resolve_metadata(METADATA, AUTH_CONFIG, &configuration)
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

/// A token for the role `user`, expiring in 2100: the cache keeps it.
fn token() -> String {
    let claims = json!({
        "sub": "1",
        "exp": 4_102_444_800_u64,
        "claims": {
            "x-mokeql-default-role": "user",
            "x-mokeql-allowed-roles": ["user"],
        },
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_KEY.as_bytes()),
    )
    .expect("the test JWT encodes")
}

async fn send(router: &axum::Router, request: Request<Body>) -> (StatusCode, String, String) {
    let mut request = request;
    // What `into_make_service_with_connect_info` adds when the binary serves.
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    (
        status,
        content_type,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

/// The value of the sample `name` (with its labels) in a `/metrics` text.
fn sample(text: &str, name: &str) -> u64 {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' ')?.parse().ok())
        .unwrap_or_else(|| panic!("no sample {name} in:\n{text}"))
}

#[tokio::test]
async fn metrics_count_a_tokens_miss_insert_and_hit() {
    let router = router();
    let metrics = || {
        Request::builder()
            .uri("/metrics")
            .body(Body::empty())
            .expect("the request builds")
    };
    let (status, content_type, before) = send(&router, metrics()).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert!(content_type.starts_with("text/plain"), "{content_type}");

    let authorization = format!("Bearer {}", token());
    for _ in 0..2 {
        let request = Request::builder()
            .method("POST")
            .uri("/graphql")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, &authorization)
            .body(Body::from(
                json!({ "query": "{ __schema { queryType { name } } }" }).to_string(),
            ))
            .expect("the request builds");
        let (status, _, body) = send(&router, request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("\"errors\""), "{body}");
    }

    let (_, _, after) = send(&router, metrics()).await;
    let delta = |name: &str| sample(&after, name) - sample(&before, name);
    assert_eq!(
        delta("mokeql_jwt_verified_token_cache_misses_total"),
        1,
        "{after}"
    );
    assert_eq!(
        delta("mokeql_jwt_verified_token_cache_inserts_total"),
        1,
        "{after}"
    );
    assert_eq!(
        delta("mokeql_jwt_verified_token_cache_hits_total"),
        1,
        "{after}"
    );
    for cause in ["size", "expiry", "key_change"] {
        let name = format!(r#"mokeql_jwt_verified_token_cache_evictions_total{{cause="{cause}"}}"#);
        assert_eq!(delta(&name), 0, "{after}");
    }
    assert_eq!(
        sample(&after, "mokeql_jwt_verified_token_cache_max_bytes"),
        32 * 1024 * 1024,
        "one cache, the JWT mode's, at its default cap"
    );
    // Gauges are there (moka updates them as its pending work runs).
    sample(&after, "mokeql_jwt_verified_token_cache_entries");
    sample(&after, "mokeql_jwt_verified_token_cache_weighed_bytes");
}
