//! The connection bound of a node ([ADR 0020], section 4; spec 02 H6): at
//! most [`ConnectionBound::max`] connections are open at once. A connection
//! accepted below the bound takes a [`Slot`] and holds it until it closes;
//! one accepted past it gets none, and the server answers its first request
//! with the `503` of [`Shed::ConnectionBound`](crate::Shed::ConnectionBound)
//! (its request marked [`crate::ConnectionRefused`], which the layer answers)
//! and closes it. While the node is [`ConnectionBound::full`], `GET /health`
//! answers that `503` too, on any connection (#175).
//!
//! The server (the engine's `serve`) asks [`ConnectionBound::try_open`] once
//! per accepted connection: one compare-and-swap, no lock. Its metrics are
//! served at `GET /metrics` beside admission's, under the same naming
//! ([`render`]).
//!
//! [ADR 0020]: ../../docs/adr/0020-session-and-cache-model-for-high-concurrency.md

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::metrics::{head, sample};

/// Gauge: connections holding a slot.
pub const OPEN: &str = "mokeql_connections_open";
/// Gauge: the bound, as the node was started with it.
pub const MAX: &str = "mokeql_connections_max";
/// Counter: connections accepted past the bound, each answered `503` (or,
/// for an exempt path such as `/metrics`, served) and closed.
pub const REFUSED: &str = "mokeql_connections_refused_total";

/// One node's connection bound and its counts.
#[derive(Debug)]
pub struct ConnectionBound {
    max: usize,
    open: AtomicUsize,
    refused: AtomicU64,
}

/// A connection's place under the bound, given back when dropped.
#[derive(Debug)]
pub struct Slot {
    bound: Arc<ConnectionBound>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.bound.open.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ConnectionBound {
    pub fn new(max: NonZeroUsize) -> Arc<Self> {
        Arc::new(Self {
            max: max.get(),
            open: AtomicUsize::new(0),
            refused: AtomicU64::new(0),
        })
    }

    /// A slot for a connection just accepted, or `None` (counted as
    /// refused) when [`Self::max`] are open.
    pub fn try_open(self: &Arc<Self>) -> Option<Slot> {
        let max = self.max;
        let taken = self
            .open
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            });
        if taken.is_ok() {
            Some(Slot {
                bound: Arc::clone(self),
            })
        } else {
            self.refused.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    pub fn max(&self) -> usize {
        self.max
    }

    /// Connections holding a slot now.
    pub fn open(&self) -> usize {
        self.open.load(Ordering::Acquire)
    }

    /// Whether the node is full: [`Self::max`] connections hold a slot, so
    /// the next one is refused. `GET /health` answers `503` while it is
    /// (#175). One relaxed load: a health check needs no ordering with the
    /// slots, only a recent count.
    pub fn full(&self) -> bool {
        self.open.load(Ordering::Relaxed) >= self.max
    }

    /// Connections refused since the node started.
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }
}

/// Appends the bound's metrics to `out` in the Prometheus text format, as
/// `/metrics` serves them.
pub fn render(bound: &ConnectionBound, out: &mut String) {
    head(out, OPEN, "gauge", "Connections open under the bound.");
    sample(out, OPEN, "", &bound.open().to_string());
    head(out, MAX, "gauge", "The most connections open at once.");
    sample(out, MAX, "", &bound.max().to_string());
    head(
        out,
        REFUSED,
        "counter",
        "Connections accepted past the bound and closed after one answer.",
    );
    sample(out, REFUSED, "", &bound.refused().to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(max: usize) -> Arc<ConnectionBound> {
        ConnectionBound::new(NonZeroUsize::new(max).unwrap())
    }

    #[test]
    fn slots_up_to_the_bound_then_none() {
        let bound = bound(2);
        let one = bound.try_open().expect("a slot");
        let _two = bound.try_open().expect("a slot");
        assert!(bound.try_open().is_none());
        assert_eq!((bound.open(), bound.refused()), (2, 1));
        drop(one);
        assert_eq!(bound.open(), 1);
        assert!(
            bound.try_open().is_some(),
            "a closed connection frees its slot"
        );
    }

    #[test]
    fn the_node_is_full_while_max_connections_are_open() {
        let bound = bound(2);
        assert!(!bound.full());
        let one = bound.try_open().expect("a slot");
        assert!(!bound.full(), "one of two open");
        let _two = bound.try_open().expect("a slot");
        assert!(bound.full(), "two of two open");
        assert!(bound.try_open().is_none());
        assert!(bound.full(), "a refused connection takes no slot");
        drop(one);
        assert!(!bound.full(), "a closed connection frees its slot");
    }

    #[test]
    fn the_metrics_render_as_prometheus_text() {
        let bound = bound(1);
        let _slot = bound.try_open();
        let _refused = bound.try_open();
        let mut out = String::new();
        render(&bound, &mut out);
        assert_eq!(
            out,
            "# HELP mokeql_connections_open Connections open under the bound.\n\
             # TYPE mokeql_connections_open gauge\n\
             mokeql_connections_open 1\n\
             # HELP mokeql_connections_max The most connections open at once.\n\
             # TYPE mokeql_connections_max gauge\n\
             mokeql_connections_max 1\n\
             # HELP mokeql_connections_refused_total Connections accepted past the bound and \
             closed after one answer.\n\
             # TYPE mokeql_connections_refused_total counter\n\
             mokeql_connections_refused_total 1\n"
        );
    }
}
