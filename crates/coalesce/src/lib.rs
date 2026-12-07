//! Request coalescing (singleflight): a request whose key equals that of a request already in
//! flight waits for that one's output instead of starting its own.
//!
//! The decision is `docs/adr/0018-request-coalescing-at-the-connector-client.md`. The engine
//! joins NDC `/query` requests at the connector client, keyed on the request as sent
//! ([`ndc::NdcKey`]); [`Flights`] is generic so that a later stampede guard can reuse it with
//! a key of its own.
//!
//! - **Only what is in flight is joined.** A flight's future removes its own entry from the map
//!   when it finishes or is dropped, before its output reaches the waiters, so nothing is kept
//!   for later requests: this stores nothing.
//! - **Whoever is polled drives the flight.** A flight is a [`Shared`] future; the map holds
//!   only a [`WeakShared`]. When the request that started it goes away, the others keep it
//!   going; when the last waiter is dropped, the flight's future is dropped, which cancels it.
//!   No task is spawned.
//! - **The write epoch.** [`Flights::bump_epoch`] marks a write as finished. A key built after
//!   it carries the new epoch ([`Flights::epoch`]), so it cannot join a flight that started
//!   before the write.
//! - **A key is hashed once.** An NDC key holds the whole request body, so hashing it is most of
//!   what a miss costs. [`Flights`] hashes each key once, with foldhash rather than the
//!   standard library's SipHash, and the map reuses that hash for the lookup, the insert and the
//!   removal. Keys stay exact: a lookup compares the whole key once the hashes match.

pub mod ndc;

use std::collections::HashMap;
use std::collections::hash_map;
use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};

/// A flight: the shared future of one call, which every waiter awaits.
pub type Flight<V> = Shared<BoxFuture<'static, V>>;

/// Whether a call started its flight or joined one already in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// It started the flight: no flight with its key was in flight.
    Led,
    /// It joined a flight another call had started.
    Joined,
}

/// How many calls led a flight and how many joined one, since the [`Flights`] was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub led: u64,
    pub joined: u64,
}

/// The flights in flight, by key, and the write epoch.
pub struct Flights<K, V> {
    map: Mutex<Map<K, V>>,
    /// Hashes each key once, when its call comes in ([`Hashed`]).
    hasher: foldhash::quality::RandomState,
    next_id: AtomicU64,
    epoch: AtomicU64,
    led: AtomicU64,
    joined: AtomicU64,
}

type Map<K, V> = HashMap<Arc<Hashed<K>>, Entry<V>, BuildHasherDefault<PassThrough>>;

/// A key with its hash, computed once. The map hashes only the stored hash ([`PassThrough`]);
/// equality compares the hashes first, then the keys in full.
struct Hashed<K> {
    hash: u64,
    key: K,
}

impl<K> Hash for Hashed<K> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

impl<K: PartialEq> PartialEq for Hashed<K> {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.key == other.key
    }
}

impl<K: Eq> Eq for Hashed<K> {}

/// The map's hasher: a [`Hashed`] key writes its stored hash, and this hands it back.
#[derive(Default)]
struct PassThrough(u64);

impl Hasher for PassThrough {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("only a Hashed key, which writes one u64, is hashed with PassThrough");
    }

    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
}

struct Entry<V> {
    /// Tells this flight apart from a later one under the same key.
    id: u64,
    flight: WeakShared<BoxFuture<'static, V>>,
}

impl<K, V> Default for Flights<K, V> {
    fn default() -> Self {
        Self {
            map: Mutex::new(HashMap::default()),
            hasher: foldhash::quality::RandomState::default(),
            next_id: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            led: AtomicU64::new(0),
            joined: AtomicU64::new(0),
        }
    }
}

impl<K, V> fmt::Debug for Flights<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flights")
            .field("in_flight", &self.lock().len())
            .field("epoch", &self.epoch())
            .field("counts", &self.counts())
            .finish()
    }
}

impl<K, V> Flights<K, V> {
    fn lock(&self) -> MutexGuard<'_, Map<K, V>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The write epoch: how many writes have finished. A key takes it when its flight starts.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Marks a write as finished: a key built from now on cannot join a flight keyed before.
    pub fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// A guard that bumps the epoch when it is dropped: when the write it guards ends, by any
    /// outcome, including being dropped itself.
    pub fn write_guard(&self) -> WriteGuard<'_, K, V> {
        WriteGuard(self)
    }

    /// How many calls led and joined so far.
    pub fn counts(&self) -> Counts {
        Counts {
            led: self.led.load(Ordering::Relaxed),
            joined: self.joined.load(Ordering::Relaxed),
        }
    }

    /// How many flights are in flight now.
    pub fn in_flight(&self) -> usize {
        self.lock().len()
    }
}

impl<K, V> Flights<K, V>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// The flight for `key`: the one in flight, joined, or a new one, started with `start()`.
    ///
    /// `start` runs under the map's lock, so it must only build the future (an `async` block),
    /// not run anything. The returned flight runs only when it is awaited.
    pub fn flight<F>(self: &Arc<Self>, key: K, start: impl FnOnce() -> F) -> (Flight<V>, Role)
    where
        F: Future<Output = V> + Send + 'static,
    {
        let key = Arc::new(Hashed {
            hash: self.hasher.hash_one(&key),
            key,
        });
        let mut map = self.lock();
        let slot = match map.entry(Arc::clone(&key)) {
            hash_map::Entry::Occupied(entry) => match entry.get().flight.upgrade() {
                Some(flight) => {
                    drop(map);
                    self.joined.fetch_add(1, Ordering::Relaxed);
                    return (flight, Role::Joined);
                }
                // Its last waiter is being dropped: this call starts a flight in its place.
                None => Slot::Stale(entry),
            },
            hash_map::Entry::Vacant(entry) => Slot::Vacant(entry),
        };
        // `start` runs before the guard exists: if it panics, nothing that locks the map is
        // dropped while the map is locked.
        let call = start();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let remove = RemoveOnDrop {
            flights: Arc::clone(self),
            key,
            id,
        };
        let flight = async move {
            let output = call.await;
            // The entry goes before the output reaches any waiter: a call that comes after
            // this starts a flight of its own.
            drop(remove);
            output
        }
        .boxed()
        .shared();
        let weak = flight
            .downgrade()
            .expect("a flight that was never polled has not finished");
        let entry = Entry { id, flight: weak };
        match slot {
            Slot::Stale(mut stale) => {
                stale.insert(entry);
            }
            Slot::Vacant(vacant) => {
                vacant.insert(entry);
            }
        }
        drop(map);
        self.led.fetch_add(1, Ordering::Relaxed);
        (flight, Role::Led)
    }

    /// Joins the flight for `key` or starts one with `start()`, and waits for its output.
    pub async fn run<F>(self: &Arc<Self>, key: K, start: impl FnOnce() -> F) -> (V, Role)
    where
        F: Future<Output = V> + Send + 'static,
    {
        let (flight, role) = self.flight(key, start);
        (flight.await, role)
    }
}

/// Where a starting flight goes in the map: a free slot, or the place of a flight whose last
/// waiter is being dropped.
enum Slot<'a, K, V> {
    Vacant(hash_map::VacantEntry<'a, Arc<Hashed<K>>, Entry<V>>),
    Stale(hash_map::OccupiedEntry<'a, Arc<Hashed<K>>, Entry<V>>),
}

/// Removes a flight's entry when the flight finishes or is dropped, if the entry is still
/// that flight's: a newer flight under the same key may already be in its place.
struct RemoveOnDrop<K: Hash + Eq, V> {
    flights: Arc<Flights<K, V>>,
    key: Arc<Hashed<K>>,
    id: u64,
}

impl<K: Hash + Eq, V> Drop for RemoveOnDrop<K, V> {
    fn drop(&mut self) {
        let mut map = self.flights.lock();
        if let hash_map::Entry::Occupied(entry) = map.entry(Arc::clone(&self.key))
            && entry.get().id == self.id
        {
            entry.remove();
        }
    }
}

/// Bumps the write epoch when dropped ([`Flights::write_guard`]).
pub struct WriteGuard<'a, K, V>(&'a Flights<K, V>);

impl<K, V> Drop for WriteGuard<'_, K, V> {
    fn drop(&mut self) {
        self.0.bump_epoch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::oneshot;
    use futures::future::join_all;
    use std::sync::atomic::AtomicUsize;

    type Output = Result<u32, Arc<str>>;
    type TestFlights = Flights<String, Output>;

    /// A fake call: counts its calls and holds each one until the test releases it.
    #[derive(Default)]
    struct Fake {
        calls: AtomicUsize,
        dropped: Arc<AtomicUsize>,
        gates: Mutex<Vec<oneshot::Sender<Output>>>,
    }

    struct CountDrop(Arc<AtomicUsize>);
    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Fake {
        fn call(&self) -> impl Future<Output = Result<u32, Arc<str>>> + Send + 'static {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let (sender, receiver) = oneshot::channel();
            self.gates.lock().unwrap().push(sender);
            let dropped = CountDrop(Arc::clone(&self.dropped));
            async move {
                let _dropped = dropped;
                receiver.await.unwrap_or_else(|_| Err("cancelled".into()))
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        /// Answers every call waiting so far with `output`.
        fn release(&self, output: &Result<u32, Arc<str>>) {
            for gate in self.gates.lock().unwrap().drain(..) {
                let _ = gate.send(output.clone());
            }
        }
    }

    fn start(
        flights: &Arc<TestFlights>,
        fake: &Fake,
        key: &str,
    ) -> (Flight<Result<u32, Arc<str>>>, Role) {
        flights.flight(key.to_owned(), || fake.call())
    }

    #[tokio::test]
    async fn the_same_key_joins_one_call() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let started: Vec<_> = (0..5).map(|_| start(&flights, &fake, "a")).collect();
        let roles: Vec<Role> = started.iter().map(|(_, role)| *role).collect();
        assert_eq!(roles[0], Role::Led);
        assert!(roles[1..].iter().all(|role| *role == Role::Joined));
        assert_eq!(fake.calls(), 1);
        fake.release(&Ok(7));
        let outputs = join_all(started.into_iter().map(|(flight, _)| flight)).await;
        assert_eq!(outputs, vec![Ok(7); 5]);
        assert_eq!(flights.counts(), Counts { led: 1, joined: 4 });
        assert_eq!(flights.in_flight(), 0);
    }

    #[tokio::test]
    async fn a_different_key_never_joins() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let (a, role_a) = start(&flights, &fake, "a");
        let (b, role_b) = start(&flights, &fake, "b");
        assert_eq!((role_a, role_b), (Role::Led, Role::Led));
        assert_eq!(fake.calls(), 2);
        fake.release(&Ok(1));
        assert_eq!((a.await, b.await), (Ok(1), Ok(1)));
    }

    #[tokio::test]
    async fn followers_get_the_output_when_the_leader_is_dropped() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let (leader, _) = start(&flights, &fake, "a");
        let (follower, role) = start(&flights, &fake, "a");
        assert_eq!(role, Role::Joined);
        // The leader polls once (the call starts), then its client goes away.
        assert!(futures::poll!(leader.clone()).is_pending());
        drop(leader);
        fake.release(&Ok(3));
        assert_eq!(follower.await, Ok(3));
        assert_eq!(fake.calls(), 1);
        assert_eq!(fake.dropped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dropping_every_waiter_cancels_the_call_and_removes_the_entry() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let (leader, _) = start(&flights, &fake, "a");
        let (follower, _) = start(&flights, &fake, "a");
        assert!(futures::poll!(leader.clone()).is_pending());
        assert_eq!(flights.in_flight(), 1);
        drop(leader);
        assert_eq!(fake.dropped.load(Ordering::SeqCst), 0);
        drop(follower);
        // The call's future was dropped, so the request to the connector is cancelled.
        assert_eq!(fake.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(flights.in_flight(), 0);
    }

    #[tokio::test]
    async fn a_call_after_completion_makes_a_new_call() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let (first, _) = start(&flights, &fake, "a");
        fake.release(&Ok(1));
        assert_eq!(first.await, Ok(1));
        let (second, role) = start(&flights, &fake, "a");
        assert_eq!(role, Role::Led);
        assert_eq!(fake.calls(), 2);
        fake.release(&Ok(2));
        assert_eq!(second.await, Ok(2));
    }

    #[tokio::test]
    async fn a_waiter_holding_a_finished_flight_does_not_keep_it_joinable() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let (leader, _) = start(&flights, &fake, "a");
        let (follower, _) = start(&flights, &fake, "a");
        fake.release(&Ok(1));
        assert_eq!(leader.await, Ok(1));
        // The follower has not read the output yet, but the flight has finished: a new call
        // with the same key starts its own.
        let (_, role) = start(&flights, &fake, "a");
        assert_eq!(role, Role::Led);
        assert_eq!(follower.await, Ok(1));
    }

    #[tokio::test]
    async fn an_epoch_bump_keeps_later_keys_apart() {
        // The epoch is part of the key, so the NDC key builder reads it when a flight starts;
        // here the key is the epoch and the text, as `NdcKey` makes it.
        let flights: Arc<Flights<(u64, String), u32>> = Arc::new(Flights::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let call = |calls: &Arc<AtomicUsize>| {
            let calls = Arc::clone(calls);
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                futures::future::pending::<u32>().await
            }
        };
        let (before, _) = flights.flight((flights.epoch(), "q".to_owned()), call(&calls));
        {
            let _write = flights.write_guard();
        }
        let (after, role) = flights.flight((flights.epoch(), "q".to_owned()), call(&calls));
        assert_eq!(role, Role::Led);
        assert_eq!(flights.epoch(), 1);
        assert_eq!(flights.in_flight(), 2);
        drop((before, after));
    }

    #[tokio::test]
    async fn every_waiter_sees_an_error() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let started: Vec<_> = (0..3).map(|_| start(&flights, &fake, "a")).collect();
        fake.release(&Err("connector down".into()));
        for (flight, _) in started {
            assert_eq!(flight.await, Err("connector down".into()));
        }
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test]
    async fn a_cancelled_flight_does_not_remove_a_newer_one() {
        let flights = Arc::new(TestFlights::default());
        let fake = Fake::default();
        let (old, _) = start(&flights, &fake, "a");
        assert!(futures::poll!(old.clone()).is_pending());
        // A newer flight takes the key's place while the old one is still alive. (In the
        // engine this happens when the old flight's last waiter is being dropped as a new
        // call looks the key up and finds it can no longer upgrade it.)
        let id = flights.next_id.fetch_add(1, Ordering::Relaxed);
        let newer = async { Ok::<u32, Arc<str>>(9) }.boxed().shared();
        let key = "a".to_owned();
        flights.lock().insert(
            Arc::new(Hashed {
                hash: flights.hasher.hash_one(&key),
                key,
            }),
            Entry {
                id,
                flight: newer.downgrade().unwrap(),
            },
        );
        drop(old);
        // The old flight's guard ran and left the newer entry alone.
        assert_eq!(flights.in_flight(), 1);
        let (joined, role) = start(&flights, &fake, "a");
        assert_eq!(role, Role::Joined);
        assert_eq!(joined.await, Ok(9));
        drop(newer);
    }
}
