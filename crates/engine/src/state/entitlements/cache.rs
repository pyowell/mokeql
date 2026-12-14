//! One cache belongs to exactly one bound provider and metadata generation.
//! Serialize refreshes per principal. A new marker retires the old grants
//! before I/O. Two verified tokens can then use the same latest answer.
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
    source: Box<dyn EntitlementResolver>,
    kind: &'static str,
    limit: usize,
    ttl: Duration,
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
    elapsed: Duration,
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
    sender: watch::Sender<Option<Answer>>,
    expires: Instant,
}

enum Action<'a> {
    Hit(Arc<Variables>),
    Wait(watch::Receiver<Option<Answer>>, Instant, bool),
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
            let _ = self.finish(Err(Denied::Unavailable));
        }
    }
}

impl Fill<'_> {
    fn finish(&mut self, mut answer: Answer) -> Answer {
        self.complete = true;
        let mut state = self.cache.state.lock().unwrap();
        let flight = state.flights.remove(self.principal).expect("one leader");
        state.elapsed += self.start.elapsed();
        state.fills += 1;
        if Instant::now() >= flight.expires {
            answer = Err(Denied::Timeout);
        }
        if let Ok(values) = &answer {
            if !state.retired {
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
        }
        let _ = flight.sender.send(Some(answer.clone()));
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
    pub(super) fn new(
        source: Box<dyn EntitlementResolver>,
        kind: &'static str,
        limit: usize,
        ttl: u64,
    ) -> Self {
        Self {
            source,
            kind,
            limit,
            ttl: Duration::from_secs(ttl),
            state: Mutex::default(),
        }
    }

    fn begin<'a>(
        &'a self,
        principal: &'a Principal,
        marker: &Marker,
    ) -> Result<Action<'a>, Denied> {
        let mut state = self.state.lock().unwrap();
        if state.retired {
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
        if let Some(flight) = state.flights.get(principal) {
            if flight.sender.receiver_count() >= MAX_WAITERS {
                return Err(Denied::Unavailable);
            }
            let same = &flight.marker == marker;
            let wait = Action::Wait(flight.sender.subscribe(), flight.expires, same);
            state.joined += u64::from(same);
            return Ok(wait);
        }
        let previous = state.remove(principal).and_then(|entry| {
            if &entry.marker == marker {
                entry.previous
            } else {
                Some(entry.marker)
            }
        });
        state.misses += 1;
        if state.flights.len() >= MAX_FILLS {
            return Err(Denied::Unavailable);
        }
        state.flights.insert(
            principal.clone(),
            Flight {
                marker: marker.clone(),
                sender: watch::Sender::new(None),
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

    async fn lookup(&self, lookup: Lookup<'_>) -> Answer {
        loop {
            match self.begin(lookup.principal, &lookup.marker)? {
                Action::Hit(values) => return Ok(values),
                Action::Read(mut fill) => {
                    let result = self.source.resolve(lookup).await;
                    return fill.finish(result.map(Arc::new));
                }
                Action::Wait(mut receiver, expires, same) => {
                    receiver.changed().await.map_err(|_| Denied::Unavailable)?;
                    if Instant::now() >= expires {
                        return Err(Denied::Timeout);
                    }
                    let values = receiver.borrow().clone().ok_or(Denied::Unavailable)??;
                    if same {
                        return Ok(values);
                    }
                    // A different marker may not consume this flight. Recheck
                    // against the refreshed slot before starting another read.
                }
            }
        }
    }
}

impl EntitlementResolver for Cache {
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
        writeln!(
            out,
            "mokeql_entitlement_fill_seconds_count{{source=\"{}\"}} {}",
            self.kind, state.fills
        )
        .unwrap();
        writeln!(
            out,
            "mokeql_entitlement_fill_seconds_sum{{source=\"{}\"}} {}",
            self.kind,
            state.elapsed.as_secs_f64()
        )
        .unwrap();
    }
}
