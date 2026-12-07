//! The `Server-Timing` header: how long each stage of one request took, so a client can split
//! its own end-to-end time into server stages without access to traces.
//!
//! A route's root middleware runs the request inside [`with_server_timing`], which puts a
//! [`ServerTiming`] recorder into the request's OpenTelemetry context. Every span the request
//! opens inherits that context. When [`Tracer::in_span`](crate::Tracer::in_span) or
//! [`Tracer::in_span_async`](crate::Tracer::in_span_async) opens a span named after a stage
//! ([`STAGES`]), it times the span's closure into the recorder, whether or not the span is
//! sampled. Once the handler has returned its response, [`with_server_timing`] writes the
//! stages that ran, in pipeline order, then the time since the request came in:
//!
//! ```text
//! server-timing: authentication_middleware;dur=0.012, parse;dur=0.017, ..., total;dur=1.497
//! ```
//!
//! Durations are in milliseconds, rounded down to the microsecond. A stage's duration is the
//! wall-clock time during which at least one of its spans was open: a span nested in a span of
//! the same stage, or a span running alongside another of its stage (root fields, remote
//! joins), adds nothing twice, so no stage is longer than `total`. No stage span is nested in
//! another stage's, so when the stages run one after another their sum is at most `total`;
//! when different stages run at once (root fields, remote joins), their sum can exceed it.
//! Writing the body comes after the header and is not in it; `total` ends when the header is
//! written.

use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http::{HeaderName, HeaderValue};
use opentelemetry::Context;
use opentelemetry::trace::FutureExt;

/// The header's name.
pub const SERVER_TIMING: HeaderName = HeaderName::from_static("server-timing");

/// The stage spans the header reports, in pipeline order, each under its span's name. None is
/// nested in another of the list. `decode` and `write` are `/mcp`'s: a tool call's body read
/// into a `QueryRequest`, and its rows written into the reply.
pub const STAGES: [&str; 16] = [
    "authentication_middleware",
    "create_query_ir",
    "decode",
    "parse",
    "normalize",
    "generate_ir",
    "plan",
    "build_ndc_request",
    // Only on a request that joined an identical connector request in flight: its wait, in
    // place of its own `send_request` and `read_response_body`
    // (docs/adr/0018-request-coalescing-at-the-connector-client.md).
    "join_ndc_flight",
    "send_request",
    "read_response_body",
    "deserialize_response",
    "process_response",
    "write",
    "assemble_response",
    "serialize_response",
];

/// The metric of the whole request, from the root middleware until the header is written. Not
/// a span name: the root spans' names (`/graphql`, `/v1/rest`) are not tokens.
pub const TOTAL: &str = "total";

/// The place of a stage span's name in [`STAGES`], or `None` for any other span.
pub(crate) fn stage_index(name: &str) -> Option<usize> {
    match name {
        "authentication_middleware" => Some(0),
        "create_query_ir" => Some(1),
        "decode" => Some(2),
        "parse" => Some(3),
        "normalize" => Some(4),
        "generate_ir" => Some(5),
        "plan" => Some(6),
        "build_ndc_request" => Some(7),
        "join_ndc_flight" => Some(8),
        "send_request" => Some(9),
        "read_response_body" => Some(10),
        "deserialize_response" => Some(11),
        "process_response" => Some(12),
        "write" => Some(13),
        "assemble_response" => Some(14),
        "serialize_response" => Some(15),
        _ => None,
    }
}

/// Runs `response`, the rest of a request's handling, with a [`ServerTiming`] recorder in its
/// context, and adds the `Server-Timing` header to the response it returns.
pub async fn with_server_timing<B>(
    response: impl Future<Output = http::Response<B>>,
) -> http::Response<B> {
    let timing = ServerTiming::new();
    let mut response = response
        .with_context(Context::current().with_value(timing.clone()))
        .await;
    if let Some(value) = timing.header_value() {
        response.headers_mut().append(SERVER_TIMING, value);
    }
    response
}

/// The stage durations of one request, shared by every span the request opens through its
/// context.
#[derive(Clone)]
pub(crate) struct ServerTiming(Arc<Recorder>);

struct Recorder {
    start: Instant,
    stages: Mutex<[StageTime; STAGES.len()]>,
}

impl ServerTiming {
    /// A recorder whose `total` starts now.
    fn new() -> Self {
        Self(Arc::new(Recorder {
            start: Instant::now(),
            stages: Mutex::new([StageTime::default(); STAGES.len()]),
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, [StageTime; STAGES.len()]> {
        self.0.stages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A span of `stage` (its place in [`STAGES`]) opens.
    fn enter(&self, stage: usize) {
        let mut stages = self.lock();
        let time = &mut stages[stage];
        time.ran = true;
        if time.open == 0 {
            time.since = Some(Instant::now());
        }
        time.open += 1;
    }

    /// A span of `stage` closes.
    fn exit(&self, stage: usize) {
        let mut stages = self.lock();
        let time = &mut stages[stage];
        time.open = time.open.saturating_sub(1);
        if time.open == 0
            && let Some(since) = time.since.take()
        {
            time.busy += since.elapsed();
        }
    }

    /// The header's value: each stage that ran, in pipeline order, then `total` up to now.
    fn header_value(&self) -> Option<HeaderValue> {
        let now = Instant::now();
        let stages = *self.lock();
        let mut value = String::with_capacity(40 * (STAGES.len() + 1));
        for (name, stage) in STAGES.iter().zip(stages) {
            if stage.ran {
                push_metric(&mut value, name, stage.busy);
            }
        }
        push_metric(&mut value, TOTAL, now.duration_since(self.0.start));
        HeaderValue::try_from(value).ok()
    }
}

/// Appends `name;dur=<milliseconds>` to a header value.
fn push_metric(value: &mut String, name: &str, duration: Duration) {
    if !value.is_empty() {
        value.push_str(", ");
    }
    value.push_str(name);
    value.push_str(";dur=");
    push_milliseconds(value, duration);
}

/// Writes a duration in milliseconds with three decimals, rounded down to the microsecond, so
/// that the stages written never add up to more than the `total` written.
fn push_milliseconds(value: &mut String, duration: Duration) {
    let micros = duration.as_micros();
    let _ = write!(value, "{}.{:03}", micros / 1000, micros % 1000);
}

/// One stage's time so far.
#[derive(Clone, Copy, Default)]
struct StageTime {
    /// Whether a span of the stage has opened.
    ran: bool,
    /// How many of its spans are open now.
    open: u32,
    /// When the stage's open spans went from none to one.
    since: Option<Instant>,
    /// The time during which at least one of its spans was open, up to the last time none was.
    busy: Duration,
}

/// Times one stage span into the request's recorder: from when the span's closure is called
/// until the timer is dropped.
pub(crate) struct StageTimer {
    timing: ServerTiming,
    stage: usize,
}

impl StageTimer {
    /// Starts timing a span of `stage` (its [`stage_index`]) if the span's context `cx` holds a
    /// recorder; `None` for a span that is not a stage or a request that is not timed.
    pub(crate) fn start(stage: Option<usize>, cx: &Context) -> Option<Self> {
        let stage = stage?;
        let timing = cx.get::<ServerTiming>()?.clone();
        timing.enter(stage);
        Some(Self { timing, stage })
    }
}

impl Drop for StageTimer {
    fn drop(&mut self) {
        self.timing.exit(self.stage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SpanVisibility, Successful, global_tracer};

    /// The header's metrics as (name, milliseconds), checking each is `name;dur=<number>`.
    fn metrics(timing: &ServerTiming) -> Vec<(String, f64)> {
        let value = timing.header_value().expect("a header value");
        let value = value.to_str().expect("visible ASCII");
        value
            .split(", ")
            .map(|metric| {
                let (name, duration) = metric
                    .split_once(";dur=")
                    .unwrap_or_else(|| panic!("`{metric}` is not name;dur=<ms> in `{value}`"));
                (name.to_owned(), duration.parse().expect("a number"))
            })
            .collect()
    }

    fn names(metrics: &[(String, f64)]) -> Vec<&str> {
        metrics.iter().map(|(name, _)| name.as_str()).collect()
    }

    fn duration_of(metrics: &[(String, f64)], name: &str) -> f64 {
        let Some((_, duration)) = metrics.iter().find(|(metric, _)| metric == name) else {
            panic!("no `{name}` in {metrics:?}");
        };
        *duration
    }

    fn span(name: &'static str, f: impl FnOnce()) {
        global_tracer().in_span(name, name, SpanVisibility::Internal, || {
            f();
            Successful::new(())
        });
    }

    fn sleep_ms(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    #[test]
    fn every_stage_name_maps_to_its_place_and_nothing_else_does() {
        for (index, name) in STAGES.iter().enumerate() {
            assert_eq!(stage_index(name), Some(index), "{name}");
        }
        for name in [TOTAL, "execute_query", "/graphql", "write_response", ""] {
            assert_eq!(stage_index(name), None, "{name}");
        }
    }

    #[test]
    fn a_stage_span_is_timed_and_other_spans_are_not() {
        let timing = ServerTiming::new();
        let _attached = Context::current().with_value(timing.clone()).attach();
        span("execute_query", || {
            span("parse", || sleep_ms(2));
        });

        let metrics = metrics(&timing);
        assert_eq!(names(&metrics), ["parse", TOTAL]);
        assert!(duration_of(&metrics, "parse") >= 2.0, "{metrics:?}");
    }

    #[test]
    fn stages_come_in_pipeline_order_and_add_up_to_at_most_total() {
        let timing = ServerTiming::new();
        let _attached = Context::current().with_value(timing.clone()).attach();
        span("serialize_response", || sleep_ms(1));
        span("plan", || sleep_ms(1));
        span("authentication_middleware", || sleep_ms(1));

        let metrics = metrics(&timing);
        assert_eq!(
            names(&metrics),
            [
                "authentication_middleware",
                "plan",
                "serialize_response",
                TOTAL
            ]
        );
        let stages: f64 = metrics[..3].iter().map(|(_, duration)| duration).sum();
        assert!(stages <= duration_of(&metrics, TOTAL), "{metrics:?}");
    }

    #[test]
    fn a_span_nested_in_its_own_stage_is_not_counted_twice() {
        // A mutation's IR is generated in a `generate_ir` span inside another.
        let timing = ServerTiming::new();
        let _attached = Context::current().with_value(timing.clone()).attach();
        span("generate_ir", || {
            sleep_ms(3);
            span("generate_ir", || sleep_ms(3));
        });

        let metrics = metrics(&timing);
        let generate_ir = duration_of(&metrics, "generate_ir");
        assert!(generate_ir >= 6.0, "{metrics:?}");
        assert!(generate_ir <= duration_of(&metrics, TOTAL), "{metrics:?}");
    }

    #[test]
    fn overlapping_spans_of_one_stage_count_their_wall_time() {
        // Two root fields' connector calls, in flight at once.
        let timing = ServerTiming::new();
        let stage = stage_index("send_request").expect("a stage");
        timing.enter(stage);
        sleep_ms(2);
        timing.enter(stage);
        sleep_ms(2);
        timing.exit(stage);
        sleep_ms(2);
        timing.exit(stage);

        let metrics = metrics(&timing);
        let send_request = duration_of(&metrics, "send_request");
        assert!(send_request >= 6.0, "{metrics:?}");
        assert!(send_request <= duration_of(&metrics, TOTAL), "{metrics:?}");
    }

    #[test]
    fn a_request_without_a_recorder_records_nothing() {
        let timing = ServerTiming::new();
        span("parse", || sleep_ms(1));
        assert_eq!(names(&metrics(&timing)), [TOTAL]);
    }

    #[test]
    fn durations_are_milliseconds_rounded_down_to_the_microsecond() {
        for (duration, written) in [
            (Duration::ZERO, "0.000"),
            (Duration::from_nanos(999), "0.000"),
            (Duration::from_micros(12), "0.012"),
            (Duration::from_nanos(12_345_678), "12.345"),
            (Duration::from_secs(2), "2000.000"),
        ] {
            let mut value = String::new();
            push_milliseconds(&mut value, duration);
            assert_eq!(value, written, "{duration:?}");
        }
    }
}
