//! The verified-token and JWKS caches through the request path (#156): what
//! `auth::authenticate_request` serves from the cache and what it never
//! caches. The cache's own rules (lifetime, `nbf`, the byte cap) are tested
//! in `verified_token_cache.rs`. At the end, `nbf` with the `exp` leeway on
//! both paths, the cache off and on (#159).

use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use jsonwebkey as jwk;
use jsonwebtoken::{self as jwt, EncodingKey};
use serde_json::{Value, json};

use crate::auth::authenticate_request;
use crate::jwt::{AudienceValidationMode, Error, JWTConfig};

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

async fn authenticate(config: &JWTConfig, token: &str) -> Result<(), Error> {
    authenticate_request(
        &reqwest::Client::new(),
        config,
        &headers(token),
        None,
        MODE,
        false,
    )
    .await
    .map(|_identity| ())
}

async fn verifies(config: &JWTConfig, token: &str) -> bool {
    authenticate(config, token).await.is_ok()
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

/// Claims with an `exp` an hour ahead and the given `nbf`.
fn claims_with_nbf(nbf: Option<u64>) -> Value {
    let mut claims = claims(Some(an_hour_from_now()));
    if let Some(nbf) = nbf {
        claims["nbf"] = json!(nbf);
    }
    claims
}

/// The HS256 config with the cache off (the uncached path) and on, each with
/// the given `allowedSkew`, and whether its cache is on.
fn nbf_configs(allowed_skew: Option<u64>) -> [(bool, JWTConfig); 2] {
    let key = json!({ "fixed": { "algorithm": "HS256", "key": { "value": "secret-a" } } });
    let mut off = config(&key, Some(json!({ "enabled": false })));
    let mut on = config(&key, None);
    off.allowed_skew = allowed_skew;
    on.allowed_skew = allowed_skew;
    [(false, off), (true, on)]
}

async fn rejected_as_immature(config: &JWTConfig, token: &str) -> bool {
    matches!(
        authenticate(config, token).await,
        Err(Error::JWTValidationError(ref error))
            if matches!(error.kind(), jwt::errors::ErrorKind::ImmatureSignature)
    )
}

// The margins are 15 s or more, so a slow test run does not cross a bound.

#[tokio::test]
async fn a_token_before_nbf_beyond_the_leeway_is_rejected() {
    let now = jwt::get_current_timestamp();
    for (allowed_skew, nbf) in [(Some(30), now + 45), (None, now + 3600)] {
        let token = hs256_token("secret-a", &claims_with_nbf(Some(nbf)));
        for (cache_on, config) in nbf_configs(allowed_skew) {
            assert!(
                rejected_as_immature(&config, &token).await,
                "cache on: {cache_on}, allowedSkew {allowed_skew:?}"
            );
            assert!(!is_cached(&config, &token), "cache on: {cache_on}");
            assert!(
                rejected_as_immature(&config, &token).await,
                "cache on: {cache_on}"
            );
        }
    }
}

#[tokio::test]
async fn a_token_before_nbf_within_the_leeway_is_accepted() {
    let now = jwt::get_current_timestamp();
    // allowedSkew 30, and unset: the same default as for `exp` (60 s).
    for (allowed_skew, nbf) in [(Some(30), now + 10), (None, now + 45)] {
        let token = hs256_token("secret-a", &claims_with_nbf(Some(nbf)));
        for (cache_on, config) in nbf_configs(allowed_skew) {
            assert!(
                verifies(&config, &token).await,
                "cache on: {cache_on}, allowedSkew {allowed_skew:?}"
            );
            // The cache stays stricter: a token whose `nbf` is still ahead
            // is verified in full each time, never cached.
            assert!(!is_cached(&config, &token), "cache on: {cache_on}");
            assert!(verifies(&config, &token).await, "cache on: {cache_on}");
        }
    }
}

#[tokio::test]
async fn a_token_after_its_nbf_or_without_one_is_accepted() {
    let now = jwt::get_current_timestamp();
    for nbf in [Some(now - 3600), None] {
        let token = hs256_token("secret-a", &claims_with_nbf(nbf));
        for (cache_on, config) in nbf_configs(Some(0)) {
            assert!(
                verifies(&config, &token).await,
                "cache on: {cache_on}, nbf {nbf:?}"
            );
            assert_eq!(is_cached(&config, &token), cache_on, "cache on: {cache_on}");
            assert!(verifies(&config, &token).await, "cache on: {cache_on}");
        }
    }
}

#[tokio::test]
async fn jwt_cannot_map_a_principal_into_session_variables() {
    for key in ["x-mokeql-principal", " X-MokeQL-Principal "] {
        let mut payload = claims(Some(an_hour_from_now()));
        payload[mokeql_brand::JWT_DEFAULT_NAMESPACE][key] = json!("spoof");
        let config = fixed_hs256("fixture");
        let token = hs256_token("fixture", &payload);
        let error = authenticate(&config, &token).await.unwrap_err();
        assert!(error.to_string().contains("x-mokeql-principal"));

        let mut mapped = fixed_hs256("fixture");
        mapped.claims_config = serde_json::from_value(json!({"locations":{
            "x-mokeql-default-role":{"literal":"user"},
            "x-mokeql-allowed-roles":{"literal":["user"]},
            (key):{"path":{"path":"/sub"}}
        }}))
        .unwrap();
        let error = authenticate(
            &mapped,
            &hs256_token("fixture", &claims(Some(an_hour_from_now()))),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("x-mokeql-principal"));
    }
}

#[tokio::test]
async fn principal_survives_verification_cache_and_role_selection() {
    let mut config = fixed_hs256("fixture");
    config.issuer = Some("https://issuer.example".into());
    let mut payload = claims(Some(an_hour_from_now()));
    payload["iss"] = json!("https://issuer.example");
    payload["sub"] = json!("opaque-subject");
    payload[mokeql_brand::JWT_DEFAULT_NAMESPACE][mokeql_brand::JWT_ALLOWED_ROLES_CLAIM] =
        json!(["user", "reader"]);
    let token = hs256_token("fixture", &payload);
    let client = reqwest::Client::new();
    for role in ["user", "reader"] {
        let mut request = headers(&token);
        request.insert("x-mokeql-role", role.parse().unwrap());
        let identity = authenticate_request(&client, &config, &request, None, MODE, false)
            .await
            .unwrap();
        let principal = identity.principal().unwrap();
        assert_eq!(principal.issuer(), "https://issuer.example");
        assert_eq!(principal.subject(), "opaque-subject");
        assert!(!format!("{identity:?}").contains("opaque-subject"));
        let session = identity
            .get_role_authorization(Some(&open_dds::permissions::Role::new(role)))
            .unwrap()
            .build_session(std::collections::BTreeMap::new());
        assert_eq!(session.role.0, role);
        assert!(
            !serde_json::to_string(&session)
                .unwrap()
                .contains("opaque-subject")
        );
        assert!(is_cached(&config, &token));
    }
}

#[tokio::test]
async fn missing_or_untrusted_subject_never_falls_back_to_a_user_variable() {
    for (issuer, signed_issuer, subject) in [
        (Some("one"), Some("one"), Value::Null),
        (None, Some("one"), json!("user")),
        (Some("one"), None, json!("user")),
        (Some("one"), Some("one"), json!("bad\nsubject")),
    ] {
        let mut config = fixed_hs256("fixture");
        config.issuer = issuer.map(str::to_owned);
        let mut payload = claims(Some(an_hour_from_now()));
        if let Some(iss) = signed_issuer {
            payload["iss"] = json!(iss);
        }
        payload[mokeql_brand::JWT_DEFAULT_NAMESPACE]["x-mokeql-user-id"] = json!("session-only");
        payload["sub"] = subject;
        let token = hs256_token("fixture", &payload);
        let identity = authenticate_request(
            &reqwest::Client::new(),
            &config,
            &headers(&token),
            None,
            MODE,
            false,
        )
        .await
        .unwrap();
        assert!(identity.principal().is_none());
        let session = identity
            .get_role_authorization(None)
            .unwrap()
            .build_session(Default::default());
        let name = "x-mokeql-user-id".parse().unwrap();
        assert_eq!(
            session.variables.get(&name).unwrap().as_str(),
            Some("session-only")
        );
    }
}
