//! Admission control's metrics (ADR 0020, section 7): requests in flight and
//! waiting, admitted and shed by reason, and the wait time as a histogram.
//!
//! They are kept in process, lock-free (relaxed atomics), and the engine
//! serves them at `GET /metrics` beside the verified-token cache's counters
//! (#166), in the Prometheus text format ([`render`]) and under the same
//! naming: `mokeql_<area>_<name>`, `_total` on counters, durations in
//! seconds. Read them with [`crate::Admission::metrics`].
//!
//! The uncontended admit path pays one relaxed increment ([`ADMITTED`]);
//! everything else is counted on the waiting and shedding paths only.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use crate::Shed;

/// Gauge: requests holding a permit.
pub const IN_FLIGHT: &str = "mokeql_admission_in_flight";
/// Gauge: requests waiting for a permit.
pub const WAITING: &str = "mokeql_admission_waiting";
/// Gauge: the most requests that have waited at once since the node started.
pub const WAITING_MAX: &str = "mokeql_admission_waiting_max";
/// Counter: requests admitted, with or without a wait.
pub const ADMITTED: &str = "mokeql_admission_admitted_total";
/// Counter: requests admitted after waiting.
pub const ADMITTED_AFTER_WAIT: &str = "mokeql_admission_admitted_after_wait_total";
/// Counter: requests shed, with the label [`REASON`].
pub const SHED: &str = "mokeql_admission_shed_total";
/// The label of [`SHED`]: [`Shed::reason`].
pub const REASON: &str = "reason";
/// Histogram, in seconds: how long each request that waited waited, admitted
/// or shed by [`Shed::WaitTimeout`].
pub const WAIT_DURATION: &str = "mokeql_admission_wait_seconds";

/// The upper bounds of the wait histogram's buckets, in microseconds; a last
/// bucket holds the waits above them. W (10 ms) is one of the bounds.
pub const WAIT_BUCKETS_US: [u64; 9] = [50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000];
/// [`WAIT_BUCKETS_US`] in seconds, as the histogram's `le` labels.
const WAIT_BUCKETS_LE: [&str; 9] = [
    "0.00005", "0.0001", "0.00025", "0.0005", "0.001", "0.0025", "0.005", "0.01", "0.025",
];

/// Appends `s` to `out` in the Prometheus text format, one family per
/// metric, as `/metrics` serves it.
pub fn render(s: &Snapshot, out: &mut String) {
    let gauges = [
        (
            IN_FLIGHT,
            "Requests holding an admission permit.",
            s.in_flight,
        ),
        (
            WAITING,
            "Requests waiting for an admission permit.",
            s.waiting,
        ),
        (
            WAITING_MAX,
            "The most requests that have waited for a permit at once.",
            s.waiting_max,
        ),
    ];
    for (name, help, value) in gauges {
        head(out, name, "gauge", help);
        sample(out, name, "", &value.to_string());
    }
    head(out, ADMITTED, "counter", "Requests admitted.");
    sample(out, ADMITTED, "", &s.admitted.to_string());
    head(
        out,
        ADMITTED_AFTER_WAIT,
        "counter",
        "Requests admitted after waiting.",
    );
    sample(
        out,
        ADMITTED_AFTER_WAIT,
        "",
        &s.admitted_after_wait.to_string(),
    );
    head(out, SHED, "counter", "Requests answered 503, by reason.");
    for (shed, value) in [
        (Shed::QueueFull, s.shed_queue_full),
        (Shed::WaitTimeout, s.shed_wait_timeout),
    ] {
        let labels = format!("{{{REASON}=\"{}\"}}", shed.reason());
        sample(out, SHED, &labels, &value.to_string());
    }
    head(
        out,
        WAIT_DURATION,
        "histogram",
        "How long requests waited for an admission permit, in seconds.",
    );
    let bucket = format!("{WAIT_DURATION}_bucket");
    let mut below = 0;
    for (le, count) in WAIT_BUCKETS_LE.iter().zip(s.wait.counts) {
        below += count;
        sample(
            out,
            &bucket,
            &format!("{{le=\"{le}\"}}"),
            &below.to_string(),
        );
    }
    sample(out, &bucket, "{le=\"+Inf\"}", &s.wait.count.to_string());
    let seconds = format!(
        "{}.{:06}",
        s.wait.sum_us / 1_000_000,
        s.wait.sum_us % 1_000_000
    );
    sample(out, &format!("{WAIT_DURATION}_sum"), "", &seconds);
    sample(
        out,
        &format!("{WAIT_DURATION}_count"),
        "",
        &s.wait.count.to_string(),
    );
}

pub(crate) fn head(out: &mut String, name: &str, kind: &str, help: &str) {
    for part in [
        "# HELP ",
        name,
        " ",
        help,
        "\n# TYPE ",
        name,
        " ",
        kind,
        "\n",
    ] {
        out.push_str(part);
    }
}

pub(crate) fn sample(out: &mut String, name: &str, labels: &str, value: &str) {
    for part in [name, labels, " ", value, "\n"] {
        out.push_str(part);
    }
}

#[derive(Debug, Default)]
pub(crate) struct Metrics {
    admitted: AtomicU64,
    admitted_after_wait: AtomicU64,
    shed_queue_full: AtomicU64,
    shed_wait_timeout: AtomicU64,
    waiting_max: AtomicUsize,
    wait: Histogram,
}

impl Metrics {
    pub(crate) fn admitted(&self) {
        self.admitted.fetch_add(1, Relaxed);
    }

    pub(crate) fn admitted_after(&self, waited: Duration) {
        self.admitted_after_wait.fetch_add(1, Relaxed);
        self.wait.record(waited);
    }

    /// `waiting` requests wait now.
    pub(crate) fn waiting(&self, waiting: usize) {
        self.waiting_max.fetch_max(waiting, Relaxed);
    }

    pub(crate) fn shed(&self, shed: Shed, waited: Option<Duration>) {
        match shed {
            Shed::QueueFull => &self.shed_queue_full,
            Shed::WaitTimeout => &self.shed_wait_timeout,
            // Not admission's: `mokeql_connections_refused_total` counts it.
            Shed::ConnectionBound => return,
        }
        .fetch_add(1, Relaxed);
        if let Some(waited) = waited {
            self.wait.record(waited);
        }
    }

    pub(crate) fn snapshot(&self, in_flight: usize, waiting: usize) -> Snapshot {
        Snapshot {
            in_flight,
            waiting,
            waiting_max: self.waiting_max.load(Relaxed),
            admitted: self.admitted.load(Relaxed),
            admitted_after_wait: self.admitted_after_wait.load(Relaxed),
            shed_queue_full: self.shed_queue_full.load(Relaxed),
            shed_wait_timeout: self.shed_wait_timeout.load(Relaxed),
            wait: self.wait.snapshot(),
        }
    }
}

#[derive(Debug, Default)]
struct Histogram {
    buckets: [AtomicU64; WAIT_BUCKETS_US.len() + 1],
    count: AtomicU64,
    sum_us: AtomicU64,
}

impl Histogram {
    fn record(&self, duration: Duration) {
        let us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        let bucket = WAIT_BUCKETS_US.partition_point(|&bound| bound < us);
        self.buckets[bucket].fetch_add(1, Relaxed);
        self.count.fetch_add(1, Relaxed);
        self.sum_us.fetch_add(us, Relaxed);
    }

    fn snapshot(&self) -> HistogramSnapshot {
        HistogramSnapshot {
            counts: std::array::from_fn(|k| self.buckets[k].load(Relaxed)),
            count: self.count.load(Relaxed),
            sum_us: self.sum_us.load(Relaxed),
        }
    }
}

/// The metrics at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// [`IN_FLIGHT`].
    pub in_flight: usize,
    /// [`WAITING`].
    pub waiting: usize,
    /// [`WAITING_MAX`].
    pub waiting_max: usize,
    /// [`ADMITTED`].
    pub admitted: u64,
    /// [`ADMITTED_AFTER_WAIT`].
    pub admitted_after_wait: u64,
    /// [`SHED`] with [`REASON`] `queue_full`.
    pub shed_queue_full: u64,
    /// [`SHED`] with [`REASON`] `wait_timeout`.
    pub shed_wait_timeout: u64,
    /// [`WAIT_DURATION`].
    pub wait: HistogramSnapshot,
}

/// The wait histogram at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramSnapshot {
    /// Per bucket of [`WAIT_BUCKETS_US`] (at most its bound), then above them.
    pub counts: [u64; WAIT_BUCKETS_US.len() + 1],
    pub count: u64,
    pub sum_us: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_falls_in_the_first_bucket_whose_bound_holds_it() {
        let h = Histogram::default();
        for us in [0, 50, 51, 10_000, 10_001, 1_000_000] {
            h.record(Duration::from_micros(us));
        }
        let s = h.snapshot();
        assert_eq!(s.counts, [2, 1, 0, 0, 0, 0, 0, 1, 1, 1]);
        assert_eq!((s.count, s.sum_us), (6, 1_020_102));
    }

    #[test]
    fn shed_requests_are_counted_by_reason_and_their_waits_recorded() {
        let m = Metrics::default();
        m.shed(Shed::QueueFull, None);
        m.shed(Shed::WaitTimeout, Some(Duration::from_millis(10)));
        m.waiting(3);
        m.waiting(1);
        let s = m.snapshot(0, 0);
        assert_eq!((s.shed_queue_full, s.shed_wait_timeout), (1, 1));
        assert_eq!((s.wait.count, s.waiting_max), (1, 3));
    }

    #[test]
    fn the_names_follow_the_engines_metrics_scheme() {
        for name in [
            IN_FLIGHT,
            WAITING,
            WAITING_MAX,
            ADMITTED,
            ADMITTED_AFTER_WAIT,
            SHED,
            WAIT_DURATION,
        ] {
            assert!(name.starts_with("mokeql_admission_"), "{name}");
            assert!(
                name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{name}"
            );
        }
        for counter in [ADMITTED, ADMITTED_AFTER_WAIT, SHED] {
            assert!(counter.ends_with("_total"), "{counter}");
        }
    }

    #[test]
    fn the_le_labels_are_the_bucket_bounds_in_seconds() {
        for (us, le) in WAIT_BUCKETS_US.iter().zip(WAIT_BUCKETS_LE) {
            let seconds = format!("{}.{:06}", us / 1_000_000, us % 1_000_000);
            assert_eq!(seconds.trim_end_matches('0'), le);
        }
    }

    #[test]
    fn the_metrics_render_as_prometheus_text() {
        let m = Metrics::default();
        m.admitted();
        m.admitted();
        m.admitted_after(Duration::from_micros(40));
        m.shed(Shed::QueueFull, None);
        m.shed(Shed::WaitTimeout, Some(Duration::from_micros(10_200)));
        m.waiting(2);
        let mut out = String::new();
        render(&m.snapshot(1, 0), &mut out);
        let samples: Vec<&str> = out.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            samples,
            [
                "mokeql_admission_in_flight 1",
                "mokeql_admission_waiting 0",
                "mokeql_admission_waiting_max 2",
                "mokeql_admission_admitted_total 2",
                "mokeql_admission_admitted_after_wait_total 1",
                "mokeql_admission_shed_total{reason=\"queue_full\"} 1",
                "mokeql_admission_shed_total{reason=\"wait_timeout\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.00005\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.0001\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.00025\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.0005\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.001\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.0025\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.005\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.01\"} 1",
                "mokeql_admission_wait_seconds_bucket{le=\"0.025\"} 2",
                "mokeql_admission_wait_seconds_bucket{le=\"+Inf\"} 2",
                "mokeql_admission_wait_seconds_sum 0.010240",
                "mokeql_admission_wait_seconds_count 2",
            ]
        );
        assert!(out.contains("# TYPE mokeql_admission_shed_total counter\n"));
        assert!(out.contains("# TYPE mokeql_admission_wait_seconds histogram\n"));
        assert_eq!(out.matches("# TYPE mokeql_admission_shed_total").count(), 1);
    }
}
