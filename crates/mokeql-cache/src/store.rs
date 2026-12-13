use crate::{Bypass, Key};
use bytes::Bytes;
use moka::notification::RemovalCause;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, RwLock, RwLockWriteGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Policy {
    pub ttl: Duration,
    pub ttl_jitter_percent: u8,
    pub max_entry_bytes: u32,
    pub coalesce: bool,
    pub headers: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Hit,
    Miss,
    Bypass(Bypass),
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub status: Status,
    pub age: Duration,
    pub ttl: Duration,
    pub body: Bytes,
}

/// Only the success arm of a frontend's serializer may construct Complete.
pub enum Loaded {
    Complete(Bytes),
    Uncacheable(Bypass, Bytes),
}

#[derive(Debug, Default)]
pub struct ModelQuota(Arc<AtomicU64>);

impl ModelQuota {
    /// Each role has separate counters but all roles spend the same model budget.
    pub fn counters(&self) -> Arc<Counters> {
        Arc::new(Counters {
            model_bytes: self.0.clone(),
            ..Counters::default()
        })
    }
}

#[derive(Debug, Default)]
pub struct Counters {
    model_bytes: Arc<AtomicU64>,
    coalesced: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    bypasses: AtomicU64,
    expired: AtomicU64,
    size: AtomicU64,
    invalidated: AtomicU64,
}

fn escape(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Scrape-local sums, bounded by configured models × roles. No session data.
#[derive(Default)]
struct Totals {
    hits: u128,
    misses: u128,
    coalesced: u128,
    bypasses: u128,
    expired: u128,
    size: u128,
    invalidated: u128,
}

/// Group by model, adding the role to the grouping key only for protected scrapes.
pub fn write_result_cache_metrics<'a>(
    output: &mut String,
    role_labels: bool,
    counters: impl IntoIterator<Item = (String, &'a str, &'a Counters)>,
) {
    let mut totals = std::collections::BTreeMap::<_, Totals>::new();
    for (model, role, counts) in counters {
        let mut labels = format!(r#"model="{}""#, escape(&model));
        if role_labels {
            write!(labels, r#",role="{}""#, escape(role)).unwrap();
        }
        let sum = totals.entry(labels).or_default();
        sum.hits += u128::from(counts.hits.load(Relaxed));
        sum.misses += u128::from(counts.misses.load(Relaxed));
        sum.coalesced += u128::from(counts.coalesced.load(Relaxed));
        sum.bypasses += u128::from(counts.bypasses.load(Relaxed));
        sum.expired += u128::from(counts.expired.load(Relaxed));
        sum.size += u128::from(counts.size.load(Relaxed));
        sum.invalidated += u128::from(counts.invalidated.load(Relaxed));
    }

    // Each Prometheus family must be contiguous, including its TYPE line.
    output.push_str("# TYPE mokeql_result_cache_total counter\n");
    for (labels, sum) in &totals {
        for (event, value) in [
            ("hit", sum.hits),
            ("miss", sum.misses),
            ("coalesced", sum.coalesced),
            ("bypass", sum.bypasses),
        ] {
            writeln!(
                output,
                r#"mokeql_result_cache_total{{{labels},event="{event}"}} {value}"#
            )
            .unwrap();
        }
    }
    output.push_str("# TYPE mokeql_result_cache_evictions_total counter\n");
    for (labels, sum) in &totals {
        for (cause, value) in [
            ("expired", sum.expired),
            ("size", sum.size),
            ("write", sum.invalidated),
        ] {
            writeln!(
                output,
                r#"mokeql_result_cache_evictions_total{{{labels},cause="{cause}"}} {value}"#
            )
            .unwrap();
        }
    }
}

impl Counters {
    pub fn bypasses(&self) -> u64 {
        self.bypasses.load(Relaxed)
    }

    fn record(&self, status: Status) {
        match status {
            Status::Hit => &self.hits,
            Status::Miss => &self.misses,
            Status::Bypass(_) => &self.bypasses,
        }
        .fetch_add(1, Relaxed);
    }

    /// A covered operation that must never enter a flight (e.g. a write).
    pub fn record_bypass(&self) {
        self.bypasses.fetch_add(1, Relaxed);
    }
}

// Moka maintains its weighted target asynchronously. Reserve before insertion
// so delayed housekeeping and overlapping catalog generations share a hard cap.
const TARGET: u64 = 32 * 1024 * 1024;
const LIMIT: u64 = 48 * 1024 * 1024;
const MODEL_LIMIT: u64 = 24 * 1024 * 1024;
static RESERVED: AtomicU64 = AtomicU64::new(0);

fn reserve(bytes: &AtomicU64, weight: u32, limit: u64) -> Result<(), Bypass> {
    bytes
        .fetch_update(Relaxed, Relaxed, |n| {
            let next = n + u64::from(weight);
            (next <= limit).then_some(next)
        })
        .map(|_| ())
        .map_err(|_| Bypass::Capacity)
}

struct Entry {
    created: Instant,
    ttl: Duration,
    weight: u32,
    // Moka can retain the removed Arc until a later collection. Retire both
    // the result bytes and their reservations in the removal callback.
    payload: RwLock<Option<Payload>>,
}

struct Payload {
    body: Bytes,
    weight: u32,
    counters: Box<[Arc<Counters>]>,
}

impl Drop for Payload {
    fn drop(&mut self) {
        for counter in &self.counters {
            counter
                .model_bytes
                .fetch_sub(u64::from(self.weight), Relaxed);
        }
        RESERVED.fetch_sub(u64::from(self.weight), Relaxed);
    }
}

/// A catalog generation's result cache, keyed by digest and write epoch. All
/// generations together reserve at most 48 MiB of weighted entries per node.
#[derive(Clone)]
pub struct Cache {
    entries: moka::sync::Cache<Key, Arc<Entry>>,
    epoch: Arc<RwLock<u64>>,
    // One flight per distinct outstanding miss, bounded by engine admission.
    flights: Arc<coalesce::Flights<Key, Reply>>,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("weighted_size", &self.entries.weighted_size())
            .finish_non_exhaustive()
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            flights: Arc::default(),
            epoch: Arc::default(),
            entries: moka::sync::Cache::builder()
                .max_capacity(TARGET)
                .weigher(|_: &Key, entry: &Arc<Entry>| entry.weight)
                .expire_after(Expiry)
                .eviction_listener(|_, entry, cause| {
                    let Some(payload) = entry.payload.write().unwrap().take() else {
                        return;
                    };
                    for counter in &payload.counters {
                        match cause {
                            RemovalCause::Size => &counter.size,
                            RemovalCause::Expired => &counter.expired,
                            RemovalCause::Explicit => &counter.invalidated,
                            RemovalCause::Replaced => continue,
                        }
                        .fetch_add(1, Relaxed);
                    }
                })
                .build(),
        }
    }
}

impl Cache {
    pub async fn resolve<F: Future<Output = Loaded> + Send + 'static>(
        &self,
        key: Result<Key, Bypass>,
        policy: &Policy,
        counters: Vec<Arc<Counters>>,
        load: impl FnOnce() -> F,
    ) -> Reply {
        let reply = if let Ok(key) = key
            && let Some(hit) = self.lookup(key, false)
        {
            hit
        } else if let Ok(key) = key
            && policy.coalesce
        {
            let (reply, role) = self
                .flights
                .run(key, || {
                    let cache = self.clone();
                    let policy = policy.clone();
                    let counters = counters.clone();
                    let pending = load();
                    async move {
                        // Another flight could have finished between lookup and joining.
                        if let Some(hit) = cache.lookup(key, false) {
                            return hit;
                        }
                        cache.fill(Ok(key), &policy, &counters, pending.await)
                    }
                })
                .await;
            if role == coalesce::Role::Joined {
                for counter in &counters {
                    counter.coalesced.fetch_add(1, Relaxed);
                }
            }
            reply
        } else {
            self.fill(key, policy, &counters, load().await)
        };
        for counter in counters {
            counter.record(reply.status);
        }
        reply
    }

    /// A pre-plan hit uses the model counters recorded at admission. A miss
    /// is not an event until the plan proves coverage and calls resolve.
    pub fn probe(&self, key: Key) -> Option<Reply> {
        self.lookup(key, true)
    }

    fn lookup(&self, key: Key, record_hit: bool) -> Option<Reply> {
        let entry = self.entries.get(&key)?;
        let age = entry.created.elapsed();
        if age >= entry.ttl {
            return None;
        }
        let guard = entry.payload.read().unwrap();
        let payload = guard.as_ref()?;
        if record_hit {
            for counter in &payload.counters {
                counter.record(Status::Hit);
            }
        }
        let body = payload.body.clone();
        Some(Reply {
            status: Status::Hit,
            age,
            ttl: entry.ttl,
            body,
        })
    }

    fn fill(
        &self,
        key: Result<Key, Bypass>,
        policy: &Policy,
        counters: &[Arc<Counters>],
        loaded: Loaded,
    ) -> Reply {
        let (status, body, ttl) = match loaded {
            Loaded::Uncacheable(reason, body) => (Status::Bypass(reason), body, Duration::ZERO),
            Loaded::Complete(body) => {
                match key.and_then(|key| self.insert(key, policy, counters, &body)) {
                    Err(reason) => (Status::Bypass(reason), body, Duration::ZERO),
                    Ok(ttl) => (Status::Miss, body, ttl),
                }
            }
        };
        Reply {
            status,
            age: Duration::ZERO,
            ttl,
            body,
        }
    }

    fn insert(
        &self,
        key: Key,
        policy: &Policy,
        counters: &[Arc<Counters>],
        body: &Bytes,
    ) -> Result<Duration, Bypass> {
        if body.len() > policy.max_entry_bytes as usize {
            return Err(Bypass::TooLarge);
        }
        // Includes key, entry, heap allocations, and a fixed allowance for moka.
        let weight = u32::try_from(body.len() + 512 + std::mem::size_of_val(counters))
            .map_err(|_| Bypass::Capacity)?;
        let ttl = policy.lifetime();
        // Hits skip the epoch guard. Serialize changes with admission so
        // a late fill cannot consume a new epoch's budget or flush its entries.
        let mut epoch = self.epoch.read().unwrap();
        if key.write_epoch > *epoch {
            drop(epoch);
            let mut current = self.epoch.write().unwrap();
            if key.write_epoch > *current {
                self.entries.invalidate_all();
                self.entries.run_pending_tasks();
                *current = key.write_epoch;
            }
            epoch = RwLockWriteGuard::downgrade(current);
        }
        if key.write_epoch < *epoch {
            return Err(Bypass::Superseded);
        }
        reserve(&RESERVED, weight, LIMIT)?;
        for (i, counter) in counters.iter().enumerate() {
            if let Err(reason) = reserve(&counter.model_bytes, weight, MODEL_LIMIT) {
                for prior in &counters[..i] {
                    prior.model_bytes.fetch_sub(u64::from(weight), Relaxed);
                }
                RESERVED.fetch_sub(u64::from(weight), Relaxed);
                return Err(reason);
            }
        }
        self.entries.insert(
            key,
            Arc::new(Entry {
                created: Instant::now(),
                ttl,
                weight,
                payload: RwLock::new(Some(Payload {
                    body: body.clone(),
                    weight,
                    counters: counters.into(),
                })),
            }),
        );
        Ok(ttl)
    }
}

struct Expiry;

impl moka::Expiry<Key, Arc<Entry>> for Expiry {
    fn expire_after_create(&self, _: &Key, entry: &Arc<Entry>, _: Instant) -> Option<Duration> {
        Some(entry.ttl)
    }

    fn expire_after_update(
        &self,
        _: &Key,
        entry: &Arc<Entry>,
        _: Instant,
        _: Option<Duration>,
    ) -> Option<Duration> {
        Some(entry.ttl)
    }
}

impl Policy {
    fn lifetime(&self) -> Duration {
        let range = self.ttl.as_millis() * u128::from(self.ttl_jitter_percent.min(50)) / 100;
        let range = u64::try_from(range).expect("v1 TTL is u32 seconds");
        if range == 0 {
            return self.ttl;
        }
        self.ttl
            .saturating_sub(Duration::from_millis(rand::random_range(0..=range)))
    }
}
