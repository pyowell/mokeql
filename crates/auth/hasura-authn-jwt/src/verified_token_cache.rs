//! The verified-token cache of ADR 0020, section 3 (#156): MokeQL's own code.
//!
//! A JWT that verified once is served from here until the earlier of its
//! `exp` and a maximum lifetime (30 s by default), so a session's next
//! requests skip the signature check. The rules, each tested below:
//!
//! - **Key**: SHA-256 of the full token bytes (and of the one setting that
//!   changes what a verification accepts, the audience-validation mode).
//!   Never a prefix, never the claims alone: a token that differs by one
//!   byte misses.
//! - **Lifetime**: until the earlier of the token's `exp` and the maximum
//!   lifetime. Every hit re-checks both, and `nbf`, against the clock.
//! - **Never cached**: a token without a whole-number `exp`, a token whose
//!   `nbf` is still ahead, and every failure (the caller inserts only what
//!   verified).
//! - **Key changes**: every entry carries the key generation it was verified
//!   under. [`VerifiedTokenCache::invalidate_all`] bumps the generation, so an
//!   entry verified with keys that were replaced is never served, even one
//!   inserted by a verification that was in flight during the change (such a
//!   verification's insert is skipped when it sees the change).
//! - **Bounded by bytes**: moka, with a weigher and a cap in bytes (32 MiB by
//!   default); eviction is O(1) per operation and reads take no global lock.
//! - **Off switch**: with the cache off nothing is digested or stored.
//!
//! The revocation lag: with the cache on, a token whose user was disabled, or
//! whose signing key was revoked at the issuer without a key-set change MokeQL
//! sees, is still accepted for at most the maximum lifetime or until its
//! `exp`, whichever is earlier.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use moka::Expiry;
use moka::sync::Cache;
use sha2::{Digest, Sha256};

/// The default maximum lifetime of an entry, in seconds.
pub const DEFAULT_MAX_LIFETIME_SECONDS: u64 = 30;

/// The default cap on the weighed size of all entries, in bytes (32 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// What an entry costs besides its value: the 32-byte key, the entry, its
/// `Arc` and moka's per-entry bookkeeping, rounded up.
const ENTRY_OVERHEAD_BYTES: u32 = 256;

/// The value's estimated heap size per byte of the token it came from. The
/// value holds a subset of the token's claims, parsed; a parsed claim takes
/// more room than its base64 text (a small claim's string, JSON value and
/// map slot are about four times its encoded size), so this errs high.
const BYTES_PER_TOKEN_BYTE: u32 = 4;

/// The key of an entry: SHA-256 of the full token.
pub type TokenDigest = [u8; 32];

/// The cache's settings, resolved from the JWT config's `verifiedTokenCache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub max_lifetime_seconds: u64,
    pub max_bytes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_lifetime_seconds: DEFAULT_MAX_LIFETIME_SECONDS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

struct Entry<V> {
    value: V,
    /// The earlier of the token's `exp` and the insert time plus the maximum
    /// lifetime, in seconds since the epoch. Served while the clock is below.
    until: u64,
    nbf: Option<u64>,
    generation: u64,
    weight: u32,
    /// How long moka keeps the entry (`until` less the insert time).
    time_to_live: Duration,
}

struct EntryExpiry;

impl<V> Expiry<TokenDigest, Arc<Entry<V>>> for EntryExpiry {
    fn expire_after_create(
        &self,
        _key: &TokenDigest,
        entry: &Arc<Entry<V>>,
        _created_at: Instant,
    ) -> Option<Duration> {
        Some(entry.time_to_live)
    }
}

/// A node-local cache of verified tokens. `V` is what a verification
/// produced (the claims the identity is built from).
pub struct VerifiedTokenCache<V> {
    /// `None` when the cache is off.
    entries: Option<Cache<TokenDigest, Arc<Entry<V>>, foldhash::fast::RandomState>>,
    max_lifetime_seconds: u64,
    generation: AtomicU64,
}

impl<V: Clone + Send + Sync + 'static> VerifiedTokenCache<V> {
    pub fn new(settings: Settings) -> Self {
        let entries = (settings.enabled
            && settings.max_lifetime_seconds > 0
            && settings.max_bytes > 0)
            .then(|| {
                Cache::builder()
                    .max_capacity(settings.max_bytes)
                    .weigher(|_key: &TokenDigest, entry: &Arc<Entry<V>>| entry.weight)
                    .expire_after(EntryExpiry)
                    .build_with_hasher(foldhash::fast::RandomState::default())
            });
        Self {
            entries,
            max_lifetime_seconds: settings.max_lifetime_seconds,
            generation: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn is_enabled(&self) -> bool {
        self.entries.is_some()
    }

    /// The key for `token`, or `None` when the cache is off. `context` is
    /// hashed in front of the token: whatever else changes what a
    /// verification of the same token accepts.
    pub fn key(&self, token: &str, context: u8) -> Option<TokenDigest> {
        self.entries.as_ref()?;
        let mut hasher = Sha256::new();
        hasher.update([context]);
        hasher.update(token.as_bytes());
        Some(hasher.finalize().into())
    }

    /// The verified value of a token, if it is cached, was verified under the
    /// current keys, and is still within its lifetime, `exp` and `nbf` at
    /// `now` (seconds since the epoch).
    pub fn get(&self, key: Option<&TokenDigest>, now: u64) -> Option<V> {
        let entry = self.entries.as_ref()?.get(key?)?;
        let current = entry.generation == self.generation.load(Ordering::Acquire);
        let started = entry.nbf.is_none_or(|nbf| nbf <= now);
        (current && started && now < entry.until).then(|| entry.value.clone())
    }

    /// The key generation now. Read it before taking the keys a verification
    /// uses, and pass it to [`Self::remember`].
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Caches `value`, what verifying the token of `key` produced from
    /// `claims`, and returns it. Call it only for a token that verified.
    /// Stores nothing when the cache is off, the claims have no whole-number
    /// `exp`, the token's `nbf` is still ahead, or the entry would already be
    /// out of its lifetime.
    pub fn remember(
        &self,
        key: Option<TokenDigest>,
        generation: u64,
        claims: &serde_json::Value,
        now: u64,
        token_len: usize,
        value: V,
    ) -> V {
        let (Some(entries), Some(key)) = (self.entries.as_ref(), key) else {
            return value;
        };
        if generation != self.generation() {
            // Verified under keys that have changed since: never served.
            return value;
        }
        let Some(exp) = claims.get("exp").and_then(serde_json::Value::as_u64) else {
            return value;
        };
        let nbf = match claims.get("nbf") {
            None => None,
            Some(nbf) => match nbf.as_u64() {
                Some(nbf) if nbf <= now => Some(nbf),
                // Ahead, or not a whole number: not cached.
                _ => return value,
            },
        };
        let until = exp.min(now.saturating_add(self.max_lifetime_seconds));
        if until <= now {
            return value;
        }
        let token_len = u32::try_from(token_len).unwrap_or(u32::MAX);
        let entry = Entry {
            value: value.clone(),
            until,
            nbf,
            generation,
            weight: ENTRY_OVERHEAD_BYTES
                .saturating_add(token_len.saturating_mul(BYTES_PER_TOKEN_BYTE)),
            time_to_live: Duration::from_secs(until - now),
        };
        entries.insert(key, Arc::new(entry));
        value
    }

    /// Drops every entry: the keys changed. Entries verified under the old
    /// keys, including any being inserted now, are never served again.
    /// Returns the new key generation.
    pub fn invalidate_all(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(entries) = &self.entries {
            entries.invalidate_all();
        }
        generation
    }

    /// The weighed size of the entries, after moka's pending work.
    #[cfg(test)]
    fn weighted_size(&self) -> u64 {
        self.entries.as_ref().map_or(0, |entries| {
            entries.run_pending_tasks();
            entries.weighted_size()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_800_000_000;

    fn cache() -> VerifiedTokenCache<String> {
        VerifiedTokenCache::new(Settings::default())
    }

    fn put(cache: &VerifiedTokenCache<String>, token: &str, claims: &serde_json::Value) {
        let key = cache.key(token, 0);
        let generation = cache.generation();
        cache.remember(key, generation, claims, NOW, token.len(), token.to_string());
    }

    fn hit(cache: &VerifiedTokenCache<String>, token: &str, now: u64) -> Option<String> {
        cache.get(cache.key(token, 0).as_ref(), now)
    }

    #[test]
    fn a_verified_token_hits_until_its_exp() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        assert_eq!(hit(&cache, "token-a", NOW).as_deref(), Some("token-a"));
        assert_eq!(hit(&cache, "token-a", NOW + 9).as_deref(), Some("token-a"));
        assert_eq!(hit(&cache, "token-a", NOW + 10), None, "exp reached");
        assert_eq!(hit(&cache, "token-a", NOW + 11), None, "past exp");
    }

    #[test]
    fn an_entry_lives_at_most_the_maximum_lifetime() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "exp": NOW + 3600 }));
        let last = NOW + DEFAULT_MAX_LIFETIME_SECONDS - 1;
        assert!(hit(&cache, "token-a", last).is_some());
        assert_eq!(hit(&cache, "token-a", last + 1), None);
    }

    #[test]
    fn the_maximum_lifetime_is_a_setting() {
        let cache = VerifiedTokenCache::new(Settings {
            max_lifetime_seconds: 5,
            ..Settings::default()
        });
        put(&cache, "token-a", &json!({ "exp": NOW + 3600 }));
        assert!(hit(&cache, "token-a", NOW + 4).is_some());
        assert_eq!(hit(&cache, "token-a", NOW + 5), None);
    }

    #[test]
    fn nbf_is_rechecked_on_every_hit() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "exp": NOW + 10, "nbf": NOW }));
        assert!(hit(&cache, "token-a", NOW).is_some());
        // A clock that went back before nbf does not serve it.
        assert_eq!(hit(&cache, "token-a", NOW - 1), None);
    }

    #[test]
    fn a_token_whose_nbf_is_ahead_is_not_cached() {
        let cache = cache();
        put(
            &cache,
            "token-a",
            &json!({ "exp": NOW + 10, "nbf": NOW + 1 }),
        );
        assert_eq!(hit(&cache, "token-a", NOW + 2), None);
        put(
            &cache,
            "token-b",
            &json!({ "exp": NOW + 10, "nbf": "soon" }),
        );
        assert_eq!(hit(&cache, "token-b", NOW), None);
    }

    #[test]
    fn a_token_without_a_whole_number_exp_is_not_cached() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "sub": "1" }));
        put(&cache, "token-b", &json!({ "exp": 1.9e9 }));
        put(&cache, "token-c", &json!({ "exp": "1900000000" }));
        put(&cache, "token-d", &json!({ "exp": NOW }));
        for token in ["token-a", "token-b", "token-c", "token-d"] {
            assert_eq!(hit(&cache, token, NOW), None, "{token}");
        }
    }

    #[test]
    fn a_token_that_differs_by_one_byte_misses() {
        let cache = cache();
        put(
            &cache,
            "eyJhbGciOi.payload.signature",
            &json!({ "exp": NOW + 10 }),
        );
        assert!(hit(&cache, "eyJhbGciOi.payload.signature", NOW).is_some());
        assert_eq!(hit(&cache, "eyJhbGciOi.payload.signaturf", NOW), None);
        assert_eq!(hit(&cache, "eyJhbGciOi.payload.signatur", NOW), None);
        assert_eq!(hit(&cache, "eyJhbGciOi.payload.signature.", NOW), None);
    }

    #[test]
    fn the_context_is_part_of_the_key() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        assert_eq!(cache.get(cache.key("token-a", 1).as_ref(), NOW), None);
    }

    #[test]
    fn a_key_change_invalidates_every_entry_even_one_in_flight() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        // A verification starts under the old keys...
        let key = cache.key("token-b", 0);
        let old_generation = cache.generation();
        // ...the keys change...
        cache.invalidate_all();
        // ...and it inserts after the change.
        cache.remember(
            key,
            old_generation,
            &json!({ "exp": NOW + 10 }),
            NOW,
            7,
            "b".into(),
        );
        assert_eq!(hit(&cache, "token-a", NOW), None);
        assert_eq!(hit(&cache, "token-b", NOW), None);
        // What verifies under the new keys is cached again.
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        assert!(hit(&cache, "token-a", NOW).is_some());
    }

    #[test]
    fn the_byte_cap_bounds_the_cache_and_evicts() {
        let cap = 64 * 1024;
        let cache = VerifiedTokenCache::new(Settings {
            max_bytes: cap,
            ..Settings::default()
        });
        let token_len = 800;
        let per_entry = u64::from(ENTRY_OVERHEAD_BYTES) + 4 * token_len;
        let fits = cap / per_entry;
        let claims = json!({ "exp": NOW + 10 });
        for i in 0..(fits * 10) {
            let token = format!("{i:0>800}");
            put(&cache, &token, &claims);
        }
        let size = cache.weighted_size();
        assert!(size <= cap, "{size} bytes over the {cap}-byte cap");
        assert!(size > 0);
        let kept = (0..(fits * 10))
            .filter(|i| hit(&cache, &format!("{i:0>800}"), NOW).is_some())
            .count();
        assert!(
            u64::try_from(kept).unwrap() <= fits,
            "{kept} entries kept, {fits} fit"
        );
    }

    #[test]
    fn the_off_switch_stores_and_digests_nothing() {
        let cache = VerifiedTokenCache::new(Settings {
            enabled: false,
            ..Settings::default()
        });
        assert!(!cache.is_enabled());
        assert_eq!(cache.key("token-a", 0), None);
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        assert_eq!(hit(&cache, "token-a", NOW), None);
        assert_eq!(cache.weighted_size(), 0);
    }
}
