//! The verified-token and JWKS caches through the request path (#156): what
//! `auth::authenticate_request` serves from the cache and what it never
//! caches. The cache's own rules (lifetime, `nbf`, the byte cap) are tested
//! in `verified_token_cache.rs`.

use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use jsonwebkey as jwk;
use jsonwebtoken::{self as jwt, EncodingKey};
use serde_json::{Value, json};

use crate::auth::authenticate_request;
use crate::jwt::{AudienceValidationMode, JWTConfig};

const MODE: AudienceValidationMode = AudienceValidationMode::Optional;

fn claims(exp: Option<u64>) -> Value {
    let mut claims = json!({
        "sub": "1",
        (mokeql_brand::JWT_DEFAULT_NAMESPACE): {
            (mokeql_brand::JWT_DEFAULT_ROLE_CLAIM): "user",
            (mokeql_brand::JWT_ALLOWED_ROLES_CLAIM): ["user"],
            "x-mokeql-user-id": "1"
        }
    });
    if let Some(exp) = exp {
        claims["exp"] = json!(exp);
    }
    claims
}

fn an_hour_from_now() -> u64 {
    jwt::get_current_timestamp() + 3600
}

fn hs256_token(secret: &str, claims: &Value) -> String {
    jwt::encode(
        &jwt::Header::new(jwt::Algorithm::HS256),
        claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap()
}

fn config(key: &Value, cache: Option<Value>) -> JWTConfig {
    let mut config = json!({
        "key": key,
        "tokenLocation": { "type": "BearerAuthorization" },
        "claimsConfig": {
            "namespace": {
                "claimsFormat": "Json",
                "location": format!("/{}", mokeql_brand::JWT_DEFAULT_NAMESPACE)
            }
        }
    });
    if let Some(cache) = cache {
        config["verifiedTokenCache"] = cache;
    }
    serde_json::from_value(config).unwrap()
}

fn fixed_hs256(secret: &str) -> JWTConfig {
    config(
        &json!({ "fixed": { "algorithm": "HS256", "key": { "value": secret } } }),
        None,
    )
}

fn headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    headers
}

async fn verifies(config: &JWTConfig, token: &str) -> bool {
    authenticate_request(
        &reqwest::Client::new(),
        config,
        &headers(token),
        None,
        MODE,
        false,
    )
    .await
    .is_ok()
}

fn is_cached(config: &JWTConfig, token: &str) -> bool {
    let tokens = &config.state().tokens;
    tokens
        .get(
            tokens.key(token, MODE as u8).as_ref(),
            jwt::get_current_timestamp(),
        )
        .is_some()
}

#[tokio::test]
async fn a_verified_token_is_cached_and_served_again() {
    let config = fixed_hs256("secret-a");
    let token = hs256_token("secret-a", &claims(Some(an_hour_from_now())));
    assert!(!is_cached(&config, &token));
    assert!(verifies(&config, &token).await);
    assert!(is_cached(&config, &token));
    assert!(verifies(&config, &token).await);
}

#[tokio::test]
async fn a_token_that_differs_by_one_byte_is_verified_in_full_and_fails() {
    let config = fixed_hs256("secret-a");
    let token = hs256_token("secret-a", &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token).await);
    let mut tampered = token.into_bytes();
    let last = tampered.len() - 2;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    assert!(!is_cached(&config, &tampered));
    assert!(!verifies(&config, &tampered).await);
    assert!(!is_cached(&config, &tampered));
}

#[tokio::test]
async fn failures_are_never_cached() {
    let config = fixed_hs256("secret-a");
    let wrong_key = hs256_token("secret-b", &claims(Some(an_hour_from_now())));
    let expired = hs256_token("secret-a", &claims(Some(1_000_000_000)));
    for token in [wrong_key, expired] {
        assert!(!verifies(&config, &token).await);
        assert!(!is_cached(&config, &token));
        assert!(!verifies(&config, &token).await);
    }
}

#[tokio::test]
async fn a_token_without_exp_is_never_cached() {
    let config = fixed_hs256("secret-a");
    let token = hs256_token("secret-a", &claims(None));
    // Rejected today (exp is required); either way it is not cached.
    let _ = verifies(&config, &token).await;
    assert!(!is_cached(&config, &token));
}

#[tokio::test]
async fn the_off_switch_caches_nothing() {
    let config = config(
        &json!({ "fixed": { "algorithm": "HS256", "key": { "value": "secret-a" } } }),
        Some(json!({ "enabled": false })),
    );
    let token = hs256_token("secret-a", &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token).await);
    assert!(verifies(&config, &token).await);
    assert!(!is_cached(&config, &token));
}

#[tokio::test]
async fn the_settings_parse_and_a_zero_cap_turns_the_cache_off() {
    let config = config(
        &json!({ "fixed": { "algorithm": "HS256", "key": { "value": "secret-a" } } }),
        Some(json!({ "maxLifetime": 10, "maxBytes": 0 })),
    );
    let token = hs256_token("secret-a", &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token).await);
    assert!(!is_cached(&config, &token));
}

#[tokio::test]
async fn a_changed_fixed_key_starts_with_an_empty_cache() {
    let old = fixed_hs256("secret-a");
    let token = hs256_token("secret-a", &claims(Some(an_hour_from_now())));
    old.prepare();
    assert!(verifies(&old, &token).await);
    assert!(is_cached(&old, &token));
    // The config loaded again with another key, or a copy of it changed.
    let reloaded = fixed_hs256("secret-b");
    let mut changed = old.clone();
    changed.key = reloaded.key.clone();
    for config in [&reloaded, &changed] {
        assert!(!is_cached(config, &token));
        assert!(!verifies(config, &token).await);
    }
}

#[tokio::test]
async fn clearing_drops_every_verified_token() {
    let config = fixed_hs256("secret-a");
    let token = hs256_token("secret-a", &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token).await);
    config.clear_verified_tokens();
    assert!(!is_cached(&config, &token));
}

fn es256_key(kid: &str) -> jwk::JsonWebKey {
    let mut key = jwk::JsonWebKey::new(jwk::Key::generate_p256());
    key.set_algorithm(jwk::Algorithm::ES256).unwrap();
    key.key_id = Some(kid.to_string());
    key
}

fn es256_token(key: &jwk::JsonWebKey, claims: &Value) -> String {
    let mut header = jwt::Header::new(jwt::Algorithm::ES256);
    header.kid.clone_from(&key.key_id);
    jwt::encode(
        &header,
        claims,
        &EncodingKey::from_ec_pem(key.key.to_pem().as_bytes()).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_removed_kid_invalidates_what_it_verified() {
    let mut server = mockito::Server::new_async().await;
    let key_1 = es256_key("kid-1");
    let key_2 = es256_key("kid-2");
    let serve = |server: &mut mockito::Server, keys: Value| {
        server
            .mock("GET", "/jwks")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "keys": keys }).to_string())
            .expect(1)
            .create()
    };
    let first = serve(&mut server, json!([key_1]));
    let config = config(
        &json!({ "jwkFromUrl": format!("{}/jwks", server.url()) }),
        None,
    );

    let token_1 = es256_token(&key_1, &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token_1).await);
    assert!(is_cached(&config, &token_1));
    // Served from the cache: no second fetch.
    assert!(verifies(&config, &token_1).await);
    first.assert();

    // The issuer rotates: kid-1 removed, kid-2 added. A token with kid-2
    // makes MokeQL refresh (past the unknown-kid interval).
    first.remove();
    let second = serve(&mut server, json!([key_2]));
    config.state().jwks.forget_last_attempt();
    let token_2 = es256_token(&key_2, &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token_2).await);
    second.assert();

    // What kid-1 verified is gone, and kid-1 no longer verifies.
    assert!(!is_cached(&config, &token_1));
    assert!(!verifies(&config, &token_1).await);
    assert!(is_cached(&config, &token_2));
}

#[tokio::test]
async fn an_added_kid_keeps_what_the_others_verified() {
    let mut server = mockito::Server::new_async().await;
    let key_1 = es256_key("kid-1");
    let key_2 = es256_key("kid-2");
    let first = server
        .mock("GET", "/jwks")
        .with_status(200)
        .with_body(json!({ "keys": [key_1] }).to_string())
        .create();
    let config = config(
        &json!({ "jwkFromUrl": format!("{}/jwks", server.url()) }),
        None,
    );
    let token_1 = es256_token(&key_1, &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token_1).await);

    first.remove();
    let _second = server
        .mock("GET", "/jwks")
        .with_status(200)
        .with_body(json!({ "keys": [key_1, key_2] }).to_string())
        .create();
    config.state().jwks.forget_last_attempt();
    let token_2 = es256_token(&key_2, &claims(Some(an_hour_from_now())));
    assert!(verifies(&config, &token_2).await);
    assert!(is_cached(&config, &token_1));
    assert!(is_cached(&config, &token_2));
}

#[tokio::test]
async fn an_unknown_kid_soon_after_a_fetch_fails_without_another_fetch() {
    let mut server = mockito::Server::new_async().await;
    let key_1 = es256_key("kid-1");
    let made_up = es256_key("kid-made-up");
    let jwks = server
        .mock("GET", "/jwks")
        .with_status(200)
        .with_body(json!({ "keys": [key_1] }).to_string())
        .expect(1)
        .create();
    let config = config(
        &json!({ "jwkFromUrl": format!("{}/jwks", server.url()) }),
        None,
    );
    assert!(
        verifies(
            &config,
            &es256_token(&key_1, &claims(Some(an_hour_from_now())))
        )
        .await
    );
    for _ in 0..5 {
        assert!(
            !verifies(
                &config,
                &es256_token(&made_up, &claims(Some(an_hour_from_now())))
            )
            .await
        );
    }
    jwks.assert();
}

#[tokio::test]
async fn the_last_good_keys_verify_while_a_refresh_fails() {
    let mut server = mockito::Server::new_async().await;
    let key_1 = es256_key("kid-1");
    let first = server
        .mock("GET", "/jwks")
        .with_status(200)
        .with_body(json!({ "keys": [key_1] }).to_string())
        .expect(1)
        .create();
    let config = config(
        &json!({ "jwkFromUrl": format!("{}/jwks", server.url()) }),
        None,
    );
    let token = |n: u64| es256_token(&key_1, &claims(Some(an_hour_from_now() + n)));
    assert!(verifies(&config, &token(0)).await);
    first.assert();
    first.remove();

    // The keys go stale and the URL starts failing.
    let failing = server
        .mock("GET", "/jwks")
        .with_status(500)
        .expect(1)
        .create();
    config.state().jwks.make_stale();
    config.state().jwks.forget_last_attempt();
    // A token not in the verified-token cache, so it needs the keys: the
    // refresh fails and the last good keys verify it.
    assert!(verifies(&config, &token(1)).await);
    // Less than 10 s after that failure: no fetch, the stale keys verify.
    assert!(verifies(&config, &token(2)).await);
    failing.assert();
}

#[tokio::test]
async fn requests_waiting_for_a_failing_first_fetch_share_it() {
    let mut server = mockito::Server::new_async().await;
    let failing = server
        .mock("GET", "/jwks")
        .with_status(500)
        .expect(1)
        .create();
    let config = config(
        &json!({ "jwkFromUrl": format!("{}/jwks", server.url()) }),
        None,
    );
    let key_1 = es256_key("kid-1");
    let tokens: Vec<String> = (0..4)
        .map(|n| es256_token(&key_1, &claims(Some(an_hour_from_now() + n))))
        .collect();
    let (a, b, c) = tokio::join!(
        verifies(&config, &tokens[0]),
        verifies(&config, &tokens[1]),
        verifies(&config, &tokens[2]),
    );
    assert!(!a && !b && !c);
    // Nor does a request less than 10 s later fetch again.
    assert!(!verifies(&config, &tokens[3]).await);
    failing.assert();
}
