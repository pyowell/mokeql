//! The JWKS cache of ADR 0020, section 3 (#156): MokeQL's own code. One per
//! JWT config in `jwkFromUrl` mode.
//!
//! The key set fetched from the URL is kept, with each key's decoding key
//! built once, at the fetch, and reused by every request until the next one.
//!
//! - **Freshness** comes from the response's `Cache-Control: max-age`,
//!   clamped to 60 s to 24 h; 5 minutes without one.
//! - **A refresh** runs when the keys are stale, or a token names a `kid` that
//!   is not in them. One fetch per URL runs at a time. Requests that waited
//!   for it use its result instead of fetching again, and no fetch starts
//!   less than 10 s after the last one finished, so made-up `kid`s cannot
//!   turn into a flood of fetches.
//! - **Stale keys** are served without waiting while another request
//!   refreshes them. Only the request that starts the refresh waits for it.
//! - **When a refresh fails**, the last good keys are used for up to 24 h
//!   after they were fetched, and the failure is recorded on the request's
//!   span. Past that, requests fail.
//! - **A changed key set** (a `kid` removed, or its key changed) is reported to
//!   the caller, which invalidates the verified-token cache.
//!
//! Left for later (ADR 0020): the refresh of stale keys runs in the request
//! that starts it, not in the background; failed refreshes are not counted.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::{Jwk, JwkSet};
use reqwest::header::{CACHE_CONTROL, HeaderMap};
use tracing_util::SpanVisibility;
use url::Url;

use crate::jwt::{Error, InternalError, get_acceptable_algorithms_for_key};
use crate::prepared::PreparedKey;

const MIN_FRESHNESS: Duration = Duration::from_secs(60);
const MAX_FRESHNESS: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_FRESHNESS: Duration = Duration::from_secs(5 * 60);
/// How long the last good keys are used after they were fetched when
/// refreshes fail.
const LAST_GOOD_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// No fetch starts sooner than this after the last one finished.
const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
/// The fetch timeout (unchanged from before the cache).
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct CachedKey {
    jwk: Jwk,
    /// `None` when the JWK does not make a decoding key; a token with its
    /// `kid` then gets that error, as before the cache.
    key: Option<Arc<PreparedKey>>,
}

#[derive(Clone)]
struct KeySet {
    keys: HashMap<String, CachedKey>,
    fetched_at: Instant,
    fresh_until: Instant,
}

#[derive(Clone, Copy, Default)]
struct LastFetch {
    finished_at: Option<Instant>,
    failed: bool,
}

/// The cached key set of one JWKS URL.
#[derive(Default)]
pub(crate) struct JwksCache {
    current: RwLock<Option<Arc<KeySet>>>,
    last_fetch: RwLock<LastFetch>,
    /// Held while a fetch runs: joins refreshes.
    refresh: tokio::sync::Mutex<()>,
}

impl JwksCache {
    /// Lets the next fetch start at once.
    #[cfg(test)]
    pub(crate) fn forget_last_attempt(&self) {
        *self
            .last_fetch
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = LastFetch::default();
    }

    /// Makes the cached keys stale, as if their freshness had run out.
    #[cfg(test)]
    pub(crate) fn make_stale(&self) {
        let mut current = self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(set) = current.as_ref() {
            let mut stale = KeySet::clone(set);
            stale.fresh_until = stale.fetched_at;
            *current = Some(Arc::new(stale));
        }
    }

    fn current(&self) -> Option<Arc<KeySet>> {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn last_fetch(&self) -> LastFetch {
        *self
            .last_fetch
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record_fetch(&self, failed: bool) {
        *self
            .last_fetch
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = LastFetch {
            finished_at: Some(Instant::now()),
            failed,
        };
    }

    /// The key a token's `kid` names. `on_key_set_change` runs when a
    /// refresh finds a `kid` removed or its key changed, before the result is
    /// returned (whatever it is).
    pub(crate) async fn key(
        &self,
        http_client: &reqwest::Client,
        url: &Url,
        kid: &str,
        on_key_set_change: impl FnOnce(),
    ) -> Result<Arc<PreparedKey>, Error> {
        let asked_at = Instant::now();
        let set = self.current();
        let usable = set.as_ref().and_then(|set| {
            let cached = set.keys.get(kid)?;
            (asked_at.duration_since(set.fetched_at) < LAST_GOOD_FOR)
                .then_some((cached, asked_at < set.fresh_until))
        });
        let _refreshing = match usable {
            Some((cached, true)) => return prepared(cached),
            // Stale: serve it while another request refreshes it.
            Some((cached, false)) => match self.refresh.try_lock() {
                Ok(refreshing) => refreshing,
                Err(_) => return prepared(cached),
            },
            None => self.refresh.lock().await,
        };

        let now = Instant::now();
        let set = self.current();
        let last_fetch = self.last_fetch();
        // A fetch that finished while this request waited, or one too
        // recent to repeat: use what it left.
        let joined = last_fetch.finished_at.is_some_and(|at| at >= asked_at);
        let too_soon = last_fetch
            .finished_at
            .is_some_and(|at| now.duration_since(at) < MIN_REFRESH_INTERVAL);
        if joined || too_soon {
            return match set.as_ref().map(|set| (set, set.keys.get(kid))) {
                Some((set, Some(cached))) if now.duration_since(set.fetched_at) < LAST_GOOD_FOR => {
                    prepared(cached)
                }
                Some((_, None)) if !last_fetch.failed => Err(no_matching_key(kid)),
                _ => Err(InternalError::JWKSetUnavailable.into()),
            };
        }

        let fetched = fetch(http_client, url).await;
        self.record_fetch(fetched.is_err());
        match fetched {
            Ok((jwk_set, headers)) => {
                let fresh = key_set(jwk_set, Instant::now(), freshness(&headers));
                let changed = set
                    .as_ref()
                    .is_some_and(|old| removed_or_changed(old, &fresh));
                let fresh = Arc::new(fresh);
                *self
                    .current
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fresh.clone());
                if changed {
                    on_key_set_change();
                }
                match fresh.keys.get(kid) {
                    Some(cached) => prepared(cached),
                    None => Err(no_matching_key(kid)),
                }
            }
            Err(error) => match &set {
                // The last good keys, while they are young enough.
                Some(set) if now.duration_since(set.fetched_at) < LAST_GOOD_FOR => {
                    tracing_util::add_event_on_active_span(format!(
                        "JWK set refresh failed, the last good keys are used: {error}"
                    ));
                    set.keys.get(kid).map_or(Err(error), prepared)
                }
                _ => Err(error),
            },
        }
    }
}

fn prepared(cached: &CachedKey) -> Result<Arc<PreparedKey>, Error> {
    match &cached.key {
        Some(key) => Ok(key.clone()),
        // Rebuild it for its error, as before the cache.
        None => match jsonwebtoken::DecodingKey::from_jwk(&cached.jwk) {
            Ok(key) => Ok(Arc::new(PreparedKey {
                algorithms: get_acceptable_algorithms_for_key(&cached.jwk),
                key,
            })),
            Err(e) => Err(InternalError::JWTDecodingKeyError(e).into()),
        },
    }
}

fn no_matching_key(kid: &str) -> Error {
    InternalError::NoMatchingJWKFound {
        kid: kid.to_string(),
    }
    .into()
}

fn key_set(jwk_set: JwkSet, fetched_at: Instant, freshness: Duration) -> KeySet {
    let keys = jwk_set
        .keys
        .into_iter()
        .filter_map(|jwk| {
            let kid = jwk.common.key_id.clone()?;
            let key = jsonwebtoken::DecodingKey::from_jwk(&jwk).ok().map(|key| {
                Arc::new(PreparedKey {
                    algorithms: get_acceptable_algorithms_for_key(&jwk),
                    key,
                })
            });
            Some((kid, CachedKey { jwk, key }))
        })
        .collect::<Vec<_>>();
    // `JwkSet::find` takes the first key with a `kid`: keep the first.
    let mut by_kid = HashMap::with_capacity(keys.len());
    for (kid, key) in keys {
        by_kid.entry(kid).or_insert(key);
    }
    KeySet {
        keys: by_kid,
        fetched_at,
        fresh_until: fetched_at + freshness,
    }
}

/// Whether a `kid` of `old` is gone from `new` or names a different key.
/// Added keys alone change nothing that was verified.
fn removed_or_changed(old: &KeySet, new: &KeySet) -> bool {
    old.keys.iter().any(|(kid, key)| {
        new.keys
            .get(kid)
            .is_none_or(|new_key| new_key.jwk != key.jwk)
    })
}

/// Freshness from `Cache-Control: max-age`, clamped; the default without it.
fn freshness(headers: &HeaderMap) -> Duration {
    headers
        .get_all(CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|directive| {
            let (name, seconds) = directive.trim().split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("max-age")
                .then(|| seconds.trim().trim_matches('"').parse::<u64>().ok())?
        })
        .map_or(DEFAULT_FRESHNESS, |seconds| {
            Duration::from_secs(seconds).clamp(MIN_FRESHNESS, MAX_FRESHNESS)
        })
}

async fn fetch(http_client: &reqwest::Client, url: &Url) -> Result<(JwkSet, HeaderMap), Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async("fetch_jwk", "Fetch JWK", SpanVisibility::Internal, || {
            Box::pin(async {
                let request = http_client
                    .get(url.clone())
                    .headers(tracing_util::get_trace_headers())
                    .timeout(FETCH_TIMEOUT)
                    .build()
                    .map_err(InternalError::ReqwestError)?;
                let response = http_client
                    .execute(request)
                    .await
                    .map_err(InternalError::ErrorFetchingJWKSet)?;
                if !response.status().is_success() {
                    Err(InternalError::UnsuccessfulJWKFetch(response.status()))?;
                }
                let headers = response.headers().clone();
                let jwk_set: JwkSet = response.json().await.map_err(InternalError::ReqwestError)?;
                Ok((jwk_set, headers))
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn with_cache_control(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CACHE_CONTROL, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn freshness_is_max_age_clamped_to_a_minute_and_a_day() {
        assert_eq!(freshness(&HeaderMap::new()), DEFAULT_FRESHNESS);
        assert_eq!(
            freshness(&with_cache_control("public, max-age=600")),
            Duration::from_secs(600)
        );
        assert_eq!(freshness(&with_cache_control("max-age=5")), MIN_FRESHNESS);
        assert_eq!(
            freshness(&with_cache_control("Max-Age=999999")),
            MAX_FRESHNESS
        );
        assert_eq!(
            freshness(&with_cache_control("no-cache")),
            DEFAULT_FRESHNESS
        );
    }
}
