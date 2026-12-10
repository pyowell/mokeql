//! Admission control for the engine's request routes ([ADR 0020], section 7).
//!
//! At most [`Limits::in_flight`] (L) requests are in flight on a node. When L
//! are, a request waits in a FIFO queue of at most [`Limits::queue`] (Q)
//! requests, for at most [`Limits::wait`] (W). Past either bound it is shed at
//! once: `503` with `Retry-After: 1` and a reason ([`Shed`]) in the
//! [`mokeql_brand::OVERLOAD_REASON_HEADER`] header. The [`AdmissionLayer`]
//! runs before authentication and before the body is read, so a shed request
//! costs a header parse and a `503`.
//!
//! The permits are a `tokio::sync::Semaphore`, which hands them out in the
//! order the waiters asked, and never to a newcomer while a waiter is queued:
//! that is the FIFO queue. A waiter count bounds it, and a `tokio` timeout
//! bounds each wait. A request joins the semaphore's queue when its future
//! is first polled, right after its fast path failed; a permit freed in that
//! instant can go to a newcomer first. Among the requests already waiting,
//! the order is strict.
//!
//! **What holds a permit.** A request holds its permit until the routes have
//! returned its response head; the body, already buffered on every route,
//! is written after. A WebSocket upgrade holds one only until its `101`.
//!
//! **The connection bound** ([`connections`], ADR 0020 section 4) is the
//! server's, not the layer's: a connection past it gets the same `503`
//! ([`ConnectionRefused`], [`Shed::ConnectionBound`]) on its first request,
//! answered by the layer. `/health` is exempt from the layer, but answers
//! that `503` itself while the node is [`connections::ConnectionBound::full`]
//! or on a connection past the bound (#175); admission's own sheds leave it
//! at `200`.
//!
//! **Request coalescing** ([ADR 0018], #120, not on main). A request that
//! joins a connector flight is still a request in flight: it is admitted here
//! like any other and holds its permit, which is what bounds the flight map
//! to L entries (ADR 0020, section 2). When coalescing lands, its joined
//! share is counted beside [`metrics::ADMITTED`] in [`metrics`].
//!
//! [ADR 0020]: ../../docs/adr/0020-session-and-cache-model-for-high-concurrency.md
//! [ADR 0018]: ../../docs/adr/0018-request-coalescing-at-the-connector-client.md

pub mod connections;
mod layer;
pub mod metrics;
pub mod settings;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
// tokio's, so that tests can pause the clock; std's underneath otherwise.
use tokio::time::Instant;

pub use layer::{
    ADMISSION_WAIT, AdmissionLayer, AdmissionService, Classify, ConnectionRefused,
    OVERLOADED_MESSAGE, ResponseFuture, ShedResponse, insert_overload_headers,
    prepend_admission_wait,
};
use metrics::Metrics;

/// The bounds of admission control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// L: requests in flight per node.
    pub in_flight: usize,
    /// Q: requests waiting for a permit.
    pub queue: usize,
    /// W: the longest a request waits for a permit.
    pub wait: Duration,
}

/// The engine's bounds when no setting changes them ([`settings`]): ADR 0020
/// section 7's proposal, L = 256, Q = 512 and W = 10 ms
/// (`docs/adr/0020/as-built/173-admission-tuning.md`).
pub const LIMITS: Limits = settings::DEFAULT_LIMITS;

/// Why a request was shed: the value of the reason header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shed {
    /// Q requests were already waiting.
    QueueFull,
    /// The request waited W without getting a permit.
    WaitTimeout,
    /// The request came on a new connection past the node's connection
    /// bound ([`connections`], ADR 0020 section 4); the connection is closed
    /// after the answer. Counted by [`connections::ConnectionBound`], not by
    /// admission's shed counter.
    ConnectionBound,
}

impl Shed {
    /// The reason header's value.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::QueueFull => "queue_full",
            Self::WaitTimeout => "wait_timeout",
            Self::ConnectionBound => "connection_bound",
        }
    }
}

/// A request's permit: one of the L, released when dropped.
#[derive(Debug)]
pub struct Admitted {
    _permit: OwnedSemaphorePermit,
}

/// A place in the queue, taken by [`Admission::enqueue`]; dropping it (the
/// request's future dropped while it waits, say) frees it.
#[derive(Debug)]
pub struct Waiting {
    admission: Arc<Admission>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.admission.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One node's admission state: its permits, its queue and its metrics.
#[derive(Debug)]
pub struct Admission {
    limits: Limits,
    permits: Arc<Semaphore>,
    waiting: AtomicUsize,
    metrics: Metrics,
}

impl Admission {
    pub fn new(limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            limits,
            permits: Arc::new(Semaphore::new(limits.in_flight)),
            waiting: AtomicUsize::new(0),
            metrics: Metrics::default(),
        })
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The path every request below the limit takes: a permit now, or
    /// `None` when L are in flight or requests are queued (a newcomer never
    /// passes a waiter).
    pub fn try_admit(&self) -> Option<Admitted> {
        let permit = Arc::clone(&self.permits).try_acquire_owned().ok()?;
        self.metrics.admitted();
        Some(Admitted { _permit: permit })
    }

    /// A place in the queue, or [`Shed::QueueFull`] when Q are waiting.
    pub fn enqueue(self: &Arc<Self>) -> Result<Waiting, Shed> {
        let queue = self.limits.queue;
        let taken = self
            .waiting
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < queue).then_some(n + 1)
            });
        if let Ok(before) = taken {
            self.metrics.waiting(before + 1);
            Ok(Waiting {
                admission: Arc::clone(self),
            })
        } else {
            self.metrics.shed(Shed::QueueFull, None);
            Err(Shed::QueueFull)
        }
    }

    /// Waits in the queue until `since` + W: the permit and how long it
    /// waited, or [`Shed::WaitTimeout`] and how long it waited. The deadline
    /// counts from the request's arrival, not from this future's first poll.
    ///
    /// **W holds for every admitted request.** On a busy runtime a waiter
    /// handed a permit before its deadline can be polled after it (#164
    /// measured waits of up to 256 ms against W = 10 ms). Such a waiter is
    /// shed with [`Shed::WaitTimeout`] like one whose timer fired, and the
    /// permit goes back at once to the next waiter (#173).
    pub async fn wait(
        self: &Arc<Self>,
        place: Waiting,
        since: Instant,
    ) -> Result<(Admitted, Duration), (Shed, Duration)> {
        let deadline = since + self.limits.wait;
        let permit =
            tokio::time::timeout_at(deadline, Arc::clone(&self.permits).acquire_owned()).await;
        drop(place);
        let waited = since.elapsed();
        // The semaphore is never closed, so an acquire error cannot happen;
        // it would count as a timeout. A permit found late is dropped here,
        // which hands it to the next waiter.
        match permit {
            Ok(Ok(permit)) if waited <= self.limits.wait => {
                self.metrics.admitted();
                self.metrics.admitted_after(waited);
                Ok((Admitted { _permit: permit }, waited))
            }
            _ => {
                self.metrics.shed(Shed::WaitTimeout, Some(waited));
                Err((Shed::WaitTimeout, waited))
            }
        }
    }

    /// [`Self::try_admit`], then the queue: the permit and how long it
    /// waited, if it did.
    pub async fn admit(self: &Arc<Self>) -> Result<(Admitted, Option<Duration>), Shed> {
        if let Some(admitted) = self.try_admit() {
            return Ok((admitted, None));
        }
        let since = Instant::now();
        let place = self.enqueue()?;
        self.wait(place, since)
            .await
            .map(|(admitted, waited)| (admitted, Some(waited)))
            .map_err(|(shed, _)| shed)
    }

    /// Requests holding a permit now.
    pub fn in_flight(&self) -> usize {
        self.limits.in_flight - self.permits.available_permits()
    }

    /// Requests waiting for a permit now.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Acquire)
    }

    /// The counters and the wait histogram so far, with the gauges now.
    pub fn metrics(&self) -> metrics::Snapshot {
        self.metrics.snapshot(self.in_flight(), self.waiting())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(in_flight: usize, queue: usize, wait_ms: u64) -> Limits {
        Limits {
            in_flight,
            queue,
            wait: Duration::from_millis(wait_ms),
        }
    }

    #[test]
    fn the_engine_limits_are_adr_0020s_proposal() {
        assert_eq!(LIMITS, limits(256, 512, 10));
    }

    #[test]
    fn the_reasons_are_the_header_values() {
        assert_eq!(Shed::QueueFull.reason(), "queue_full");
        assert_eq!(Shed::WaitTimeout.reason(), "wait_timeout");
        assert_eq!(Shed::ConnectionBound.reason(), "connection_bound");
    }

    #[tokio::test(start_paused = true)]
    async fn below_the_limit_a_request_is_admitted_without_waiting() {
        let admission = Admission::new(limits(2, 1, 10));
        let first = admission.admit().await.expect("admitted");
        let second = admission.admit().await.expect("admitted");
        assert!(first.1.is_none() && second.1.is_none());
        assert_eq!(admission.in_flight(), 2);
        drop(first);
        assert_eq!(admission.in_flight(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn past_the_queue_bound_a_request_is_shed_at_once() {
        let admission = Admission::new(limits(1, 2, 10));
        let _held = admission.try_admit().expect("admitted");
        let one = admission.enqueue().expect("a place");
        let two = admission.enqueue().expect("a place");
        assert_eq!(admission.waiting(), 2);
        assert_eq!(admission.enqueue().unwrap_err(), Shed::QueueFull);
        assert_eq!(admission.waiting(), 2);
        drop(one);
        let three = admission.enqueue().expect("a place freed");
        drop((two, three));
        assert_eq!(admission.waiting(), 0);
        let m = admission.metrics();
        assert_eq!((m.shed_queue_full, m.waiting_max), (1, 2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_at_most_w_then_is_shed() {
        let admission = Admission::new(limits(1, 4, 10));
        let _held = admission.try_admit().expect("admitted");
        let since = Instant::now();
        let place = admission.enqueue().expect("a place");
        let (shed, waited) = admission.wait(place, since).await.unwrap_err();
        assert_eq!(shed, Shed::WaitTimeout);
        // tokio's paused clock moves in whole milliseconds.
        assert!((Duration::from_millis(10)..=Duration::from_millis(11)).contains(&waited));
        assert_eq!(admission.waiting(), 0);
        let m = admission.metrics();
        assert_eq!((m.shed_wait_timeout, m.wait.count), (1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_counts_from_arrival_not_from_the_first_poll() {
        let admission = Admission::new(limits(1, 4, 10));
        let _held = admission.try_admit().expect("admitted");
        let since = Instant::now();
        let place = admission.enqueue().expect("a place");
        // The request is polled 6 ms after it arrived: 4 ms of W are left.
        tokio::time::advance(Duration::from_millis(6)).await;
        let started = Instant::now();
        let (shed, waited) = admission.wait(place, since).await.unwrap_err();
        assert_eq!(shed, Shed::WaitTimeout);
        assert!((Duration::from_millis(4)..=Duration::from_millis(5)).contains(&started.elapsed()));
        assert!((Duration::from_millis(10)..=Duration::from_millis(11)).contains(&waited));
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_gets_the_permit_released_within_w() {
        let admission = Admission::new(limits(1, 4, 10));
        let held = admission.try_admit().expect("admitted");
        let waiter = {
            let admission = Arc::clone(&admission);
            tokio::spawn(async move { admission.admit().await })
        };
        tokio::time::sleep(Duration::from_millis(4)).await;
        assert_eq!(admission.waiting(), 1);
        // A newcomer does not pass the waiter.
        assert!(admission.try_admit().is_none());
        drop(held);
        let (_admitted, waited) = waiter.await.expect("joined").expect("admitted");
        let waited = waited.expect("it waited");
        assert!((Duration::from_millis(4)..=Duration::from_millis(5)).contains(&waited));
        let m = admission.metrics();
        assert_eq!((m.admitted, m.admitted_after_wait), (2, 1));
    }

    /// Polls `future` once, as a runtime would when it is woken.
    pub(crate) fn poll_once<F: std::future::Future>(
        future: std::pin::Pin<&mut F>,
    ) -> std::task::Poll<F::Output> {
        future.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    }

    /// A waiter handed the permit within W but polled only after W (a busy
    /// runtime) is shed, not admitted, and the permit goes to the next one.
    #[tokio::test(start_paused = true)]
    async fn a_waiter_woken_after_w_is_shed_and_passes_the_permit_on() {
        let admission = Admission::new(limits(1, 4, 10));
        let held = admission.try_admit().expect("admitted");
        let since = Instant::now();
        let late = admission.wait(admission.enqueue().expect("a place"), since);
        let mut late = std::pin::pin!(late);
        // Polled once, it is first in the semaphore's queue. The permit is
        // handed to it at 4 ms, but it is not polled again until 25 ms.
        assert!(poll_once(late.as_mut()).is_pending());
        tokio::time::advance(Duration::from_millis(4)).await;
        drop(held);
        tokio::time::advance(Duration::from_millis(16)).await;
        // Another request comes at 20 ms and queues behind it.
        let next = {
            let admission = Arc::clone(&admission);
            tokio::spawn(async move { admission.admit().await })
        };
        tokio::task::yield_now().await;
        assert_eq!(admission.waiting(), 2);
        tokio::time::advance(Duration::from_millis(5)).await;
        let (shed, waited) = late.await.unwrap_err();
        assert_eq!(shed, Shed::WaitTimeout);
        assert_eq!(waited, Duration::from_millis(25));
        // The next waiter, whose own W has not run out, gets the permit.
        let (_admitted, next_waited) = next
            .await
            .expect("joined")
            .expect("the next waiter is admitted");
        assert_eq!(next_waited, Some(Duration::from_millis(5)));
        assert_eq!(admission.in_flight(), 1);
        let m = admission.metrics();
        assert_eq!(
            (m.admitted, m.admitted_after_wait, m.shed_wait_timeout),
            (2, 1, 1)
        );
    }

    /// A waiter handed the permit within W and polled at W exactly is
    /// admitted: the bound is inclusive.
    #[tokio::test(start_paused = true)]
    async fn a_waiter_woken_at_w_is_admitted() {
        let admission = Admission::new(limits(1, 4, 10));
        let held = admission.try_admit().expect("admitted");
        let since = Instant::now();
        let waiter = admission.wait(admission.enqueue().expect("a place"), since);
        let mut waiter = std::pin::pin!(waiter);
        assert!(poll_once(waiter.as_mut()).is_pending());
        tokio::time::advance(Duration::from_millis(3)).await;
        drop(held);
        tokio::time::advance(Duration::from_millis(7)).await;
        let (_admitted, waited) = waiter.await.expect("admitted");
        assert_eq!(waited, Duration::from_millis(10));
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_dropped_frees_its_place() {
        let admission = Admission::new(limits(1, 1, 10));
        let _held = admission.try_admit().expect("admitted");
        let waiter = {
            let admission = Arc::clone(&admission);
            tokio::spawn(async move { admission.admit().await })
        };
        tokio::task::yield_now().await;
        assert_eq!(admission.waiting(), 1);
        waiter.abort();
        let _ = waiter.await;
        assert_eq!(admission.waiting(), 0);
        assert!(admission.enqueue().is_ok());
    }
}
