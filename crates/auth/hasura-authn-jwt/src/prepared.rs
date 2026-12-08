//! What a JWT config builds once and shares across its requests (ADR 0020,
//! section 3, #156): MokeQL's own code.
//!
//! - A fixed key's decoding key, built when the config is loaded
//!   ([`crate::jwt::JWTConfig::prepare`]) or, failing that, by the first request
//!   that needs it. A key that fails to build is not kept: each request gets
//!   the error, as before.
//! - The JWKS cache of a `jwkFromUrl` config ([`crate::jwks`]).
//! - The verified-token cache ([`crate::verified_token_cache`]).
//!
//! The state belongs to one config value. A config loaded again, or cloned,
//! starts with none: a changed key always starts with an empty cache.

use std::sync::{Arc, OnceLock};

use jsonwebtoken::{Algorithm, DecodingKey};

use crate::jwks::JwksCache;
use crate::jwt::{Error, JWTKeyConfig, get_decoding_key};
use crate::verified_token_cache::{Settings, VerifiedTokenCache};

/// A decoding key and the algorithms it accepts.
pub(crate) struct PreparedKey {
    pub algorithms: Vec<Algorithm>,
    pub key: DecodingKey,
}

pub(crate) struct Prepared<V> {
    pub tokens: VerifiedTokenCache<V>,
    pub jwks: JwksCache,
    fixed: OnceLock<Arc<PreparedKey>>,
}

impl<V: Clone + Send + Sync + 'static> Prepared<V> {
    fn new(settings: Settings) -> Self {
        Self {
            tokens: VerifiedTokenCache::new(settings),
            jwks: JwksCache::default(),
            fixed: OnceLock::new(),
        }
    }

    pub fn fixed_key(&self, config: &JWTKeyConfig) -> Result<Arc<PreparedKey>, Error> {
        if let Some(key) = self.fixed.get() {
            return Ok(key.clone());
        }
        let key = Arc::new(PreparedKey {
            algorithms: vec![config.algorithm],
            key: get_decoding_key(config)?,
        });
        Ok(self.fixed.get_or_init(|| key).clone())
    }
}

/// The slot a JWT config keeps its state in. Not part of the config: it is
/// not serialized, compares equal to any other, and a clone starts empty.
pub struct JwtState<V> {
    prepared: OnceLock<Prepared<V>>,
}

impl<V: Clone + Send + Sync + 'static> JwtState<V> {
    pub(crate) fn get_or_init(&self, settings: impl FnOnce() -> Settings) -> &Prepared<V> {
        self.prepared.get_or_init(|| Prepared::new(settings()))
    }
}

impl<V> Default for JwtState<V> {
    fn default() -> Self {
        Self {
            prepared: OnceLock::new(),
        }
    }
}

impl<V> Clone for JwtState<V> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<V> PartialEq for JwtState<V> {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl<V> std::fmt::Debug for JwtState<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtState").finish_non_exhaustive()
    }
}
