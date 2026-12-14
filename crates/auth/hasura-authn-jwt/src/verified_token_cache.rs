//! The verified-token cache of ADR 0020, section 3 (#156): MokeQL's own code.
//!
//! A JWT that verified once is served from here until the earlier of its
//! `exp` and a maximum lifetime (30 s by default), so a session's next
//! requests skip the signature check. The rules, each tested below:
//!
//! - **Key**: SHA-256 of the full token bytes and the verification policy
//!   (audience-validation mode or the exact protected resource).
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
//! - **Counted** (#166): hits, misses, inserts and removals by cause, in
//!   relaxed atomics of the cache's own, with no lock on any request; the
//!   node's totals over every cache, with the entries and weighed bytes held,
//!   are [`stats`] ([`crate::metrics`] writes them out).
//!
//! The revocation lag: with the cache on, a token whose user was disabled, or
//! whose signing key was revoked at the issuer without a key-set change MokeQL
//! sees, is still accepted for at most the maximum lifetime or until its
//! `exp`, whichever is earlier.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use moka::Expiry;
use moka::notification::RemovalCause;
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

/// What the caches of a node counted since they were built, and what they
/// hold now: the totals over every cache that is on (one per JWT mode), and
/// over caches dropped since (a config loaded again).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Lookups served from a cache.
    pub hits: u64,
    /// Lookups that were not: no entry, or an entry verified under keys
    /// that changed since, past its lifetime or `exp`, or before its `nbf`.
    pub misses: u64,
    /// Entries stored (verified tokens with a whole-number `exp`).
    pub inserts: u64,
    /// Entries removed, or new entries turned away, to keep the weighed size
    /// under the byte cap (moka's `RemovalCause::Size`: its admission policy
    /// may refuse a new entry rather than evict an old one).
    pub evicted_size: u64,
    /// Entries removed at the end of their lifetime (the earlier of `exp` and
    /// the maximum lifetime).
    pub evicted_expiry: u64,
    /// Entries dropped because the keys changed.
    pub evicted_key_change: u64,
    /// Gauges, read from moka (approximate until its pending work runs): the
    /// entries held, their weighed size, and the byte caps.
    pub entries: u64,
    pub weighed_bytes: u64,
    pub max_bytes: u64,
    /// Caches that are on.
    pub caches: u64,
}

impl Stats {
    const ZERO: Self = Self {
        hits: 0,
        misses: 0,
        inserts: 0,
        evicted_size: 0,
        evicted_expiry: 0,
        evicted_key_change: 0,
        entries: 0,
        weighed_bytes: 0,
        max_bytes: 0,
        caches: 0,
    };
}

/// The node's totals over every verified-token cache: what `/metrics` reports.
pub fn stats() -> Stats {
    REGISTRY.stats()
}

/// One cache's counts. Relaxed atomics: each is a count on its own, read
/// only for reporting, so no ordering with anything else is needed.
#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    inserts: AtomicU64,
    evicted_size: AtomicU64,
    evicted_expiry: AtomicU64,
    evicted_key_change: AtomicU64,
}

impl Counters {
    fn count(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// moka's eviction listener: every entry it removes, with why.
    fn removed(&self, cause: RemovalCause) {
        match cause {
            RemovalCause::Size => Self::count(&self.evicted_size),
            RemovalCause::Expired => Self::count(&self.evicted_expiry),
            RemovalCause::Explicit => Self::count(&self.evicted_key_change),
            // The same token inserted again (two misses of it at once): the
            // entry stays.
            RemovalCause::Replaced => {}
        }
    }

    fn add_to(&self, stats: &mut Stats) {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        stats.hits += read(&self.hits);
        stats.misses += read(&self.misses);
        stats.inserts += read(&self.inserts);
        stats.evicted_size += read(&self.evicted_size);
        stats.evicted_expiry += read(&self.evicted_expiry);
        stats.evicted_key_change += read(&self.evicted_key_change);
    }
}

type Entries<V> = Cache<TokenDigest, Arc<Entry<V>>, foldhash::fast::RandomState>;

/// A cache's entries and cap: what its gauges are read from.
struct Held<V> {
    entries: Entries<V>,
    max_bytes: u64,
}

/// [`Held`] whatever its `V`, for the registry.
trait Gauges: Send + Sync {
    fn add_to(&self, stats: &mut Stats);
}

impl<V: Send + Sync + 'static> Gauges for Held<V> {
    fn add_to(&self, stats: &mut Stats) {
        stats.entries += self.entries.entry_count();
        stats.weighed_bytes += self.entries.weighted_size();
        stats.max_bytes += self.max_bytes;
        stats.caches += 1;
    }
}

/// Every cache that is on, for the node's totals. Locked only when a cache
/// is built and when the totals are read, never by a request.
struct Registry {
    inner: Mutex<RegistryInner>,
}

struct RegistryInner {
    /// The counters of each cache, and its entries while it lives.
    live: Vec<(Arc<Counters>, Weak<dyn Gauges>)>,
    /// What the caches dropped since counted, so the totals never go back.
    retired: Stats,
}

impl RegistryInner {
    fn prune(&mut self) {
        let Self { live, retired } = self;
        live.retain(|(counters, held)| {
            let alive = held.strong_count() > 0;
            if !alive {
                counters.add_to(retired);
            }
            alive
        });
    }
}

static REGISTRY: Registry = Registry::new();

impl Registry {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(RegistryInner {
                live: Vec::new(),
                retired: Stats::ZERO,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self, counters: Arc<Counters>, held: Weak<dyn Gauges>) {
        let mut inner = self.lock();
        inner.prune();
        inner.live.push((counters, held));
    }

    fn stats(&self) -> Stats {
        let mut inner = self.lock();
        inner.prune();
        let mut stats = inner.retired;
        for (counters, held) in &inner.live {
            counters.add_to(&mut stats);
            if let Some(held) = held.upgrade() {
                held.add_to(&mut stats);
            }
        }
        stats
    }
}

/// A cache that is on.
struct On<V> {
    held: Arc<Held<V>>,
    counters: Arc<Counters>,
}

/// A node-local cache of verified tokens. `V` is what a verification
/// produced (the claims the identity is built from).
pub struct VerifiedTokenCache<V> {
    /// `None` when the cache is off.
    on: Option<On<V>>,
    max_lifetime_seconds: u64,
    generation: AtomicU64,
}

impl crate::jwt::JWTConfig {
    /// Drain this config's pending writes and timer updates for instruction benchmarks.
    #[doc(hidden)]
    pub fn run_verified_token_cache_maintenance(&self) {
        if let Some(on) = &self.state().tokens.on {
            on.held.entries.run_pending_tasks();
        }
    }
}

impl<V: Clone + Send + Sync + 'static> VerifiedTokenCache<V> {
    pub fn new(settings: Settings) -> Self {
        Self::new_in(settings, &REGISTRY)
    }

    /// A cache counted in `registry`'s totals.
    fn new_in(settings: Settings, registry: &Registry) -> Self {
        let on = (settings.enabled && settings.max_lifetime_seconds > 0 && settings.max_bytes > 0)
            .then(|| {
                let counters = Arc::new(Counters::default());
                let listener = counters.clone();
                let entries = Cache::builder()
                    .max_capacity(settings.max_bytes)
                    .weigher(|_key: &TokenDigest, entry: &Arc<Entry<V>>| entry.weight)
                    .expire_after(EntryExpiry)
                    .eviction_listener(move |_key, _entry, cause| listener.removed(cause))
                    .build_with_hasher(foldhash::fast::RandomState::default());
                let held = Arc::new(Held {
                    entries,
                    max_bytes: settings.max_bytes,
                });
                let gauges: Weak<Held<V>> = Arc::downgrade(&held);
                let gauges: Weak<dyn Gauges> = gauges;
                registry.register(counters.clone(), gauges);
                On { held, counters }
            });
        Self {
            on,
            max_lifetime_seconds: settings.max_lifetime_seconds,
            generation: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn is_enabled(&self) -> bool {
        self.on.is_some()
    }

    /// The key for `token`, or `None` when the cache is off. `context` is
    /// hashed in front of the token: whatever else changes what a
    /// verification of the same token accepts.
    pub fn key(&self, token: &str, context: u8) -> Option<TokenDigest> {
        self.on.as_ref()?;
        let mut hasher = Sha256::new();
        hasher.update([context]);
        hasher.update(token.as_bytes());
        Some(hasher.finalize().into())
    }

    /// Disjoint from both ordinary JWT audience modes (0 and 1). A resource
    /// identifier is a URL and cannot contain a literal NUL.
    pub fn resource_key(&self, token: &str, resource: &str) -> Option<TokenDigest> {
        self.on.as_ref()?;
        let mut hasher = Sha256::new();
        hasher.update([2]);
        hasher.update(resource.as_bytes());
        hasher.update([0]);
        hasher.update(token.as_bytes());
        Some(hasher.finalize().into())
    }

    /// The verified value of a token, if it is cached, was verified under the
    /// current keys, and is still within its lifetime, `exp` and `nbf` at
    /// `now` (seconds since the epoch). Counts a hit or a miss when the cache
    /// is on.
    pub fn get(&self, key: Option<&TokenDigest>, now: u64) -> Option<V> {
        let on = self.on.as_ref()?;
        let value = key
            .and_then(|key| on.held.entries.get(key))
            .and_then(|entry| {
                let current = entry.generation == self.generation.load(Ordering::Acquire);
                let started = entry.nbf.is_none_or(|nbf| nbf <= now);
                (current && started && now < entry.until).then(|| entry.value.clone())
            });
        Counters::count(if value.is_some() {
            &on.counters.hits
        } else {
            &on.counters.misses
        });
        value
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
        let (Some(on), Some(key)) = (self.on.as_ref(), key) else {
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
        on.held.entries.insert(key, Arc::new(entry));
        Counters::count(&on.counters.inserts);
        value
    }

    /// Drops every entry: the keys changed. Entries verified under the old
    /// keys, including any being inserted now, are never served again.
    /// Returns the new key generation.
    pub fn invalidate_all(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(on) = &self.on {
            on.held.entries.invalidate_all();
        }
        generation
    }

    /// The weighed size of the entries, after moka's pending work.
    #[cfg(test)]
    fn weighted_size(&self) -> u64 {
        self.on.as_ref().map_or(0, |on| {
            on.held.entries.run_pending_tasks();
            on.held.entries.weighted_size()
        })
    }

    /// This cache's own counts and gauges, after moka's pending work (so
    /// removals have been counted).
    #[cfg(test)]
    fn stats(&self) -> Stats {
        let mut stats = Stats::ZERO;
        if let Some(on) = &self.on {
            on.held.entries.run_pending_tasks();
            on.counters.add_to(&mut stats);
            on.held.add_to(&mut stats);
        }
        stats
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
    fn production_cache_expires_entries_on_real_elapsed_time() {
        let cache = VerifiedTokenCache::new(Settings {
            max_lifetime_seconds: 1,
            ..Settings::default()
        });
        put(&cache, "token-a", &json!({ "exp": NOW + 3600 }));
        assert!(hit(&cache, "token-a", NOW).is_some());
        std::thread::sleep(Duration::from_secs(1));
        // Keep the JWT timestamp fixed so only Moka's clock can expire the entry.
        assert_eq!(hit(&cache, "token-a", NOW), None);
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
    fn hits_misses_and_inserts_are_counted() {
        let cache = cache();
        assert_eq!(hit(&cache, "token-a", NOW), None);
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        assert!(hit(&cache, "token-a", NOW).is_some());
        assert!(hit(&cache, "token-a", NOW + 9).is_some());
        // Past `exp`, before `nbf` or under replaced keys: a miss each.
        assert_eq!(hit(&cache, "token-a", NOW + 10), None);
        put(&cache, "token-b", &json!({ "exp": NOW + 10, "nbf": NOW }));
        assert_eq!(hit(&cache, "token-b", NOW - 1), None);
        let stats = cache.stats();
        assert_eq!(
            (stats.hits, stats.misses, stats.inserts, stats.entries),
            (2, 3, 2, 2),
            "{stats:?}"
        );
        assert_eq!(stats.max_bytes, DEFAULT_MAX_BYTES);
        let per_entry =
            |token: &str| u64::from(ENTRY_OVERHEAD_BYTES) + 4 * u64::try_from(token.len()).unwrap();
        assert_eq!(
            stats.weighed_bytes,
            per_entry("token-a") + per_entry("token-b")
        );
    }

    #[test]
    fn only_what_is_stored_counts_as_an_insert() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "sub": "1" }));
        put(
            &cache,
            "token-b",
            &json!({ "exp": NOW + 10, "nbf": NOW + 1 }),
        );
        put(&cache, "token-c", &json!({ "exp": NOW }));
        assert_eq!(cache.stats().inserts, 0);
        // The same token stored again replaces its entry: two inserts, one
        // entry, nothing evicted.
        put(&cache, "token-d", &json!({ "exp": NOW + 10 }));
        put(&cache, "token-d", &json!({ "exp": NOW + 10 }));
        let stats = cache.stats();
        assert_eq!((stats.inserts, stats.entries), (2, 1), "{stats:?}");
        assert_eq!(
            stats.evicted_size + stats.evicted_expiry + stats.evicted_key_change,
            0
        );
    }

    #[test]
    fn evictions_by_size_are_counted() {
        let cap = 64 * 1024;
        let cache = VerifiedTokenCache::new(Settings {
            max_bytes: cap,
            ..Settings::default()
        });
        let claims = json!({ "exp": NOW + 10 });
        let sent = 10 * cap / (u64::from(ENTRY_OVERHEAD_BYTES) + 4 * 800);
        for i in 0..sent {
            put(&cache, &format!("{i:0>800}"), &claims);
        }
        let stats = cache.stats();
        assert_eq!(stats.inserts, sent);
        assert!(stats.evicted_size > 0, "{stats:?}");
        // Every entry stored is held or was evicted (or turned away) by size.
        assert_eq!(stats.entries + stats.evicted_size, sent, "{stats:?}");
        assert!(stats.weighed_bytes <= cap, "{stats:?}");
        assert_eq!(stats.evicted_expiry + stats.evicted_key_change, 0);
    }

    #[test]
    fn evictions_by_expiry_are_counted() {
        let cache = cache();
        // One second to live: moka removes it on the first tick of its timer
        // after that (its timer's finest step is about a second).
        let now = jsonwebtoken::get_current_timestamp();
        let key = cache.key("token-a", 0);
        cache.remember(
            key,
            cache.generation(),
            &json!({ "exp": now + 1 }),
            now,
            7,
            "a".to_string(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stats = cache.stats();
        while stats.evicted_expiry == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            stats = cache.stats();
        }
        assert_eq!((stats.evicted_expiry, stats.entries), (1, 0), "{stats:?}");
        assert_eq!(stats.evicted_size + stats.evicted_key_change, 0);
    }

    #[test]
    fn entries_dropped_by_a_key_change_are_counted() {
        let cache = cache();
        put(&cache, "token-a", &json!({ "exp": NOW + 10 }));
        put(&cache, "token-b", &json!({ "exp": NOW + 10 }));
        cache.invalidate_all();
        let stats = cache.stats();
        assert_eq!(
            (stats.evicted_key_change, stats.entries),
            (2, 0),
            "{stats:?}"
        );
        assert_eq!(stats.evicted_size + stats.evicted_expiry, 0);
    }

    #[test]
    fn the_totals_add_every_cache_and_keep_what_a_dropped_one_counted() {
        let registry = Registry::new();
        let a = VerifiedTokenCache::<String>::new_in(Settings::default(), &registry);
        let b = VerifiedTokenCache::<String>::new_in(Settings::default(), &registry);
        let off = VerifiedTokenCache::<String>::new_in(
            Settings {
                enabled: false,
                ..Settings::default()
            },
            &registry,
        );
        put(&a, "token-a", &json!({ "exp": NOW + 10 }));
        assert!(hit(&a, "token-a", NOW).is_some());
        assert_eq!(hit(&b, "token-b", NOW), None);
        assert_eq!(hit(&off, "token-c", NOW), None);
        let both = registry.stats();
        assert_eq!(
            (both.hits, both.misses, both.inserts, both.caches),
            (1, 1, 1, 2),
            "{both:?}"
        );
        assert_eq!(both.max_bytes, 2 * DEFAULT_MAX_BYTES);
        drop(a);
        let after = registry.stats();
        assert_eq!(
            (after.hits, after.misses, after.inserts, after.caches),
            (1, 1, 1, 1),
            "{after:?}"
        );
        assert_eq!(after.max_bytes, DEFAULT_MAX_BYTES);
        assert!(hit(&b, "token-b", NOW).is_none());
        assert_eq!(registry.stats().misses, 2);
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
