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
//!
//! A request that joins another request's connector call in flight (request
//! coalescing, ADR 0018) has no `send_request` or `read_response_body` of its
//! own for that call: it waits in one [`JOIN_SPAN`] instead, which counts as
//! its connector round trip, so the stage figures are not biased toward the
//! requests that led. The report also counts the traces that joined.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::report::Latency;
use crate::stats::{Percentile, Summary, percentile};
use crate::workload::{Kind, Request};

/// The root span of a `/graphql` request, from the first request byte read
/// to the last response byte written.
pub const ROOT_SPAN: &str = "/graphql";

/// The root span of an `/mcp` request (`crates/engine/src/mcp_route.rs`).
pub const MCP_ROOT_SPAN: &str = "/mcp";

/// Every root span a trace of the harness can have.
pub const ROOT_SPANS: &[&str] = &[ROOT_SPAN, MCP_ROOT_SPAN];

/// The span of a request that joined another request's connector call in
/// flight, covering its wait (ADR 0018).
pub const JOIN_SPAN: &str = "join_ndc_flight";

/// One stage of the latency budget and the spans that time it.
#[derive(Debug, PartialEq, Eq)]
pub struct Stage {
    pub name: &'static str,
    pub spans: &'static [&'static str],
    /// Spans that stand in for `spans` only when none of them ran.
    /// A partial set of required spans still means an incomplete trace. The stage's time is the sum of
    /// whatever spans of both lists the trace has (a request with several
    /// connector calls can lead some and join others).
    pub instead: &'static [&'static str],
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
        instead: &[],
        required: true,
    },
    Stage {
        name: "parse",
        spans: &["parse"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "normalize",
        spans: &["normalize"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "ir_and_plan",
        spans: &["generate_ir", "plan"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "ndc_request_build",
        spans: &["build_ndc_request"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "connector_round_trip",
        spans: &["send_request", "read_response_body"],
        instead: &[JOIN_SPAN],
        required: true,
    },
    Stage {
        name: "decode",
        spans: &["deserialize_response"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "remote_joins",
        spans: &["execute_remote_join_query"],
        instead: &[],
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
        instead: &[],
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
        instead: &[],
        required: true,
    },
    Stage {
        name: "mcp_decode",
        spans: &["decode"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "ir_and_plan",
        spans: &["plan"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "ndc_request_build",
        spans: &["build_ndc_request"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "connector_round_trip",
        spans: &["send_request", "read_response_body"],
        instead: &[JOIN_SPAN],
        required: true,
    },
    Stage {
        name: "decode",
        spans: &["deserialize_response"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "remote_joins",
        spans: &["execute_remote_join_query"],
        instead: &[],
        required: false,
    },
    Stage {
        name: "write",
        spans: &["write", "write_response"],
        instead: &[],
        required: true,
    },
];

/// The stages of any other MCP method (`tools/list`, `server/discover`,
/// `resources/read`...): the `mcp` span answers it with no child span, so
/// its stages are authentication and `write` (the reply written to the
/// socket, `write_response`, which the root holds), then [`MCP_LAYER`] (the
/// whole `mcp` span) and [`BETWEEN_STAGES`].
pub const MCP_METHOD_STAGES: &[Stage] = &[
    Stage {
        name: "auth",
        spans: &["authentication_middleware"],
        instead: &[],
        required: true,
    },
    Stage {
        name: "write",
        spans: &["write_response"],
        instead: &[],
        required: true,
    },
];

/// Which stage table a request's traces break into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A `/graphql` request: [`STAGES`].
    Graphql,
    /// A `tools/call` on `/mcp`: [`MCP_STAGES`] and [`MCP_LAYER`].
    ToolCall,
    /// Any other request on `/mcp`: [`MCP_METHOD_STAGES`], [`MCP_LAYER`] and
    /// [`BETWEEN_STAGES`].
    McpMethod,
}

impl Shape {
    /// A GraphQL request's, or an MCP request's by its body's `method`.
    pub fn of(request: &Request) -> Self {
        match request.kind() {
            Kind::Graphql => Self::Graphql,
            Kind::Mcp
                if request.body.as_ref().and_then(|b| b.get("method"))
                    == Some(&serde_json::Value::from("tools/call")) =>
            {
                Self::ToolCall
            }
            Kind::Mcp => Self::McpMethod,
        }
    }

    fn root(self) -> &'static str {
        match self {
            Self::Graphql => ROOT_SPAN,
            Self::ToolCall | Self::McpMethod => MCP_ROOT_SPAN,
        }
    }

    fn table(self) -> &'static [Stage] {
        match self {
            Self::Graphql => STAGES,
            Self::ToolCall => MCP_STAGES,
            Self::McpMethod => MCP_METHOD_STAGES,
        }
    }
}

/// ADR 0017's "MCP layer, its own time": the `mcp` span minus its `plan`,
/// `execute` and `write` children, so the protocol checks and the argument
/// decode (`mcp_decode`) and whatever the layer does between its children.
/// After the stages of an MCP request in a report.
pub const MCP_LAYER: &str = "mcp_layer";

/// For an MCP method other than `tools/call`: the root span minus `auth`,
/// `write` and the `mcp` span, the time the request spends in the route's middleware
/// outside any stage (the `Origin` check, the session, reading the body,
/// `Server-Timing` and the response's tracing). After [`MCP_LAYER`].
pub const BETWEEN_STAGES: &str = "between_stages";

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
    /// The stages of its [`Shape`].
    pub table: &'static [Stage],
    /// By `table` index; `None` for an optional stage with no span.
    pub stages: Vec<Option<u64>>,
    /// The root span.
    pub server_total: u64,
    /// For an MCP request, [`MCP_LAYER`].
    pub mcp_layer: Option<u64>,
    /// For an MCP method other than `tools/call`, [`BETWEEN_STAGES`].
    pub between_stages: Option<u64>,
    /// The trace has a [`JOIN_SPAN`]: at least one of its connector calls
    /// joined another request's.
    pub joined: bool,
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

/// Breaks one trace of a request of `shape` into stages: those of its
/// table, and for an MCP request [`MCP_LAYER`]. Fails when the root or a
/// required stage has no span (the engine drops spans when its export queue
/// is full).
pub fn stages_of(spans: &[SpanRecord], shape: Shape) -> Result<TraceStages, Incomplete> {
    let mut totals: HashMap<&str, u64> = HashMap::new();
    for span in spans {
        *totals.entry(span.name.as_str()).or_default() += span.duration_ns();
    }
    let server_total = *totals.get(shape.root()).ok_or(Incomplete::NoRoot)?;
    let table = shape.table();
    let span = |name: &'static str| totals.get(name).copied().ok_or(Incomplete::Missing(name));
    let mcp_layer = match shape {
        Shape::Graphql => None,
        Shape::ToolCall => {
            let children = span("plan")? + span("execute")? + span("write")?;
            Some(span("mcp")?.saturating_sub(children))
        }
        Shape::McpMethod => Some(span("mcp")?),
    };
    let mut stages = Vec::with_capacity(table.len());
    for stage in table {
        let mut found: Vec<u64> = stage
            .spans
            .iter()
            .filter_map(|name| totals.get(name).copied())
            .collect();
        let primary = found.len();
        found.extend(
            stage
                .instead
                .iter()
                .filter_map(|name| totals.get(name).copied()),
        );
        let alternative_only = primary == 0 && !found.is_empty();
        if stage.required && primary < stage.spans.len() && !alternative_only {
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
    let between_stages = (shape == Shape::McpMethod).then(|| {
        let named: u64 = stages.iter().flatten().sum();
        server_total.saturating_sub(named + mcp_layer.unwrap_or(0))
    });
    Ok(TraceStages {
        table,
        stages,
        server_total,
        mcp_layer,
        between_stages,
        joined: totals.contains_key(JOIN_SPAN),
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
    /// Of the complete traces, the ones with a [`JOIN_SPAN`]: requests that
    /// joined another request's connector call in flight.
    #[serde(default)]
    pub joined: u64,
    /// `joined` as a share of `complete`, in percent; `None` with no
    /// complete trace.
    #[serde(default)]
    pub joined_share_pct: Option<f64>,
    pub per_request: BTreeMap<String, RequestStages>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestStages {
    /// Complete traces.
    pub traces: u64,
    /// Traces left out, missing their root or a required span.
    pub incomplete: u64,
    /// Of the complete traces, the ones with a [`JOIN_SPAN`].
    #[serde(default)]
    pub joined: u64,
    /// `joined` as a share of `traces`, in percent; `None` with no trace.
    #[serde(default)]
    pub joined_share_pct: Option<f64>,
    /// [`STAGES`] in order, or [`MCP_STAGES`] then [`MCP_LAYER`] for a
    /// `tools/call`, or [`MCP_METHOD_STAGES`], [`MCP_LAYER`] and
    /// [`BETWEEN_STAGES`] for another MCP method (an optional stage only
    /// when a trace had it), then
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
/// request name; `shapes` are the requests' [`Shape`]s, in the same order as
/// `names`.
pub fn summarize(
    names: &[String],
    shapes: &[Shape],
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
            .zip(shapes.get(request.request))
            .and_then(|(spans, &shape)| stages_of(spans.as_slice(), shape).ok());
        if let Some(stages) = stages {
            slot.stages.push(stages);
            slot.latencies.push(request.latency_ns);
        } else {
            slot.incomplete += 1;
        }
    }
    let mut complete = 0;
    let mut joined = 0;
    let mut per_request = BTreeMap::new();
    for (name, matched) in names.iter().zip(by_request) {
        let Matched {
            stages,
            latencies,
            incomplete,
        } = matched;
        let request = request_stages(&stages, &latencies, incomplete);
        complete += request.traces;
        joined += request.joined;
        per_request.insert(name.clone(), request);
    }
    StagesReport {
        one_in,
        traced: traced.len() as u64,
        complete,
        spans_received,
        joined,
        joined_share_pct: share_pct(joined, complete),
        per_request,
    }
}

/// `part` of `whole` in percent, to 0.1; `None` when `whole` is 0.
fn share_pct(part: u64, whole: u64) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "trace counts as a share")]
    let (part, whole) = (part as f64, whole as f64);
    (whole > 0.0).then(|| (part * 1000.0 / whole).round() / 10.0)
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
        BETWEEN_STAGES,
        stages.iter().filter_map(|t| t.between_stages).collect(),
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
    let traces = stages.len() as u64;
    let joined = stages.iter().filter(|t| t.joined).count() as u64;
    RequestStages {
        traces,
        incomplete,
        joined,
        joined_share_pct: share_pct(joined, traces),
        stages: out,
        engine_overhead_share_pct,
    }
}

/// The `traceparent` header of a sampled request: version 00, the trace id,
/// a parent span id, and the sampled flag.
pub fn traceparent(trace_id: u128, parent_span_id: u64) -> String {
    format!("00-{trace_id:032x}-{parent_span_id:016x}-01")
}

/// The span in which the JWT stage verifies a token, or finds it in the
/// verified-token cache (the JWT crate's `auth.rs`, under crates/auth).
pub const JWT_CLAIMS_SPAN: &str = "decode_and_parse_jwt_claims";

/// A trace whose `normalize` span is shorter than this found its operation
/// in the normalized-query cache: on a hit the span only names the
/// operation (`graphql/frontend`'s `tier1.rs`), on a miss it normalizes,
/// 26.7 µs at p50 for the reference query (#9's baseline). The engine
/// counts no hits, so this is how a run tells them.
pub const TIER1_HIT_BELOW_NS: u64 = 3_000;

/// The stages that judge a step of the open loop (spec 02, "High
/// concurrency"): its JWT stage, its connector round trip (a run whose
/// connector p99 rises is backend-bound), the engine's own share, the
/// tier 1 hits that its traces show, and the JWT stage split by whether the
/// verified-token cache could have held the token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepStages {
    pub one_in: u64,
    /// Successful requests sent traced, and those whose trace came whole.
    pub traced: u64,
    pub complete: u64,
    /// Complete traces that joined at least one connector flight, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_share_pct: Option<f64>,
    /// `authentication_middleware`: the JWT stage of the latency budget.
    pub auth_us: Option<Latency>,
    /// [`JWT_CLAIMS_SPAN`] alone.
    pub jwt_claims_us: Option<Latency>,
    pub normalize_us: Option<Latency>,
    pub connector_round_trip_us: Option<Latency>,
    /// End to end minus the connector round trip.
    pub engine_overhead_us: Option<Latency>,
    pub server_total_us: Option<Latency>,
    /// The root span minus the connector round trip, per request: the
    /// engine's own server-side time ([`ENGINE_OVERHEAD_SERVER`]; #181).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_server_us: Option<Latency>,
    /// End to end minus the root span, per request: the load generator,
    /// loopback, and the engine before its root span opens and after it
    /// closes ([`OUTSIDE_SERVER`]; #181).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_server_us: Option<Latency>,
    /// Complete traces whose `normalize` was a hit ([`TIER1_HIT_BELOW_NS`]).
    pub tier1_hit_pct: Option<f64>,
    /// [`JWT_CLAIMS_SPAN`] of the requests whose token the verified-token
    /// cache cannot have held: its first use on the node, or its entry past
    /// the cache's lifetime. Every one of them verifies the token in full.
    pub jwt_claims_must_miss_us: Option<Latency>,
    /// The others: a hit, unless the cache's byte bound evicted the entry.
    /// The engine counts no hits, and for a cheap signature such as HS256 a
    /// hit and a miss are too close to tell one trace from another, so the
    /// gap between these two is what shows the cache serving hits.
    pub jwt_claims_may_hit_us: Option<Latency>,
}

/// Summarizes the traced requests of one step (`shapes` by request index).
pub fn step_stages(
    traced: &[TracedRequest],
    must_miss: &HashSet<u128>,
    traces: &HashMap<u128, Vec<SpanRecord>>,
    shapes: &[Shape],
    one_in: u64,
) -> StepStages {
    let mut auth = Vec::new();
    let mut claims = Vec::new();
    let (mut claims_miss, mut claims_may_hit) = (Vec::new(), Vec::new());
    let mut normalize = Vec::new();
    let mut connector = Vec::new();
    let mut overhead = Vec::new();
    let mut server = Vec::new();
    let mut engine_server = Vec::new();
    let mut outside_server = Vec::new();
    let mut joined = 0;
    let mut tier1_hits = 0_u64;
    for request in traced {
        let Some((spans, &shape)) = traces
            .get(&request.trace_id)
            .zip(shapes.get(request.request))
        else {
            continue;
        };
        let Ok(stages) = stages_of(spans, shape) else {
            continue;
        };
        let total = |name: &str| -> Option<u64> {
            let mut matching = spans.iter().filter(|s| s.name == name).peekable();
            matching.peek()?;
            Some(matching.map(SpanRecord::duration_ns).sum())
        };
        if let Some(ns) = stage_of(&stages, "auth") {
            auth.push(ns);
        }
        if let Some(ns) = total(JWT_CLAIMS_SPAN) {
            claims.push(ns);
            if must_miss.contains(&request.trace_id) {
                claims_miss.push(ns);
            } else {
                claims_may_hit.push(ns);
            }
        }
        if let Some(ns) = total("normalize") {
            normalize.push(ns);
            tier1_hits += u64::from(ns < TIER1_HIT_BELOW_NS);
        }
        joined += u64::from(stages.joined);
        connector.push(stages.connector());
        overhead.push(request.latency_ns.saturating_sub(stages.connector()));
        server.push(stages.server_total);
        engine_server.push(stages.server_total.saturating_sub(stages.connector()));
        outside_server.push(request.latency_ns.saturating_sub(stages.server_total));
    }
    let summary = |samples: Vec<u64>| Summary::from_samples(samples).map(Latency::from);
    StepStages {
        one_in,
        traced: traced.len() as u64,
        complete: server.len() as u64,
        joined_share_pct: share_pct(joined, server.len() as u64),
        tier1_hit_pct: share_pct(tier1_hits, normalize.len() as u64),
        auth_us: summary(auth),
        jwt_claims_us: summary(claims),
        jwt_claims_must_miss_us: summary(claims_miss),
        jwt_claims_may_hit_us: summary(claims_may_hit),
        normalize_us: summary(normalize),
        connector_round_trip_us: summary(connector),
        engine_overhead_us: summary(overhead),
        server_total_us: summary(server),
        engine_server_us: summary(engine_server),
        outside_server_us: summary(outside_server),
    }
}

/// The time of the stage called `name` in one trace, if it had it.
fn stage_of(stages: &TraceStages, name: &str) -> Option<u64> {
    stages
        .table
        .iter()
        .position(|s| s.name == name)
        .and_then(|i| stages.stages.get(i).copied().flatten())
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
        let t = stages_of(&trace(), Shape::Graphql).unwrap();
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

    /// Two traced requests of a step: one with a tier 1 hit and a cached
    /// token (short `normalize` and claims spans), one that missed both.
    #[test]
    fn a_step_s_traces_give_its_jwt_stage_connector_and_hits() {
        let mut hit = trace();
        hit.retain(|s| s.name != "normalize");
        hit.push(span("normalize", 40, 1));
        hit.push(span(JWT_CLAIMS_SPAN, 2, 2));
        let mut miss = trace();
        miss.push(span(JWT_CLAIMS_SPAN, 2, 8));
        let mut traces = HashMap::new();
        traces.insert(1, hit);
        traces.insert(2, miss);
        let traced = [
            TracedRequest {
                trace_id: 1,
                request: 0,
                latency_ns: 1_100_000,
            },
            TracedRequest {
                trace_id: 2,
                request: 0,
                latency_ns: 1_300_000,
            },
            // Its trace never came.
            TracedRequest {
                trace_id: 3,
                request: 0,
                latency_ns: 1_000_000,
            },
        ];
        let must_miss = HashSet::from([2]);
        let step = step_stages(&traced, &must_miss, &traces, &[Shape::Graphql], 20);
        assert_eq!((step.one_in, step.traced, step.complete), (20, 3, 2));
        assert_eq!(step.tier1_hit_pct, Some(50.0));
        assert_eq!(step.jwt_claims_must_miss_us.as_ref().unwrap().p50, 8.0);
        assert_eq!(step.jwt_claims_may_hit_us.as_ref().unwrap().p50, 2.0);
        assert_eq!(step.auth_us.as_ref().unwrap().p50, 10.0);
        assert_eq!(step.connector_round_trip_us.as_ref().unwrap().max, 600.0);
        // End to end less the 600 µs connector round trip.
        let overhead = step.engine_overhead_us.as_ref().unwrap();
        assert_eq!((overhead.min, overhead.max), (500.0, 700.0));
        assert_eq!(step.normalize_us.as_ref().unwrap().min, 1.0);
        assert_eq!(step.jwt_claims_us.as_ref().unwrap().max, 8.0);

        let none = step_stages(&[], &must_miss, &traces, &[Shape::Graphql], 20);
        assert_eq!((none.complete, none.tier1_hit_pct), (0, None));
        assert!(none.connector_round_trip_us.is_none());
        assert!(none.engine_server_us.is_none() && none.outside_server_us.is_none());
    }

    /// A step's traced requests split end to end three ways (#181): the
    /// connector round trip, the rest of the root span (the engine's own
    /// server-side time), and the time outside the root span.
    #[test]
    fn a_step_s_traces_split_end_to_end_at_the_root_span_and_the_connector() {
        // Roots of 1,000 and 1,500 µs, each with a 600 µs connector round trip.
        let mut long = trace();
        long.retain(|s| s.name != "/graphql");
        long.push(span("/graphql", 0, 1500));
        let traces = HashMap::from([(1, trace()), (2, long)]);
        let traced = [
            TracedRequest {
                trace_id: 1,
                request: 0,
                latency_ns: 1_100_000,
            },
            TracedRequest {
                trace_id: 2,
                request: 0,
                latency_ns: 2_300_000,
            },
        ];
        let step = step_stages(&traced, &HashSet::new(), &traces, &[Shape::Graphql], 20);
        let span_of = |l: Option<&Latency>| l.map(|l| (l.min, l.max)).unwrap();
        assert_eq!(span_of(step.server_total_us.as_ref()), (1000.0, 1500.0));
        assert_eq!(span_of(step.engine_server_us.as_ref()), (400.0, 900.0));
        assert_eq!(span_of(step.outside_server_us.as_ref()), (100.0, 800.0));
        // The client's end to end less the connector, for comparison.
        assert_eq!(span_of(step.engine_overhead_us.as_ref()), (500.0, 1700.0));
    }

    #[test]
    fn repeated_spans_add_up() {
        let mut spans = trace();
        spans.push(span("send_request", 2000, 300));
        spans.push(span("execute_remote_join_query", 1900, 400));
        let t = stages_of(&spans, Shape::Graphql).unwrap();
        assert_eq!(t.connector(), 900_000);
        assert_eq!(t.stages[7], Some(400_000));
    }

    #[test]
    fn traces_without_their_root_or_a_required_span_are_incomplete() {
        let mut spans = trace();
        spans.retain(|s| s.name != "/graphql");
        assert_eq!(stages_of(&spans, Shape::Graphql), Err(Incomplete::NoRoot));
        let mut spans = trace();
        spans.retain(|s| s.name != "read_response_body");
        assert_eq!(
            stages_of(&spans, Shape::Graphql),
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
        let report = summarize(&names, &[Shape::Graphql; 2], &traced, &traces, 10, 29);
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
        let t = stages_of(&mcp_trace(), Shape::ToolCall).unwrap();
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
        let report = summarize(
            &names,
            &[Shape::ToolCall],
            &traced,
            &HashMap::from([(1, mcp_trace())]),
            1,
            12,
        );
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
            assert_eq!(
                stages_of(&spans, Shape::ToolCall),
                Err(Incomplete::Missing(name)),
                "{name}"
            );
        }
        // A GraphQL trace has no layer of its own.
        assert_eq!(stages_of(&trace(), Shape::Graphql).unwrap().mcp_layer, None);
    }

    /// A complete trace of a `tools/list`: root 100 µs, auth 6, the `mcp`
    /// span 15 with no child, and the reply's write 4.
    fn list_trace() -> Vec<SpanRecord> {
        vec![
            span("/mcp", 0, 100),
            span("authentication_middleware", 5, 6),
            span("mcp", 40, 15),
            span("write_response", 90, 4),
        ]
    }

    #[test]
    fn another_mcp_method_breaks_into_auth_the_layer_and_the_time_between() {
        let t = stages_of(&list_trace(), Shape::McpMethod).unwrap();
        assert_eq!(t.table, MCP_METHOD_STAGES);
        assert_eq!(t.mcp_layer, Some(15_000));
        // 100 - 6 auth - 4 write - 15 mcp.
        assert_eq!(t.between_stages, Some(75_000));
        let traced = [TracedRequest {
            trace_id: 1,
            request: 0,
            latency_ns: 300_000,
        }];
        let report = summarize(
            &["l".to_string()],
            &[Shape::McpMethod],
            &traced,
            &HashMap::from([(1, list_trace())]),
            1,
            3,
        );
        let l = &report.per_request["l"];
        let order: Vec<&str> = l.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(
            order,
            [
                "auth",
                "write",
                "mcp_layer",
                "between_stages",
                "server_total",
                "end_to_end",
                "engine_overhead",
                "engine_overhead_server",
                "outside_server"
            ]
        );
        assert_eq!(named(&l.stages, BETWEEN_STAGES).p50, 75.0);
        assert_eq!(named(&l.stages, "write").p50, 4.0);
        assert_eq!(named(&l.stages, OUTSIDE_SERVER).p50, 200.0);
        // Without the `mcp` span, auth or the write it is incomplete; under another
        // root it has none.
        for name in ["mcp", "authentication_middleware", "write_response"] {
            let mut spans = list_trace();
            spans.retain(|s| s.name != name);
            assert_eq!(
                stages_of(&spans, Shape::McpMethod),
                Err(Incomplete::Missing(name))
            );
        }
        assert_eq!(
            stages_of(&list_trace(), Shape::Graphql),
            Err(Incomplete::NoRoot)
        );
        // A tool call's trace has no time between stages of its own.
        assert_eq!(
            stages_of(&mcp_trace(), Shape::ToolCall)
                .unwrap()
                .between_stages,
            None
        );
    }

    #[test]
    fn a_request_s_shape_is_its_kind_and_mcp_method() {
        let request = |v: serde_json::Value| -> Request { serde_json::from_value(v).unwrap() };
        let mcp = |method: &str| {
            request(serde_json::json!({
                "name": "m", "endpoint": "/mcp",
                "body": {"jsonrpc": "2.0", "id": 1, "method": method, "params": {}}
            }))
        };
        assert_eq!(
            Shape::of(&request(serde_json::json!({"name": "g", "query": "{ a }"}))),
            Shape::Graphql
        );
        assert_eq!(Shape::of(&mcp("tools/call")), Shape::ToolCall);
        assert_eq!(Shape::of(&mcp("tools/list")), Shape::McpMethod);
        assert_eq!(Shape::of(&mcp("server/discover")), Shape::McpMethod);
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
        let report = summarize(&names, &[Shape::Graphql], &traced, &traces, 1, 0);
        let joins = named(&report.per_request["a"].stages, "remote_joins");
        assert_eq!((joins.min, joins.p50, joins.max), (0.0, 0.0, 50.0));
    }

    /// [`trace`] for a request that joined another's connector call: its
    /// wait (400 µs) instead of its own send and read.
    fn joined_trace() -> Vec<SpanRecord> {
        let mut spans = trace();
        spans.retain(|s| s.name != "send_request" && s.name != "read_response_body");
        spans.push(span(JOIN_SPAN, 170, 400));
        spans
    }

    #[test]
    fn a_joined_request_counts_its_wait_as_the_connector_round_trip() {
        let t = stages_of(&joined_trace(), Shape::Graphql).unwrap();
        assert_eq!(t.connector(), 400_000);
        assert!(t.joined);
        assert!(!stages_of(&trace(), Shape::Graphql).unwrap().joined);
    }

    #[test]
    fn a_step_counts_joined_tool_calls_among_complete_traces() {
        let mut joined = mcp_trace();
        joined.retain(|s| s.name != "send_request" && s.name != "read_response_body");
        joined.push(span(JOIN_SPAN, 106, 400));
        let traced = [1, 2, 3].map(|trace_id| TracedRequest {
            trace_id,
            request: 0,
            latency_ns: 1_000_000,
        });
        let step = step_stages(
            &traced,
            &HashSet::new(),
            &HashMap::from([(1, joined), (2, mcp_trace())]),
            &[Shape::ToolCall],
            1,
        );
        assert_eq!(step.complete, 2);
        assert_eq!(step.joined_share_pct, Some(50.0));
        let connector = step.connector_round_trip_us.unwrap();
        assert_eq!((connector.min, connector.max), (400.0, 500.0));
    }

    #[test]
    fn a_request_that_leads_one_call_and_joins_another_sums_both() {
        let mut spans = trace();
        spans.push(span(JOIN_SPAN, 1000, 200));
        let t = stages_of(&spans, Shape::Graphql).unwrap();
        // 500 + 100 of its own call, 200 waiting on the other.
        assert_eq!(t.connector(), 800_000);
        assert!(t.joined);
    }

    #[test]
    fn without_its_own_call_or_a_join_the_connector_stage_is_missing() {
        let mut spans = joined_trace();
        spans.retain(|s| s.name != JOIN_SPAN);
        assert_eq!(
            stages_of(&spans, Shape::Graphql),
            Err(Incomplete::Missing("send_request"))
        );
        // Half of its own call and no join is still incomplete.
        let mut spans = trace();
        spans.retain(|s| s.name != "send_request");
        assert_eq!(
            stages_of(&spans, Shape::Graphql),
            Err(Incomplete::Missing("send_request"))
        );
    }

    #[test]
    fn a_join_does_not_hide_a_missing_span_of_a_call_the_request_led() {
        for (present, missing) in [
            ("send_request", "read_response_body"),
            ("read_response_body", "send_request"),
        ] {
            let mut spans = joined_trace();
            spans.push(span(present, 1000, 200));
            assert_eq!(
                stages_of(&spans, Shape::Graphql),
                Err(Incomplete::Missing(missing))
            );
        }
    }

    #[test]
    fn joined_traces_are_counted_per_request_and_overall() {
        let names = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let traces = HashMap::from([
            (1, joined_trace()),
            (2, trace()),
            (3, trace()),
            (4, trace()),
        ]);
        let sent = |trace_id, request| TracedRequest {
            trace_id,
            request,
            latency_ns: 1_000_000,
        };
        // c's only trace never arrived.
        let traced = [sent(1, 0), sent(2, 0), sent(3, 1), sent(4, 1), sent(5, 2)];
        let report = summarize(&names, &[Shape::Graphql; 3], &traced, &traces, 1, 0);
        assert_eq!((report.complete, report.joined), (4, 1));
        assert_eq!(report.joined_share_pct, Some(25.0));
        let a = &report.per_request["a"];
        assert_eq!((a.traces, a.joined, a.joined_share_pct), (2, 1, Some(50.0)));
        let connector = named(&a.stages, "connector_round_trip");
        assert_eq!((connector.min, connector.max), (400.0, 600.0));
        let b = &report.per_request["b"];
        assert_eq!((b.joined, b.joined_share_pct), (0, Some(0.0)));
        let c = &report.per_request["c"];
        assert_eq!((c.traces, c.joined, c.joined_share_pct), (0, 0, None));
        assert_eq!(share_pct(1, 3), Some(33.3));
    }

    /// Results written before the joined share existed still read.
    #[test]
    fn a_stages_report_without_the_joined_share_reads() {
        let old = serde_json::json!({
            "one_in": 10,
            "traced": 1,
            "complete": 1,
            "spans_received": 15,
            "per_request": {
                "a": {
                    "traces": 1,
                    "incomplete": 0,
                    "stages": [],
                    "engine_overhead_share_pct": null
                }
            }
        });
        let report: StagesReport = serde_json::from_value(old).unwrap();
        assert_eq!((report.joined, report.joined_share_pct), (0, None));
        assert_eq!(report.per_request["a"].joined, 0);
    }

    #[test]
    fn the_traceparent_is_w3c() {
        assert_eq!(
            traceparent(0xabc, 0x1),
            "00-00000000000000000000000000000abc-0000000000000001-01"
        );
    }
}
