//! One cache belongs to exactly one bound provider and metadata generation.
//! Serialize refreshes per principal. A new marker retires the old grants
//! before I/O. Two verified tokens can then use the same latest answer.
//! Both indexes share the provider's byte budget (at most 32 MiB).
//! Only in-flight requests retain additional principal keys (MAX_FILLS).
use super::{Denied, EntitlementResolver, Lookup, Resolution, Variables, authn};
use authn::entitlements::{Principal, TokenMarker};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

const MAX_FILLS: usize = 256;
const MAX_WAITERS: usize = 256;
type Marker = Option<TokenMarker>;
type Answer = Result<Arc<Variables>, Denied>;

pub(super) struct Cache {
    source: Arc<dyn EntitlementResolver>,
    kind: &'static str,
    limit: usize,
    ttl: Duration,
    timeout: Duration,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    retired: bool,
    entries: HashMap<Principal, Entry>,
    fifo: BTreeMap<u64, Principal>,
    bytes: usize,
    flights: HashMap<Principal, Flight>,
    hits: u64,
    misses: u64,
    joined: u64,
    evictions: u64,
    fills: u64,
    failures: u64,
    success_time: Duration,
    denial_time: Duration,
}

struct Entry {
    marker: Marker,
    previous: Option<Marker>,
    values: Arc<Variables>,
    expires: Instant,
    sequence: u64,
    bytes: usize,
}

struct Flight {
    marker: Marker,
    sender: Option<watch::Sender<Option<Answer>>>,
    expires: Instant,
}

pub(super) enum Event {
    Hit,
    Cap,
    Reload,
    Cancelled,
}

enum Action<'a> {
    Hit(Arc<Variables>),
    Wait {
        receiver: watch::Receiver<Option<Answer>>,
        same_marker: bool,
        deadline: Instant,
    },
    Read(Fill<'a>),
}

/// Also runs on cancellation. Dropping the sender wakes all waiters with
/// a denial and frees admission for a retry, even if the client went away.
struct Fill<'a> {
    cache: &'a Cache,
    principal: &'a Principal,
    previous: Option<Marker>,
    start: Instant,
    complete: bool,
}

impl Drop for Fill<'_> {
    fn drop(&mut self) {
        if !self.complete {
            let _ = self.finish::<true>(Err(Denied::Unavailable));
        }
    }
}

impl Fill<'_> {
    fn finish<const CANCELLED: bool>(&mut self, mut answer: Answer) -> Answer {
        self.complete = true;
        let mut state = self.cache.state.lock().unwrap();
        let flight = state.flights.remove(self.principal).expect("one leader");
        state.fills += 1;
        if Instant::now() >= flight.expires {
            answer = Err(Denied::Timeout);
        }
        if let Ok(values) = &answer {
            state.success_time += self.start.elapsed();
            if !state.retired && self.cache.limit != 0 {
                let entry = Entry {
                    bytes: weight(
                        self.principal,
                        &flight.marker,
                        self.previous.as_ref(),
                        values,
                    ),
                    values: Arc::clone(values),
                    marker: flight.marker,
                    previous: self.previous.take(),
                    expires: flight.expires,
                    sequence: state.fills,
                };
                state.insert(self.principal, entry, self.cache.limit);
            }
        } else {
            state.failures += 1;
            state.denial_time += self.start.elapsed();
        }
        if !CANCELLED && let Some(sender) = flight.sender {
            let _ = sender.send(Some(answer.clone()));
        }
        answer
    }
}

// Charge the two indexes, pointer and allocation overhead, both markers,
// typed JSON storage (including unused vector capacity) and owned strings.
// Adapters admit only scalar values and flat arrays of scalars.
fn weight(
    principal: &Principal,
    marker: &Marker,
    previous: Option<&Marker>,
    values: &Variables,
) -> usize {
    let marker_bytes = |m: &Marker| match m {
        Some(TokenMarker::Webhook(s)) => s.capacity(),
        _ => 0,
    };
    let string_bytes = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => s.capacity() + 16,
        _ => 0,
    };
    // Include the first B-tree leaf even for one mapped variable.
    let mut bytes = 1024
        + size_of::<Entry>()
        + principal.issuer().len()
        + principal.subject().len()
        + marker_bytes(marker)
        + previous.map_or(0, marker_bytes);
    for (name, value) in values {
        bytes += 256 + name.to_string().len() + string_bytes(value);
        if let serde_json::Value::Array(list) = value {
            bytes += list.capacity() * size_of::<serde_json::Value>()
                + list.iter().map(string_bytes).sum::<usize>();
        }
    }
    bytes
}

impl State {
    fn remove(&mut self, principal: &Principal) -> Option<Entry> {
        let old = self.entries.remove(principal)?;
        self.fifo.remove(&old.sequence);
        self.bytes -= old.bytes;
        Some(old)
    }

    fn insert(&mut self, principal: &Principal, entry: Entry, limit: usize) {
        if entry.bytes > limit {
            return;
        }
        while self.bytes > limit - entry.bytes {
            let oldest = self.fifo.first_key_value().unwrap().1.clone();
            self.remove(&oldest);
            self.evictions += 1;
        }
        self.bytes += entry.bytes;
        self.fifo.insert(entry.sequence, principal.clone());
        self.entries.insert(principal.clone(), entry);
    }
}

impl Cache {
    pub(super) fn file(&self) -> Option<Direct> {
        (self.kind == "file").then(|| Direct(self.source.clone()))
    }

    pub(super) fn new(
        source: Box<dyn EntitlementResolver>,
        kind: &'static str,
        provider: &super::Provider,
    ) -> Self {
        Self {
            source: source.into(),
            kind,
            limit: provider.cache_bytes,
            ttl: Duration::from_secs(provider.ttl_seconds),
            timeout: Duration::from_millis(provider.timeout_ms.into()),
            state: Mutex::default(),
        }
    }

    /// Separate bounded flights with no stored grants or live token slots.
    pub(super) fn for_preview(
        source: Box<dyn EntitlementResolver>,
        provider: &super::Provider,
    ) -> Self {
        let mut cache = Self::new(source, "preview", provider);
        cache.limit = 0;
        cache
    }

    fn begin<'a>(
        &'a self,
        principal: &'a Principal,
        marker: &Marker,
        event: &mut impl FnMut(Event),
    ) -> Result<Action<'a>, Denied> {
        let mut state = self.state.lock().unwrap();
        if state.retired {
            event(Event::Reload);
            return Err(Denied::Invalid);
        }
        let start = Instant::now();
        if let Some(entry) = state.entries.get(principal)
            && start < entry.expires
            && (&entry.marker == marker || entry.previous.as_ref() == Some(marker))
        {
            let values = Arc::clone(&entry.values);
            state.hits += 1;
            return Ok(Action::Hit(values));
        }
        if let Some(flight) = state.flights.get_mut(principal) {
            let sender = flight
                .sender
                .get_or_insert_with(|| watch::Sender::new(None));
            if sender.receiver_count() >= MAX_WAITERS {
                event(Event::Cap);
                return Err(Denied::Unavailable);
            }
            let same = &flight.marker == marker;
            let wait = Action::Wait {
                receiver: sender.subscribe(),
                same_marker: same,
                deadline: (start + self.timeout).min(flight.expires),
            };
            state.joined += u64::from(same);
            return Ok(wait);
        }
        state.misses += 1;
        if state.flights.len() >= MAX_FILLS {
            event(Event::Cap);
            return Err(Denied::Unavailable);
        }
        // Only an admitted refresh can supersede a live grant.
        let previous = state.remove(principal).and_then(|entry| {
            if &entry.marker == marker {
                entry.previous
            } else {
                Some(entry.marker)
            }
        });
        state.flights.insert(
            principal.clone(),
            Flight {
                marker: marker.clone(),
                sender: None,
                expires: start + self.ttl,
            },
        );
        Ok(Action::Read(Fill {
            cache: self,
            principal,
            previous,
            start,
            complete: false,
        }))
    }

    fn lookup<'a>(&'a self, lookup: Lookup<'a>) -> impl Future<Output = Answer> + 'a {
        self.observe(lookup, |_| {})
    }

    pub(super) async fn observe(&self, lookup: Lookup<'_>, mut event: impl FnMut(Event)) -> Answer {
        // A new marker can queue behind another read. Charge every wait
        // and any subsequent read against the same original deadline.
        let mut queued_until = None;
        loop {
            match self.begin(lookup.principal, &lookup.marker, &mut event)? {
                Action::Hit(values) => {
                    event(Event::Hit);
                    return Ok(values);
                }
                Action::Read(mut fill) => {
                    let read = self.source.resolve(lookup);
                    let result = match queued_until {
                        None => read.await,
                        Some(end) => tokio::time::timeout_at(end, read)
                            .await
                            .unwrap_or(Err(Denied::Timeout)),
                    };
                    return fill.finish::<false>(result.map(Arc::new));
                }
                Action::Wait {
                    mut receiver,
                    same_marker,
                    deadline,
                } => {
                    let end = *queued_until.get_or_insert(deadline);
                    tokio::time::timeout_at(end, receiver.changed())
                        .await
                        .map_err(|_| Denied::Timeout)?
                        .map_err(|_| {
                            event(Event::Cancelled);
                            Denied::Unavailable
                        })?;
                    if Instant::now() >= end {
                        return Err(Denied::Timeout);
                    }
                    let values = receiver.borrow().clone().ok_or(Denied::Unavailable)??;
                    if same_marker {
                        return Ok(values);
                    }
                    // A different marker may not consume this flight. Recheck
                    // against the refreshed slot before starting another read.
                }
            }
        }
    }
}

pub(super) struct Direct(Arc<dyn EntitlementResolver>);

impl EntitlementResolver for Direct {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        self.0.resolve(lookup)
    }
}

impl EntitlementResolver for Cache {
    fn working_sets(&self) -> Option<Box<dyn EntitlementResolver>> {
        Some(Box::new(self.file()?))
    }

    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async move { self.lookup(lookup).await.map(Arc::unwrap_or_clone) })
    }

    fn retire(&self) {
        let mut state = self.state.lock().unwrap();
        state.retired = true;
        state.entries = HashMap::new();
        state.fifo = BTreeMap::new();
        state.bytes = 0;
    }

    fn write_metrics(&self, out: &mut String) {
        let state = self.state.lock().unwrap();
        for (name, kind, value) in [
            ("entries", "gauge", state.entries.len() as u64),
            ("bytes", "gauge", state.bytes as u64),
            ("in_flight", "gauge", state.flights.len() as u64),
            ("hits_total", "counter", state.hits),
            ("misses_total", "counter", state.misses),
            ("joined_total", "counter", state.joined),
            ("evictions_total", "counter", state.evictions),
            ("failures_total", "counter", state.failures),
            ("fills_total", "counter", state.fills),
        ] {
            writeln!(
                out,
                "# TYPE mokeql_entitlement_{name} {kind}\nmokeql_entitlement_{name} {value}"
            )
            .unwrap();
        }
        writeln!(out, "# TYPE mokeql_entitlement_fill_seconds summary").unwrap();
        for (outcome, count, elapsed) in [
            ("success", state.fills - state.failures, state.success_time),
            ("denied", state.failures, state.denial_time),
        ] {
            let source = self.kind;
            writeln!(
                out,
                "mokeql_entitlement_fill_seconds_count{{source=\"{source}\",outcome=\"{outcome}\"}} {count}"
            ).unwrap();
            writeln!(
                out,
                "mokeql_entitlement_fill_seconds_sum{{source=\"{source}\",outcome=\"{outcome}\"}} {}",
                elapsed.as_secs_f64()
            ).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Slow;
    impl EntitlementResolver for Slow {
        fn resolve<'a>(&'a self, _: Lookup<'a>) -> Resolution<'a> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(80)).await;
                Ok(Variables::new())
            })
        }
    }

    fn slow_cache() -> Cache {
        Cache {
            source: Arc::new(Slow),
            kind: "model",
            limit: 2048,
            ttl: Duration::from_secs(30),
            timeout: Duration::from_millis(100),
            state: Mutex::default(),
        }
    }

    fn lookup(principal: &Principal, token: u8) -> Lookup<'_> {
        Lookup {
            principal,
            marker: Some(TokenMarker::Jwt([token; 32])),
            metadata_version: 1,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fill_limit_denies_rotation_without_discarding_the_live_grant() {
        let cache = slow_cache();
        let user = Principal::from_verified("issuer", "user").unwrap();
        let first = cache.lookup(lookup(&user, 1)).await.unwrap();
        let others: Vec<_> = (0..256)
            .map(|i| Principal::from_verified("issuer", &i.to_string()).unwrap())
            .collect();
        let mut leaders = Vec::new();
        for other in &others {
            let mut read = tokio_test::task::spawn(cache.lookup(lookup(other, 1)));
            assert!(read.poll().is_pending());
            leaders.push(read);
        }

        let rotate = || cache.lookup(lookup(&user, 2));
        assert_eq!(rotate().await.unwrap_err(), Denied::Unavailable);
        let hit = cache.lookup(lookup(&user, 1)).await.unwrap();
        assert!(Arc::ptr_eq(&first, &hit));
        drop(leaders.pop().unwrap());
        assert!(rotate().await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_a_leader_denies_every_waiter_and_leaves_a_miss() {
        let cache = slow_cache();
        let user = Principal::from_verified("issuer", "user").unwrap();
        let read = || tokio_test::task::spawn(cache.lookup(lookup(&user, 1)));
        let mut leader = read();
        assert!(leader.poll().is_pending());
        let mut waiters = [read(), read()];
        for waiter in &mut waiters {
            assert!(waiter.poll().is_pending());
        }
        drop(leader);
        for waiter in waiters {
            assert_eq!(waiter.await.unwrap_err(), Denied::Unavailable);
        }

        let mut retry = read();
        assert!(retry.poll().is_pending());
        assert!(retry.await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn waiter_limit_rejects_only_excess_and_releases_cancelled_places() {
        let cache = slow_cache();
        let user = Principal::from_verified("issuer", "user").unwrap();
        let read = || tokio_test::task::spawn(cache.lookup(lookup(&user, 1)));
        let mut leader = read();
        assert!(leader.poll().is_pending());
        let mut waiters = Vec::new();
        for _ in 0..256 {
            let mut waiter = read();
            assert!(waiter.poll().is_pending());
            waiters.push(waiter);
        }
        assert_eq!(read().await.unwrap_err(), Denied::Unavailable);
        drop(waiters.pop().unwrap());
        let mut replacement = read();
        assert!(replacement.poll().is_pending());
        waiters.push(replacement);
        let answer = leader.await.unwrap();
        for waiter in waiters {
            assert!(Arc::ptr_eq(&answer, &waiter.await.unwrap()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn changing_marker_does_not_restart_the_deadline() {
        let cache = slow_cache();
        let principal = Principal::from_verified("issuer", "user").unwrap();
        let read = |token| cache.lookup(lookup(&principal, token));
        let (first, second) = tokio::join!(biased; read(1), read(2));
        assert!(first.is_ok());
        assert_eq!(second.unwrap_err(), Denied::Timeout);
        assert!(read(2).await.is_ok());
    }
}
