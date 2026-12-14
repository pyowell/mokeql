//! What both JWT benches share: the two cases (RS256 with a 2048-bit and a
//! 3072-bit key, from `fixtures/`), the request each one verifies and the
//! call that verifies it.
//!
//! The measured call is the JWT crate's `auth::authenticate_request`, the
//! function the engine's auth middleware calls in JWT mode, with the engine's
//! default flags (audience validation optional, no role switching). For a
//! bearer token and a fixed RS256 key it takes the token from the
//! `Authorization` header and then:
//!
//! - with the verified-token cache off ([`Cache::Off`]), parses the header,
//!   checks the signature, validates `exp` and `iss`, decodes the claims and
//!   builds the identity. The decoding key is built once, when the config is
//!   loaded (ADR 0020, section 3, #156); until #156 it was built from the PEM
//!   on every request.
//! - with the cache on and the token not in it (a miss), does the same, plus
//!   the token's SHA-256 digest, the lookup and the insert.
//! - with the token in the cache (a hit), digests the token, looks it up,
//!   re-checks `exp` and `nbf`, and builds the identity: no signature check.
//!
//! It does no I/O, so one poll finishes it and no async runtime is needed.
//!
//! What a request starts with is built outside the measured call: the
//! config (loaded, so its key is built), the header map and the HTTP client
//! (used only in JWK-URL mode). No tracer is installed, so the crate's spans
//! are the no-op ones.

#![allow(dead_code)] // Each bench uses part of this module.

use std::future::Future;
use std::hint::black_box;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use authn_jwt::auth::{authenticate_request, authenticate_request_with_marker};
use authn_jwt::jwt::{AudienceValidationMode, JWTConfig};
use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
// The crate's benches see it only under its own (upstream) name, so its
// imports are here, in one file (brand-allowlist.toml).
pub use hasura_authn_jwt as authn_jwt;
use serde_json::json;

/// One case: a public key and a token signed with its private half.
pub struct Case {
    pub name: &'static str,
    /// SPKI PEM, as a deployment configures a fixed key.
    pub public_key_pem: &'static str,
    pub token: &'static str,
}

pub const RS256_2048: Case = Case {
    name: "rs256_2048",
    public_key_pem: include_str!("../fixtures/rs256-2048.pub"),
    token: include_str!("../fixtures/rs256-2048.jwt"),
};

pub const RS256_3072: Case = Case {
    name: "rs256_3072",
    public_key_pem: include_str!("../fixtures/rs256-3072.pub"),
    token: include_str!("../fixtures/rs256-3072.jwt"),
};

pub const CASES: [&Case; 2] = [&RS256_2048, &RS256_3072];

/// The case of a bench id (`rs256_2048` or `rs256_3072`).
pub fn case(name: &str) -> &'static Case {
    CASES
        .into_iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("no JWT bench case {name}"))
}

/// The issuer the fixture tokens carry, which the config checks.
const ISSUER: &str = "https://issuer.example.test";

/// Whether the config's verified-token cache is on (with a lifetime of an
/// hour, longer than any bench run).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cache {
    Off,
    On,
}

/// Everything one verification takes, built once.
pub struct Request {
    pub config: JWTConfig,
    pub headers: HeaderMap,
    pub client: reqwest::Client,
}

impl Request {
    /// The engine's JWT config for `case`'s key (fixed RS256, bearer token,
    /// claims in the default namespace, issuer checked, the verified-token
    /// cache on or off), loaded as the engine loads it, and a request that
    /// carries its token. The cache starts empty.
    pub fn new(case: &Case, cache: Cache) -> Self {
        let config: JWTConfig = serde_json::from_value(json!({
            "key": {
                "fixed": {
                    "algorithm": "RS256",
                    "key": { "value": case.public_key_pem }
                }
            },
            "issuer": ISSUER,
            "tokenLocation": { "type": "BearerAuthorization" },
            "claimsConfig": {
                "namespace": {
                    "claimsFormat": "Json",
                    "location": format!("/{}", mokeql_brand::JWT_DEFAULT_NAMESPACE)
                }
            },
            // A lifetime longer than any bench run, so a hit bench never
            // outlives its entry (the fixture tokens expire in 2100).
            "verifiedTokenCache": { "enabled": cache == Cache::On, "maxLifetime": 3600 }
        }))
        .expect("the bench's JWT config parses");
        config.prepare();
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", case.token.trim()))
                .expect("the token is a valid header value"),
        );
        Self {
            config,
            headers,
            client: reqwest::Client::new(),
        }
    }

    /// Empties the verified-token cache, so the next [`Self::verify`] misses.
    pub fn clear_cache(&self) {
        self.config.clear_verified_tokens();
    }

    /// Verification and the digest used by the configured stage.
    #[allow(dead_code)] // Only the instruction bench measures this path.
    pub fn verify_with_marker(&self) {
        let future = pin!(authenticate_request_with_marker(
            &self.client,
            &self.config,
            &self.headers,
            None,
            AudienceValidationMode::Optional,
            false,
        ));
        match poll_once(future) {
            Poll::Ready(verified) => {
                black_box(verified.expect("the fixture token verifies"));
            }
            Poll::Pending => panic!("fixed-key JWT verification waited on something"),
        }
    }

    /// One verification, as the engine runs it for this request. Panics if
    /// the token does not verify, so a broken fixture cannot pass for a
    /// fast one.
    pub fn verify(&self) {
        let future = pin!(authenticate_request(
            &self.client,
            &self.config,
            &self.headers,
            None,
            AudienceValidationMode::Optional,
            false,
        ));
        match poll_once(future) {
            Poll::Ready(identity) => {
                black_box(identity.expect("the fixture token verifies"));
            }
            Poll::Pending => panic!("fixed-key JWT verification waited on something"),
        }
    }
}

fn poll_once<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}
