//! Per-stage latency from the engine's own spans.
//!
//! In a run with stages, the client marks one request in `one_in` as sampled
//! with a W3C `traceparent` header whose trace id it chose, so the engine
//! (with `OTEL_TRACES_SAMPLER=parentbased_always_off`) traces exactly those
//! requests and no others, and exports their spans to the harness's own OTLP
//! receiver ([`crate::otlp`]). Each trace is then matched with the request
//! the client sent and the latency it measured, and broken down into the
//! stages of the latency budget (`docs/spec/02-north-star-and-latency-budget.md`).
//!
//! A stage's time in one request is the sum of the durations of its spans in
//! that request's trace. For the queries of one connector that sum is exact;
//! when a request calls connectors concurrently (remote joins), it counts the
//! overlapping calls twice.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::report::Latency;
use crate::stats::{Percentile, Summary, percentile};

/// The root span of a `/graphql` request, from the first request byte read
/// to the last response byte written.
pub const ROOT_SPAN: &str = "/graphql";

/// The root span of an `/mcp` request (`crates/engine/src/mcp_route.rs`).
pub const MCP_ROOT_SPAN: &str = "/mcp";

/// Every root span a trace of the harness can have.
pub const ROOT_SPANS: &[&str] = &[ROOT_SPAN, MCP_ROOT_SPAN];

/// One stage of the latency budget and the spans that time it.
#[derive(Debug, PartialEq, Eq)]
pub struct Stage {
    pub name: &'static str,
    pub spans: &'static [&'static str],
    /// Every `/graphql` request has it; a trace without it is incomplete
    /// (the engine dropped some of its spans) and is left out.
    pub required: bool,
}

/// The stages of the budget table, in its order, as MokeQL's spans time them
/// (`docs/adr/0005/as-built/6-stage-spans.md`).
pub const STAGES: &[Stage] = &[
    Stage {
        name: "auth",
        spans: &["authentication_middleware"],
        required: true,
    },
    Stage {
        name: "parse",
        spans: &["parse"],
        required: true,
    },
    Stage {
        name: "normalize",
        spans: &["normalize"],
        required: true,
    },
    Stage {
        name: "ir_and_plan",
        spans: &["generate_ir", "plan"],
        required: true,
    },
    Stage {
        name: "ndc_request_build",
        spans: &["build_ndc_request"],
        required: true,
    },
    Stage {
        name: "connector_round_trip",
        spans: &["send_request", "read_response_body"],
        required: true,
    },
    Stage {
        name: "decode",
        spans: &["deserialize_response"],
        required: true,
    },
    Stage {
        name: "remote_joins",
        spans: &["execute_remote_join_query"],
        required: false,
    },
    Stage {
        name: "assemble_and_serialize",
        spans: &[
            "process_response",
            "assemble_response",
            "serialize_response",
            "write_response",
        ],
        required: true,
    },
];

/// The stages of a `tools/call` on `/mcp` (`docs/adr/0016/as-built/98-tools-call-rows.md`,
/// "Spans"): the route's `mcp` span holds `decode` (the whole body read: the
/// protocol checks and the argument decode, in one pass), `plan`, `execute`
/// (the connector stages) and `write` (the rows straight to the reply bytes);
/// the root holds `write_response` (the reply written to the socket), which
/// counts in `write` as it counts in GraphQL's `assemble_and_serialize`.
/// `mcp_decode` is the `decode` span; `decode` stays the connector response's,
/// as in [`STAGES`].
pub const MCP_STAGES: &[Stage] = &[
    Stage {
        name: "auth",
        spans: &["authentication_middleware"],
        required: true,
    },
    Stage {
        name: "mcp_decode",
        spans: &["decode"],
        required: true,
    },
    Stage {
        name: "ir_and_plan",
        spans: &["plan"],
        required: true,
    },
    Stage {
        name: "ndc_request_build",
        spans: &["build_ndc_request"],
        required: true,
    },
    Stage {
        name: "connector_round_trip",
        spans: &["send_request", "read_response_body"],
        required: true,
    },
    Stage {
        name: "decode",
        spans: &["deserialize_response"],
        required: true,
    },
    Stage {
        name: "remote_joins",
        spans: &["execute_remote_join_query"],
        required: false,
    },
    Stage {
        name: "write",
        spans: &["write", "write_response"],
        required: true,
    },
];

/// ADR 0017's "MCP layer, its own time": the `mcp` span minus its `plan`,
/// `execute` and `write` children, so the protocol checks and the argument
/// decode (`mcp_decode`) and whatever the layer does between its children.
/// After the stages of an MCP request in a report.
pub const MCP_LAYER: &str = "mcp_layer";

/// What is derived from the stages and the client's own clock, after them in
/// a report.
pub const SERVER_TOTAL: &str = "server_total";
pub const END_TO_END: &str = "end_to_end";
pub const ENGINE_OVERHEAD: &str = "engine_overhead";
pub const ENGINE_OVERHEAD_SERVER: &str = "engine_overhead_server";
pub const OUTSIDE_SERVER: &str = "outside_server";

/// One span of a trace, as the receiver keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanRecord {
    pub name: String,
    pub start_ns: u64,
    pub end_ns: u64,
}

impl SpanRecord {
    fn duration_ns(&self) -> u64 {
        self.end_ns.saturating_sub(self.start_ns)
    }
}

/// A request the client sent sampled, and answered without error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TracedRequest {
    pub trace_id: u128,
    /// Its index in the workload's requests.
    pub request: usize,
    /// End to end, as the client measured it.
    pub latency_ns: u64,
}

/// One traced request, stage by stage, in nanoseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceStages {
    /// The stages of its kind: [`STAGES`] or [`MCP_STAGES`].
    pub table: &'static [Stage],
    /// By `table` index; `None` for an optional stage with no span.
    pub stages: Vec<Option<u64>>,
    /// The root span.
    pub server_total: u64,
    /// For an MCP request, [`MCP_LAYER`].
    pub mcp_layer: Option<u64>,
}

impl TraceStages {
    fn connector(&self) -> u64 {
        self.table
            .iter()
            .position(|s| s.name == "connector_round_trip")
            .and_then(|i| self.stages[i])
            .unwrap_or(0)
    }
}

/// Why a trace was left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incomplete {
    NoRoot,
    Missing(&'static str),
}

/// Breaks one trace into stages: those of [`STAGES`] under a `/graphql` root,
/// those of [`MCP_STAGES`] and [`MCP_LAYER`] under an `/mcp` root. Fails when
/// the root or a required stage has no span (the engine drops spans when its
/// export queue is full).
pub fn stages_of(spans: &[SpanRecord]) -> Result<TraceStages, Incomplete> {
    let mut totals: HashMap<&str, u64> = HashMap::new();
    for span in spans {
        *totals.entry(span.name.as_str()).or_default() += span.duration_ns();
    }
    let (table, server_total, mcp) = match (totals.get(ROOT_SPAN), totals.get(MCP_ROOT_SPAN)) {
        (Some(&root), _) => (STAGES, root, false),
        (None, Some(&root)) => (MCP_STAGES, root, true),
        (None, None) => return Err(Incomplete::NoRoot),
    };
    let mcp_layer = if mcp {
        let span = |name: &'static str| totals.get(name).copied().ok_or(Incomplete::Missing(name));
        let children = span("plan")? + span("execute")? + span("write")?;
        Some(span("mcp")?.saturating_sub(children))
    } else {
        None
    };
    let mut stages = Vec::with_capacity(table.len());
    for stage in table {
        let found: Vec<u64> = stage
            .spans
            .iter()
            .filter_map(|name| totals.get(name).copied())
            .collect();
        if found.len() < stage.spans.len() && stage.required {
            let missing = stage
                .spans
                .iter()
                .find(|name| !totals.contains_key(*name))
                .copied()
                .unwrap_or(stage.name);
            return Err(Incomplete::Missing(missing));
        }
        stages.push((!found.is_empty()).then(|| found.iter().sum()));
    }
    Ok(TraceStages {
        table,
        stages,
        server_total,
        mcp_layer,
    })
}

/// The stages of one run with stages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagesReport {
    /// One request in this many was traced.
    pub one_in: u64,
    /// Requests sent sampled and answered without error.
    pub traced: u64,
    /// Of those, the ones whose trace arrived with every required span.
    pub complete: u64,
    /// Spans the receiver kept (those of the sampled requests).
    pub spans_received: u64,
    pub per_request: BTreeMap<String, RequestStages>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestStages {
    /// Complete traces.
    pub traces: u64,
    /// Traces left out, missing their root or a required span.
    pub incomplete: u64,
    /// [`STAGES`] in order, or [`MCP_STAGES`] then [`MCP_LAYER`] for an MCP
    /// request (an optional stage only when a trace had it), then
    /// `server_total` (the root span), `end_to_end` (the client's
    /// latency of the same requests), `engine_overhead` (end to end minus
    /// the connector round trip), `engine_overhead_server` (the root minus
    /// the connector round trip) and `outside_server` (end to end minus the
    /// root: the client, the network, and the server before and after the
    /// root span). Latencies in microseconds.
    pub stages: Vec<StageLatency>,
    /// Engine overhead as a share of end to end, per request, in percent.
    pub engine_overhead_share_pct: Option<Share>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageLatency {
    pub stage: String,
    pub latency_us: Latency,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Share {
    pub p50: f64,
    pub p99: f64,
}

/// The traced requests of one workload request, matched with their traces.
#[derive(Debug, Clone, Default)]
struct Matched {
    /// The complete traces, broken into stages.
    stages: Vec<TraceStages>,
    /// The client's latency of each, in the same order.
    latencies: Vec<u64>,
    /// Traces that did not arrive, or arrived without a required span.
    incomplete: u64,
}

/// Matches each traced request with its trace and summarizes the stages per
/// request name.
pub fn summarize(
    names: &[String],
    traced: &[TracedRequest],
    traces: &HashMap<u128, Vec<SpanRecord>>,
    one_in: u64,
    spans_received: u64,
) -> StagesReport {
    let mut by_request: Vec<Matched> = vec![Matched::default(); names.len()];
    for request in traced {
        let Some(slot) = by_request.get_mut(request.request) else {
            continue;
        };
        let stages = traces
            .get(&request.trace_id)
            .and_then(|spans| stages_of(spans.as_slice()).ok());
        if let Some(stages) = stages {
            slot.stages.push(stages);
            slot.latencies.push(request.latency_ns);
        } else {
            slot.incomplete += 1;
        }
    }
    let mut complete = 0;
    let mut per_request = BTreeMap::new();
    for (name, matched) in names.iter().zip(by_request) {
        let Matched {
            stages,
            latencies,
            incomplete,
        } = matched;
        complete += stages.len() as u64;
        per_request.insert(
            name.clone(),
            request_stages(&stages, &latencies, incomplete),
        );
    }
    StagesReport {
        one_in,
        traced: traced.len() as u64,
        complete,
        spans_received,
        per_request,
    }
}

fn request_stages(stages: &[TraceStages], latencies: &[u64], incomplete: u64) -> RequestStages {
    let mut out = Vec::new();
    let mut push = |name: &str, samples: Vec<u64>| {
        if let Some(summary) = Summary::from_samples(samples) {
            out.push(StageLatency {
                stage: name.to_string(),
                latency_us: summary.into(),
            });
        }
    };
    // Every trace of one request has the same root, so the same table.
    let table = stages.first().map_or(STAGES, |t| t.table);
    let at = |t: &TraceStages, i: usize| t.stages.get(i).copied().flatten();
    for (i, stage) in table.iter().enumerate() {
        if stages.iter().all(|t| at(t, i).is_none()) {
            continue;
        }
        // An optional stage a trace did not have took no time in it.
        push(
            stage.name,
            stages.iter().map(|t| at(t, i).unwrap_or(0)).collect(),
        );
    }
    push(
        MCP_LAYER,
        stages.iter().filter_map(|t| t.mcp_layer).collect(),
    );
    push(
        SERVER_TOTAL,
        stages.iter().map(|t| t.server_total).collect(),
    );
    push(END_TO_END, latencies.to_vec());
    let overhead: Vec<u64> = stages
        .iter()
        .zip(latencies)
        .map(|(t, &e2e)| e2e.saturating_sub(t.connector()))
        .collect();
    push(ENGINE_OVERHEAD, overhead.clone());
    push(
        ENGINE_OVERHEAD_SERVER,
        stages
            .iter()
            .map(|t| t.server_total.saturating_sub(t.connector()))
            .collect(),
    );
    push(
        OUTSIDE_SERVER,
        stages
            .iter()
            .zip(latencies)
            .map(|(t, &e2e)| e2e.saturating_sub(t.server_total))
            .collect(),
    );
    // Shares in hundredths of a percent, so the percentile maths stays in
    // integers.
    let mut shares: Vec<u64> = overhead
        .iter()
        .zip(latencies)
        .filter(|&(_, &e2e)| e2e > 0)
        .map(|(&o, &e2e)| {
            u64::try_from(u128::from(o) * 10_000 / u128::from(e2e)).unwrap_or(u64::MAX)
        })
        .collect();
    shares.sort_unstable();
    #[allow(clippy::cast_precision_loss, reason = "hundredths of a percent")]
    let pct = |p| percentile(&shares, p).map(|v| v as f64 / 100.0);
    let engine_overhead_share_pct = pct(Percentile::P50)
        .zip(pct(Percentile::P99))
        .map(|(p50, p99)| Share { p50, p99 });
    RequestStages {
        traces: stages.len() as u64,
        incomplete,
        stages: out,
        engine_overhead_share_pct,
    }
}

/// The `traceparent` header of a sampled request: version 00, the trace id,
/// a parent span id, and the sampled flag.
pub fn traceparent(trace_id: u128, parent_span_id: u64) -> String {
    format!("00-{trace_id:032x}-{parent_span_id:016x}-01")
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    reason = "the values are rounded to 0.1 and compared exactly"
)]
mod tests {
    use super::*;

    fn span(name: &str, start_us: u64, dur_us: u64) -> SpanRecord {
        SpanRecord {
            name: name.into(),
            start_ns: start_us * 1000,
            end_ns: (start_us + dur_us) * 1000,
        }
    }

    /// A complete trace of a request with one connector call: root 1,000 µs,
    /// connector 600 µs (500 + 100), and each other stage a few µs.
    fn trace() -> Vec<SpanRecord> {
        vec![
            span("/graphql", 0, 1000),
            span("authentication_middleware", 1, 10),
            span("parse", 20, 15),
            span("normalize", 40, 30),
            span("generate_ir", 80, 20),
            span("plan", 100, 40),
            span("build_ndc_request", 150, 10),
            span("query_post", 160, 610),
            span("send_request", 170, 500),
            span("read_response_body", 670, 100),
            span("deserialize_response", 770, 25),
            span("process_response", 800, 30),
            span("assemble_response", 830, 5),
            span("serialize_response", 840, 20),
            span("write_response", 970, 30),
        ]
    }

    fn named(stages: &[StageLatency], name: &str) -> Latency {
        stages
            .iter()
            .find(|s| s.stage == name)
            .unwrap_or_else(|| panic!("no stage {name}"))
            .latency_us
            .clone()
    }

    #[test]
    fn a_trace_breaks_into_the_budget_stages() {
        let t = stages_of(&trace()).unwrap();
        assert_eq!(t.server_total, 1_000_000);
        let us: Vec<Option<u64>> = t.stages.iter().map(|s| s.map(|ns| ns / 1000)).collect();
        assert_eq!(
            us,
            [
                Some(10),
                Some(15),
                Some(30),
                Some(60),
                Some(10),
                Some(600),
                Some(25),
                None,
                Some(85)
            ]
        );
        assert_eq!(t.connector(), 600_000);
    }

    #[test]
    fn repeated_spans_add_up() {
        let mut spans = trace();
        spans.push(span("send_request", 2000, 300));
        spans.push(span("execute_remote_join_query", 1900, 400));
        let t = stages_of(&spans).unwrap();
        assert_eq!(t.connector(), 900_000);
        assert_eq!(t.stages[7], Some(400_000));
    }

    #[test]
    fn traces_without_their_root_or_a_required_span_are_incomplete() {
        let mut spans = trace();
        spans.retain(|s| s.name != "/graphql");
        assert_eq!(stages_of(&spans), Err(Incomplete::NoRoot));
        let mut spans = trace();
        spans.retain(|s| s.name != "read_response_body");
        assert_eq!(
            stages_of(&spans),
            Err(Incomplete::Missing("read_response_body"))
        );
    }

    #[test]
    fn requests_are_matched_with_their_traces() {
        let names = vec!["a".to_string(), "b".to_string()];
        let mut traces = HashMap::new();
        traces.insert(1, trace());
        let mut short = trace();
        short.retain(|s| s.name != "parse");
        traces.insert(2, short);
        let traced = [
            TracedRequest {
                trace_id: 1,
                request: 0,
                latency_ns: 1_200_000,
            },
            // Incomplete, and one whose trace never arrived.
            TracedRequest {
                trace_id: 2,
                request: 0,
                latency_ns: 1_000_000,
            },
            TracedRequest {
                trace_id: 3,
                request: 1,
                latency_ns: 1_000_000,
            },
        ];
        let report = summarize(&names, &traced, &traces, 10, 29);
        assert_eq!((report.one_in, report.traced, report.complete), (10, 3, 1));
        let a = &report.per_request["a"];
        assert_eq!((a.traces, a.incomplete), (1, 1));
        let order: Vec<&str> = a.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(
            order,
            [
                "auth",
                "parse",
                "normalize",
                "ir_and_plan",
                "ndc_request_build",
                "connector_round_trip",
                "decode",
                "assemble_and_serialize",
                "server_total",
                "end_to_end",
                "engine_overhead",
                "engine_overhead_server",
                "outside_server"
            ]
        );
        assert_eq!(named(&a.stages, "end_to_end").p50, 1200.0);
        // 1,200 - 600 connector.
        assert_eq!(named(&a.stages, ENGINE_OVERHEAD).p50, 600.0);
        assert_eq!(named(&a.stages, ENGINE_OVERHEAD_SERVER).p50, 400.0);
        assert_eq!(named(&a.stages, OUTSIDE_SERVER).p50, 200.0);
        assert_eq!(
            a.engine_overhead_share_pct,
            Some(Share {
                p50: 50.0,
                p99: 50.0
            })
        );
        let b = &report.per_request["b"];
        assert_eq!((b.traces, b.incomplete), (0, 1));
        assert!(b.stages.is_empty());
        assert_eq!(b.engine_overhead_share_pct, None);
    }

    /// A complete trace of a `tools/call` as `crates/mcp` spans it: root
    /// 800 µs, the `mcp` span 700 µs, of which `decode` 12, `plan` 40,
    /// `execute` 560 (connector 500) and `write` 30, then `write_response` 15
    /// under the root.
    fn mcp_trace() -> Vec<SpanRecord> {
        vec![
            span("/mcp", 0, 800),
            span("authentication_middleware", 5, 6),
            span("mcp", 20, 700),
            span("decode", 22, 12),
            span("plan", 40, 40),
            span("execute", 90, 560),
            span("build_ndc_request", 95, 8),
            span("query_post", 105, 520),
            span("send_request", 106, 450),
            span("read_response_body", 556, 50),
            span("deserialize_response", 610, 20),
            span("write", 660, 30),
            span("write_response", 725, 15),
        ]
    }

    #[test]
    fn an_mcp_trace_breaks_into_the_mcp_stages_and_the_layer_s_own_time() {
        let t = stages_of(&mcp_trace()).unwrap();
        assert_eq!(t.table, MCP_STAGES);
        assert_eq!(t.server_total, 800_000);
        // 700 - 40 plan - 560 execute - 30 write: the decode and the rest.
        assert_eq!(t.mcp_layer, Some(70_000));
        assert_eq!(t.connector(), 500_000);
        let names = vec!["m".to_string()];
        let traced = [TracedRequest {
            trace_id: 1,
            request: 0,
            latency_ns: 1_000_000,
        }];
        let report = summarize(&names, &traced, &HashMap::from([(1, mcp_trace())]), 1, 12);
        let m = &report.per_request["m"];
        let order: Vec<&str> = m.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(
            order,
            [
                "auth",
                "mcp_decode",
                "ir_and_plan",
                "ndc_request_build",
                "connector_round_trip",
                "decode",
                "write",
                "mcp_layer",
                "server_total",
                "end_to_end",
                "engine_overhead",
                "engine_overhead_server",
                "outside_server"
            ]
        );
        assert_eq!(named(&m.stages, "mcp_decode").p50, 12.0);
        assert_eq!(named(&m.stages, "decode").p50, 20.0);
        assert_eq!(named(&m.stages, MCP_LAYER).p50, 70.0);
        // `write` and `write_response`.
        assert_eq!(named(&m.stages, "write").p50, 45.0);
        assert_eq!(named(&m.stages, ENGINE_OVERHEAD_SERVER).p50, 300.0);
    }

    #[test]
    fn an_mcp_trace_without_the_spans_of_its_layer_is_incomplete() {
        for name in ["mcp", "execute", "write", "decode", "write_response"] {
            let mut spans = mcp_trace();
            spans.retain(|s| s.name != name);
            assert_eq!(stages_of(&spans), Err(Incomplete::Missing(name)), "{name}");
        }
        // A GraphQL trace has no layer of its own.
        assert_eq!(stages_of(&trace()).unwrap().mcp_layer, None);
    }

    #[test]
    fn an_optional_stage_counts_zero_where_a_trace_lacks_it() {
        let names = vec!["a".to_string()];
        let mut with_join = trace();
        with_join.push(span("execute_remote_join_query", 900, 50));
        let traces = HashMap::from([(1, with_join), (2, trace()), (3, trace())]);
        let traced: Vec<TracedRequest> = (1..=3)
            .map(|id| TracedRequest {
                trace_id: id,
                request: 0,
                latency_ns: 1_000_000,
            })
            .collect();
        let report = summarize(&names, &traced, &traces, 1, 0);
        let joins = named(&report.per_request["a"].stages, "remote_joins");
        assert_eq!((joins.min, joins.p50, joins.max), (0.0, 0.0, 50.0));
    }

    #[test]
    fn the_traceparent_is_w3c() {
        assert_eq!(
            traceparent(0xabc, 0x1),
            "00-00000000000000000000000000000abc-0000000000000001-01"
        );
    }
}
