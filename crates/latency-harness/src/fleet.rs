//! `fleet`: spec 02's high-concurrency load test (section "High
//! concurrency", targets H1 to H6; ADR 0020; #135), on one machine.
//!
//! The machine is split by cores ([`layout`]): a **node** is one engine
//! pinned to one core of its own, a second node takes a second core,
//! Postgres and ndc-postgres share the cores after them (their capacity is
//! recorded in the report), and the load generator, this harness, takes
//! the last two. One machine is what a CI job gets (a boat runner cannot
//! start more sandboxes), and it is enough for H2 to H6 on one node and
//! for H5 on two; H1's 500,000 sessions follow from them, as spec 02 H1's
//! "Checked by" allows when the sandbox limits do not reach them.
//!
//! A run goes:
//!
//! 1. **Stack.** The workload's containers on the backend's cores.
//! 2. **Calibration.** A closed loop at concurrency 64 on one node: its
//!    throughput is the node's **stated rate**, the 100 % of every step.
//! 3. **Rounds** (5 by default; spec 02 "Paired"). Each round runs three
//!    passes, and each pass starts its engines afresh, then runs the
//!    **single-user pass** and the **loaded run** back to back:
//!    - one node over HTTP/1.1, the steps 10 % to 100 % (H2, H2a, H3): the
//!      stated rate is the node's saturated throughput, so past it is H4's
//!      overload, measured against C_rps in step 4;
//!    - one node over HTTP/2, the steps 50 % and 100 % (H3 over HTTP/2);
//!    - two nodes, requests sent to them in turn (H5, H1), the steps of
//!      twice the stated rate.
//!
//!    The single-user pass is the loaded run's own request mix (its
//!    sessions, roles and fresh values) at a load low enough that requests
//!    seldom overlap (`--single-rate`, 40 req/s by default, so about 0.1 in
//!    flight), timed by the same client. A closed loop as one user would
//!    send one role's rows only, which differ in size from the mix.
//! 4. **Overload** (H4), in rounds again: one node at the capacity found
//!    in step 3 (C_rps), then 150 %, 200 % and back to 50 % of it.
//! 5. **Over the bound** (H6), once: one node at exactly ADR 0020's
//!    connection bound, then one with 10 % more sessions than the bound, at
//!    C_rps and the same rate per session ([`at_bound_rate`]). H6 judges the
//!    connected sessions' p99 against the run at the bound (#176), unless
//!    the load generator's send lag rose past 105 % of the run at the
//!    bound's (#183). The run over the bound is two child runs started
//!    together: the connected sessions on the load generator's cores, and
//!    the refused sessions on the idle second node's core
//!    ([`RefusedApart`], #183).
//! 6. **Verified-token cache full** (H3 again, ADR 0020 section 3), once
//!    per HTTP version: the cache filled to its bound before the reading at
//!    zero connections.
//!
//! Three options run one part alone, with no calibration, to compare
//! builds: `--overload-at` (H4, #164), `--over-bound-at` (H6, #165, #176:
//! each round one node at exactly the bound and one over it, paired, see
//! [`bound_passes`]) and `--memory-at` (H3, #167: each round one node over
//! HTTP/1.1 and one over HTTP/2, the steps 10 % and 30 % of the rate given,
//! so memory per session, its growth, and p50 and p99 at light load).
//!
//! Each run is a child `latency-harness run --open-loop`, pinned to the
//! harness's cores, whose report is kept beside this one's. Every step is
//! judged on the median of its per-round ratios to the **light step** of
//! the same round ([`light_step`]: the run's own 10 % step, #168), and on
//! how many rounds are within the target; a step over the bound, when the
//! report has runs at the bound, on its ratios to the same round's run at
//! the bound instead ([`judge_at_bound`], spec 02 H6). The single-user pass
//! idles the pinned cores between requests and runs about 20 % slower than
//! the light step, so its ratios stay in the report as a reference column,
//! not as the judge. A step whose connector round trip p99 rose above 105 % of the
//! light step's is **backend-bound**, neither pass nor fail. A run that
//! could not be made (a crash, a timeout of the stack) is an
//! **infrastructure failure**, listed apart and never counted as a
//! target's failure. So is a run the load generator could not open all its
//! connections for on its own side ([`load_generator_failure`], #184): it
//! is kept, its steps and H6 are not measured, and none of its sessions is
//! counted as failed. Before anything starts, the run caps the machine's
//! TIME_WAIT sockets, or refuses to start ([`crate::time_wait`]).

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rates, counts and byte figures far below the limits of the casts"
)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};

use crate::memory::MemoryReport;
use crate::open_loop::{LoadGeneratorErrors, Overrides, StepReport, TokenCacheFill};
use crate::report::{Latency, Machine, Report, Stamp, WorkloadInfo};
use crate::stack::{Running, pinned};
use crate::stats::median;
use crate::workload::{Engine, Http, Workload};

/// spec 02 H1 and H2: loaded p50 and p99 at most this share of the
/// baseline ones (the light step's, [`LIGHT_PCT`]), in percent.
pub const FLAT_PCT: f64 = 105.0;
/// The load of the **light step**, in percent of the stated rate: the step
/// every other step's flatness is judged against (#168), in place of the
/// single-user pass, which spec 02 names but which runs slower than a
/// lightly loaded node (its cores idle between requests).
pub const LIGHT_PCT: u32 = 10;
/// ADR 0020 section 4: the proposed connection bound per node.
pub const CONNECTION_BOUND: u64 = 65_536;
/// ADR 0020 section 7: the proposed longest admission wait W, in µs.
pub const WAIT_BOUND_US: f64 = 10_000.0;
/// spec 02 H4 (c): a `503` answered in at most this, server side, in µs.
pub const SHED_ANSWER_US: f64 = 1_000.0;
/// spec 02 H2a: the capacity floor per node.
pub const FLOOR_SESSIONS: u64 = 50_000;
pub const FLOOR_RPS: f64 = 5_000.0;
/// spec 02 H5: two nodes' C_rps at least this many times one node's.
pub const SCALE_MIN: f64 = 1.9;
/// spec 02 H4 (e): goodput past C_rps at least this share of C_rps.
pub const GOODPUT_MIN_PCT: f64 = 95.0;
/// spec 02 H4 (f): RSS past C_rps at most this share of RSS at C_rps.
pub const RSS_MAX_PCT: f64 = 110.0;
/// How long a single-user pass that had errors waits before it runs again.
pub const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// The backend's capacity, as `docker-compose.yaml` starts the fleet
/// workload's services.
pub const CONNECTOR: &str = "ndc-postgres (docker-compose.yaml service \
    postgres_connector_ndc_v01), its pool at the configuration's default of 50 connections";
pub const DATABASE: &str =
    "Postgres 16 with PostGIS (service postgres), max_connections 1000, fsync off";

/// The default steps of the one-node and two-node runs, in percent of
/// the stated rate: up to the saturated throughput.
fn default_steps() -> Vec<u32> {
    (1..=10).map(|k| k * 10).collect()
}

/// The steps of `--memory-at`, in percent of its rate: the light step and
/// 30 %, #135's C_rps on one node.
pub const MEMORY_STEPS: [u32; 2] = [LIGHT_PCT, 30];

#[derive(Debug, Clone, clap::Args)]
pub struct FleetArgs {
    /// The workload file (JSON) with an `open_loop` and a `stack`.
    #[arg(long)]
    pub workload: PathBuf,
    /// The repository root, which workload paths are relative to.
    #[arg(long, default_value = ".")]
    pub root: PathBuf,
    /// Where the release binaries are.
    #[arg(long, default_value = "target/release")]
    pub bin_dir: PathBuf,
    /// Where to write the JSON report; the runs' own reports go beside it.
    #[arg(long)]
    pub out: PathBuf,
    /// Rounds of paired runs (spec 02 "Paired": at least 5).
    #[arg(long, default_value_t = 5)]
    pub rounds: usize,
    /// Sessions of every loaded run but H6's (default: the workload's).
    #[arg(long)]
    pub sessions: Option<u64>,
    /// The steps of the one-node and two-node runs, in percent of their
    /// stated rate (default: 10 to 100 by 10).
    #[arg(long, value_delimiter = ',')]
    pub steps: Vec<u32>,
    /// Seconds per step.
    #[arg(long, default_value_t = 20)]
    pub step_seconds: u64,
    /// The single-user pass: this many sessions...
    #[arg(long, default_value_t = 200)]
    pub single_sessions: u64,
    /// ...offering this many requests per second together...
    #[arg(long, default_value_t = 40.0)]
    pub single_rate: f64,
    /// ...for this many seconds.
    #[arg(long, default_value_t = 45)]
    pub single_seconds: u64,
    /// H6's sessions (default: 10 % above ADR 0020's connection bound).
    #[arg(long)]
    pub h6_sessions: Option<u64>,
    /// One request in this many is traced in the loaded runs.
    #[arg(long, default_value_t = 20)]
    pub stages_one_in: u64,
    /// One request in this many is traced in the single-user passes.
    #[arg(long, default_value_t = 5)]
    pub single_stages_one_in: u64,
    /// The closed loop's concurrency that measures a node's stated rate.
    #[arg(long, default_value_t = 64)]
    pub calibrate_concurrency: usize,
    /// Run only the overload rounds (H4), at this C_rps in requests per
    /// second, with no calibration, no steps to find C_rps, no H6 and no
    /// full-cache runs: to compare builds past capacity (#164).
    #[arg(long, conflicts_with_all = ["over_bound_at", "memory_at"])]
    pub overload_at: Option<f64>,
    /// Run only H6, over the bound, at this rate in requests per second:
    /// each round one node with `--h6-sessions` sessions and one at exactly
    /// the connection bound with the same rate per session, both with the
    /// steps 10 % and 100 %, no calibration and no single-user pass. The
    /// connected sessions' p99 is judged against the run at the bound,
    /// paired within rounds (#165, #176).
    #[arg(long, conflicts_with = "memory_at")]
    pub over_bound_at: Option<f64>,
    /// Run only H3, memory per session, at this rate in requests per
    /// second (the 100 % of the steps): each round one node over HTTP/1.1
    /// and one over HTTP/2, with the steps 10 % and 30 % (or `--steps`), no
    /// calibration and no single-user pass; to compare builds' memory per
    /// idle session, its growth after the steps, and p50 and p99 at light
    /// load (#167).
    #[arg(long)]
    pub memory_at: Option<f64>,
}

/// Which cores each part of the run is pinned to (`taskset` lists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    /// One core per node. In a one-node run over the bound, the second
    /// node's core sends the refused sessions' requests ([`RefusedApart`]).
    pub nodes: Vec<String>,
    /// Postgres and the connector.
    pub backend: String,
    /// The load generator.
    pub harness: String,
}

/// Cores 0 and 1 for the two nodes, the last two for the load generator,
/// those between for the backend.
pub fn layout(cpus: usize) -> anyhow::Result<Layout> {
    ensure!(
        cpus >= 6,
        "fleet needs at least 6 cores (two nodes, two for the backend, two for the load), \
         found {cpus}"
    );
    Ok(Layout {
        nodes: vec!["0".into(), "1".into()],
        backend: format!("2-{}", cpus - 3),
        harness: format!("{}-{}", cpus - 2, cpus - 1),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// One node, HTTP/1.1, the steps: H2, H2a, H3.
    OneNode,
    /// One node, HTTP/2: H3 over HTTP/2.
    OneNodeHttp2,
    /// Two nodes, requests in turn: H5, H1.
    TwoNodes,
    /// One node at and past C_rps: H4.
    Overload,
    /// One node, 10 % more sessions than the connection bound: H6.
    OverBound,
    /// One node, exactly the connection bound's sessions: what H6's
    /// connected sessions are judged against, paired within rounds (#176).
    AtBound,
    /// One node, the verified-token cache filled first: H3 with it full.
    TokenCacheFull,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One step of a run, or a single-user pass, in short: what the targets
/// read. Latencies in µs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Point {
    pub percent: u32,
    pub offered_rps: f64,
    pub goodput_rps: f64,
    pub requests: u64,
    pub errors: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_samples: Vec<String>,
    /// Requests whose connection the load generator could not open on its
    /// own side (#184): infrastructure, not in `errors`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub load_generator_errors: u64,
    pub shed: u64,
    /// Requests refused at the connection bound (H6), apart from `shed`.
    #[serde(default)]
    pub refused: u64,
    pub reconnects: u64,
    pub connections_open: u64,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    /// Requests scheduled 5 s or more into the step.
    pub settled_p99_us: Option<f64>,
    pub rss_bytes: Option<u64>,
    pub connector_p50_us: Option<f64>,
    pub connector_p99_us: Option<f64>,
    pub engine_overhead_p99_us: Option<f64>,
    /// Where end to end went, beside the connector round trip (#181): the
    /// engine's root span (`server_total`), that less the connector round
    /// trip (`engine_server`, the engine's own server-side time), end to end
    /// less the root span (`outside_server`: the load generator, loopback,
    /// and the engine before its root span opens), all from the traced
    /// requests; and the load generator's send lag, from every successful
    /// request (`open_loop::StepReport::send_lag_us`). `None` in reports
    /// made before #181.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_total_p50_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_total_p99_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_server_p50_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_server_p99_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_server_p50_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_server_p99_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_p50_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_p99_us: Option<f64>,
    /// The JWT stage (`authentication_middleware`).
    pub auth_p50_us: Option<f64>,
    pub auth_p99_us: Option<f64>,
    pub jwt_claims_p50_us: Option<f64>,
    pub jwt_claims_p99_us: Option<f64>,
    /// `jwt_claims_p50_us` of the requests whose token the verified-token
    /// cache cannot have held, and of the others (`stages::StepStages`).
    pub jwt_claims_must_miss_p50_us: Option<f64>,
    pub jwt_claims_may_hit_p50_us: Option<f64>,
    /// Read from the traces' spans (`stages::TIER1_HIT_BELOW_NS`).
    pub tier1_hit_pct: Option<f64>,
    /// What caches with no bound would have hit, from what was sent.
    pub ideal_tier1_hit_pct: Option<f64>,
    pub ideal_verified_token_hit_pct: Option<f64>,
    pub traces: u64,
    /// The verified-token cache's own counts (`cache_stats`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cache: Option<crate::cache_stats::StepTokenCache>,
    /// What the `503`s and the admitted requests said of admission control
    /// (`open_loop::AdmissionSeen`; #164).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub shed_reasons: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub shed_without_retry_after: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shed_server_p99_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shed_answer_p99_us: Option<f64>,
    #[serde(default)]
    pub admitted_after_wait: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_wait_p99_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_wait_max_us: Option<f64>,
}

impl Point {
    pub fn of(step: &StepReport) -> Self {
        let lat = |l: Option<&Latency>, f: fn(&Latency) -> f64| l.map(f);
        let stages = step.stages.as_ref();
        let stage = |pick: fn(&crate::stages::StepStages) -> Option<&Latency>,
                     f: fn(&Latency) -> f64| stages.and_then(pick).map(f);
        Self {
            percent: step.percent,
            offered_rps: step.offered_rps,
            goodput_rps: step.goodput_rps,
            requests: step.requests,
            errors: step.errors,
            error_samples: step.error_samples.iter().take(3).cloned().collect(),
            load_generator_errors: step.load_generator.count,
            shed: step.shed,
            refused: step.refused,
            reconnects: step.reconnects,
            connections_open: step.connections_open,
            p50_us: lat(step.latency_us.as_ref(), |l| l.p50),
            p99_us: lat(step.latency_us.as_ref(), |l| l.p99),
            settled_p99_us: lat(step.settled_latency_us.as_ref(), |l| l.p99),
            rss_bytes: step.rss.as_ref().map(|r| r.rss_bytes),
            connector_p50_us: stage(|s| s.connector_round_trip_us.as_ref(), |l| l.p50),
            connector_p99_us: stage(|s| s.connector_round_trip_us.as_ref(), |l| l.p99),
            engine_overhead_p99_us: stage(|s| s.engine_overhead_us.as_ref(), |l| l.p99),
            server_total_p50_us: stage(|s| s.server_total_us.as_ref(), |l| l.p50),
            server_total_p99_us: stage(|s| s.server_total_us.as_ref(), |l| l.p99),
            engine_server_p50_us: stage(|s| s.engine_server_us.as_ref(), |l| l.p50),
            engine_server_p99_us: stage(|s| s.engine_server_us.as_ref(), |l| l.p99),
            outside_server_p50_us: stage(|s| s.outside_server_us.as_ref(), |l| l.p50),
            outside_server_p99_us: stage(|s| s.outside_server_us.as_ref(), |l| l.p99),
            send_lag_p50_us: lat(step.send_lag_us.as_ref(), |l| l.p50),
            send_lag_p99_us: lat(step.send_lag_us.as_ref(), |l| l.p99),
            auth_p50_us: stage(|s| s.auth_us.as_ref(), |l| l.p50),
            auth_p99_us: stage(|s| s.auth_us.as_ref(), |l| l.p99),
            jwt_claims_p50_us: stage(|s| s.jwt_claims_us.as_ref(), |l| l.p50),
            jwt_claims_p99_us: stage(|s| s.jwt_claims_us.as_ref(), |l| l.p99),
            jwt_claims_must_miss_p50_us: stage(|s| s.jwt_claims_must_miss_us.as_ref(), |l| l.p50),
            jwt_claims_may_hit_p50_us: stage(|s| s.jwt_claims_may_hit_us.as_ref(), |l| l.p50),
            tier1_hit_pct: stages.and_then(|s| s.tier1_hit_pct),
            ideal_tier1_hit_pct: step.ideal_hits.as_ref().map(|h| h.tier1_pct),
            ideal_verified_token_hit_pct: step.ideal_hits.as_ref().map(|h| h.verified_token_pct),
            traces: stages.map_or(0, |s| s.complete),
            token_cache: step.token_cache.clone(),
            shed_reasons: step.shed_reasons.clone(),
            shed_without_retry_after: step.shed_without_retry_after,
            shed_server_p99_us: lat(step.shed_server_us.as_ref(), |l| l.p99),
            shed_answer_p99_us: lat(step.shed_answer_us.as_ref(), |l| l.p99),
            admitted_after_wait: step.admitted_after_wait,
            admission_wait_p99_us: lat(step.admission_wait_us.as_ref(), |l| l.p99),
            admission_wait_max_us: lat(step.admission_wait_us.as_ref(), |l| l.max),
        }
    }
}

/// One pass: its single-user pass and its loaded run, in short.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub kind: RunKind,
    /// From 1; 0 for a run made once.
    pub round: usize,
    pub http: Http,
    pub nodes: usize,
    pub sessions: u64,
    /// The loaded run's 100 %, in requests per second.
    pub stated_rps: f64,
    pub single_user: Option<Point>,
    /// The single-user pass had errors and was run again after
    /// [`RETRY_AFTER`].
    #[serde(default)]
    pub single_user_retried: bool,
    pub connected: u64,
    pub connect_errors: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_error_samples: Vec<String>,
    /// The connections the load generator could not open on its own side,
    /// at connect and in the steps (#184): an infrastructure failure
    /// ([`load_generator_failure`]), in none of the error counts. Absent in
    /// reports made before, which counted them in `connect_errors`.
    #[serde(default, skip_serializing_if = "LoadGeneratorErrors::is_empty")]
    pub load_generator: LoadGeneratorErrors,
    pub connect_shed: u64,
    /// Sessions refused at the connection bound (H6) on their first request.
    #[serde(default)]
    pub connect_refused: u64,
    pub connect_s: f64,
    pub memory: Option<MemoryReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cache_fill: Option<TokenCacheFill>,
    /// Role-check pairs alike and role-check errors.
    pub role_check_failures: u64,
    pub steps: Vec<Point>,
    /// The child reports this record was made from, beside the report.
    pub files: Vec<String>,
    /// A run over the bound whose refused sessions were sent by a child run
    /// of their own (#183), and how; its counts are added in above. `None`
    /// for every other run, and in reports made before #183, whose runs
    /// over the bound sent every session from one child run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_apart: Option<RefusedApart>,
}

/// H6's refused sessions sent apart from the connected ones (#183): a run
/// over the bound is two child runs started together. The run of the
/// connected sessions is exactly the bound's sessions at their share of the
/// rate (the run at the bound's, [`at_bound_rate`]), on the load
/// generator's cores; the run of the refused sessions, the sessions past
/// the bound at the rest of the rate, follows it, pinned to the second
/// node's core (idle in a one-node run), so turning them away no longer
/// competes with the connected sessions' sender.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefusedApart {
    /// The cores of the refused sessions' run (`taskset` list).
    pub cores: String,
    /// Its sessions, from `first_session`, and its rate in req/s at 100 %.
    pub first_session: u64,
    pub sessions: u64,
    pub stated_rps: f64,
    /// The local address its connections are opened from: one the run of
    /// the connected sessions does not use.
    pub source_address: std::net::IpAddr,
    /// The run of the connected sessions: its sessions and rate.
    pub connected_sessions: u64,
    pub connected_rps: f64,
}

/// How a pass over the bound is split (#183): `None` unless it is a
/// one-node run with more sessions than [`CONNECTION_BOUND`]. The refused
/// sessions' run is on `cores`, its connections from the address after the
/// `connected_addresses` the connected sessions' run uses (`127.0.0.1` and
/// up, towards the loopback node).
pub fn refused_apart(
    kind: RunKind,
    nodes: usize,
    sessions: u64,
    rate: f64,
    cores: &str,
    connected_addresses: u64,
) -> Option<RefusedApart> {
    if kind != RunKind::OverBound || nodes != 1 || sessions <= CONNECTION_BOUND {
        return None;
    }
    let connected_rps = at_bound_rate(rate, sessions);
    let last = u8::try_from(connected_addresses.max(1) + 1).ok()?;
    Some(RefusedApart {
        cores: cores.into(),
        first_session: CONNECTION_BOUND,
        sessions: sessions - CONNECTION_BOUND,
        stated_rps: round1(rate - connected_rps),
        source_address: std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, last)),
        connected_sessions: CONNECTION_BOUND,
        connected_rps,
    })
}

/// `record`, the run of the connected sessions over the bound, with the run
/// of its refused sessions (`refused`, from `file`) added in (#183): the
/// sessions, the rate and the connect counts summed, and per step the
/// offered load, goodput and counts. The latencies, the send lag and the
/// stages stay the connected sessions' (the refused ones have none).
pub fn with_refused_apart(
    mut record: RunRecord,
    apart: RefusedApart,
    refused: &crate::open_loop::OpenLoopReport,
    file: String,
) -> anyhow::Result<RunRecord> {
    let ours: Vec<u32> = record.steps.iter().map(|p| p.percent).collect();
    let theirs: Vec<u32> = refused.steps.iter().map(|s| s.percent).collect();
    ensure!(
        ours == theirs,
        "the refused sessions' run had the steps {theirs:?}, the connected sessions' {ours:?}"
    );
    record.sessions += refused.sessions;
    record.stated_rps = round1(record.stated_rps + refused.stated_rps);
    record.connected += refused.connect.connected;
    record.connect_errors += refused.connect.errors;
    record
        .connect_error_samples
        .extend(refused.connect.error_samples.iter().cloned());
    record.connect_error_samples.truncate(3);
    record.load_generator.merge(&refused.load_generator());
    record.connect_shed += refused.connect.shed;
    record.connect_refused += refused.connect.refused;
    for (p, s) in record.steps.iter_mut().zip(&refused.steps) {
        p.offered_rps = round1(p.offered_rps + s.offered_rps);
        p.goodput_rps = round1(p.goodput_rps + s.goodput_rps);
        p.requests += s.requests;
        p.errors += s.errors;
        p.load_generator_errors += s.load_generator.count;
        p.error_samples.extend(s.error_samples.iter().cloned());
        p.error_samples.truncate(3);
        p.shed += s.shed;
        p.refused += s.refused;
        p.reconnects += s.reconnects;
    }
    record.files.push(file);
    record.refused_apart = Some(apart);
    Ok(record)
}

/// A ratio paired within rounds (spec 02 "Paired"): each round's loaded
/// figure over its baseline one (the light step, or the single-user pass
/// for the reference columns), in percent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paired {
    pub per_round: Vec<f64>,
    pub median: f64,
    pub min: f64,
    pub max: f64,
    /// Rounds at or under the target.
    pub within: usize,
}

/// `(single, loaded)` per round, against `limit` percent.
pub fn paired(pairs: &[(f64, f64)], limit: f64) -> Option<Paired> {
    let per_round: Vec<f64> = pairs
        .iter()
        .filter(|(single, _)| *single > 0.0)
        .map(|(single, loaded)| round1(loaded / single * 100.0))
        .collect();
    Some(Paired {
        median: round1(median(&per_round)?),
        min: per_round.iter().copied().reduce(f64::min)?,
        max: per_round.iter().copied().reduce(f64::max)?,
        within: per_round.iter().filter(|&&r| r <= limit).count(),
        per_round,
    })
}

/// Rounds that must be within a target: 4 of 5 (spec 02 "Paired").
pub fn rounds_needed(rounds: usize) -> usize {
    (rounds * 4).div_ceil(5)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Pass,
    Fail,
    /// The connector round trip rose: neither pass nor fail (spec 02).
    BackendBound,
    /// Not measurable on this build, or not reached.
    NotMeasured,
}

/// One step across the rounds of one kind of run: the per-concurrency
/// level row of the report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Level {
    pub percent: u32,
    pub offered_rps: f64,
    pub connections: u64,
    /// Medians across rounds.
    pub goodput_rps: Option<f64>,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    /// The load generator's send lag at this step (#183), the median over the
    /// rounds: part of `p50_us` and `p99_us`, which are timed from each
    /// request's scheduled start. `None` in reports made before #181.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_p50_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_p99_us: Option<f64>,
    /// p50, p99 and the connector round trip's p99 against the same round's
    /// light step ([`light_step`]): what [`judge`] reads.
    #[serde(default)]
    pub p50_vs_light_pct: Option<Paired>,
    #[serde(default)]
    pub p99_vs_light_pct: Option<Paired>,
    #[serde(default)]
    pub connector_p99_vs_light_pct: Option<Paired>,
    /// Where the light step of these runs came from; `None` when they have
    /// none (HTTP/2's steps start at 50 %), and then no step is judged.
    #[serde(default)]
    pub light_from: Option<LightFrom>,
    /// The same three against the same round's single-user pass: a
    /// reference column, not the judge, since that pass, at about 0.1
    /// requests in flight, runs slower than the light step.
    #[serde(default)]
    pub p50_vs_single_pct: Option<Paired>,
    #[serde(default)]
    pub p99_vs_single_pct: Option<Paired>,
    #[serde(default)]
    pub connector_p99_vs_single_pct: Option<Paired>,
    /// A step over the bound (H6) against the same step of the same round's
    /// run at exactly the bound ([`at_bound_step`], #176): what
    /// [`judge_at_bound`] reads. `None` for every other step, and in reports
    /// made before #176, which have no run at the bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_p99_vs_at_bound_pct: Option<Paired>,
    /// Where the time of a step over the bound went, against the same step
    /// of the same round's run at the bound (#181): the engine's server-side
    /// total less the connector round trip, end to end less that total, and
    /// the load generator's send lag ([`Point`]). Reported beside the judge;
    /// of them, [`judge_at_bound`] reads only the send lag's p99
    /// ([`send_lag_rose`], #183).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_server_p50_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_server_p99_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_server_p50_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_server_p99_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_p50_vs_at_bound_pct: Option<Paired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_p99_vs_at_bound_pct: Option<Paired>,
    /// H6's pair (#181): each round's figures at this step, where end to end
    /// went, in the order of the runs. Empty for every other kind of run,
    /// and in reports made before #181.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_per_round: Vec<RoundTime>,
    /// Summed over the rounds.
    pub errors: u64,
    pub shed: u64,
    /// Requests refused at the connection bound, apart from `shed`.
    #[serde(default)]
    pub refused: u64,
    /// Requests the load generator could not open a connection for (#184),
    /// summed over the rounds: the step is then not measured.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub load_generator_errors: u64,
    /// (RSS at the step's end − RSS at zero connections) ÷ sessions.
    pub rss_per_session_bytes: Option<f64>,
    pub auth_p50_us: Option<f64>,
    pub auth_p99_us: Option<f64>,
    /// The JWT span of requests that must miss the verified-token cache,
    /// and of those that may hit it: the cache serves hits when the second
    /// is clearly the shorter.
    pub jwt_claims_must_miss_p50_us: Option<f64>,
    pub jwt_claims_may_hit_p50_us: Option<f64>,
    pub tier1_hit_pct: Option<f64>,
    /// What caches with no byte bound would have hit; the verified-token
    /// cache's actual ratio is in `token_cache`.
    pub ideal_tier1_hit_pct: Option<f64>,
    pub ideal_verified_token_hit_pct: Option<f64>,
    /// The verified-token cache's own counts, the median over the rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cache: Option<crate::cache_stats::StepTokenCache>,
    pub rounds: usize,
    pub status: Status,
}

/// One round's step, split where end to end went (#181), in µs: what the
/// client saw, the connector round trip, the engine's root span and that
/// less the connector, end to end less the root span, and the load
/// generator's send lag ([`Point`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoundTime {
    pub round: usize,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub connector_p50_us: Option<f64>,
    pub connector_p99_us: Option<f64>,
    pub server_total_p50_us: Option<f64>,
    pub server_total_p99_us: Option<f64>,
    pub engine_server_p50_us: Option<f64>,
    pub engine_server_p99_us: Option<f64>,
    pub outside_server_p50_us: Option<f64>,
    pub outside_server_p99_us: Option<f64>,
    pub send_lag_p50_us: Option<f64>,
    pub send_lag_p99_us: Option<f64>,
}

impl RoundTime {
    fn of(round: usize, p: &Point) -> Self {
        Self {
            round,
            p50_us: p.p50_us,
            p99_us: p.p99_us,
            connector_p50_us: p.connector_p50_us,
            connector_p99_us: p.connector_p99_us,
            server_total_p50_us: p.server_total_p50_us,
            server_total_p99_us: p.server_total_p99_us,
            engine_server_p50_us: p.engine_server_p50_us,
            engine_server_p99_us: p.engine_server_p99_us,
            outside_server_p50_us: p.outside_server_p50_us,
            outside_server_p99_us: p.outside_server_p99_us,
            send_lag_p50_us: p.send_lag_p50_us,
            send_lag_p99_us: p.send_lag_p99_us,
        }
    }
}

/// Where a run's light step comes from ([`light_step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LightFrom {
    /// The run's own step at [`LIGHT_PCT`] (the one-node and two-node
    /// runs).
    OwnStep,
    /// The one-node HTTP/1.1 run of the same round, for a run in rounds
    /// with no light step of its own (the overload rounds, whose steps are
    /// shares of C_rps). That run was made earlier in the fleet run, so the
    /// pair is of the same round but not back to back.
    SameRoundOneNode,
    /// The median, figure by figure, of the one-node HTTP/1.1 runs' light
    /// steps, for a run made once (over the bound).
    OneNodeMedian,
}

/// A run's own light step: its step at [`LIGHT_PCT`].
fn own_light_step(run: &RunRecord) -> Option<&Point> {
    run.steps.iter().find(|p| p.percent == LIGHT_PCT)
}

/// The light step `run`'s flatness is judged against, and where it came
/// from: the run's own ([`LightFrom::OwnStep`]); else, from `runs`, the
/// same round's one-node run of the same HTTP version
/// ([`LightFrom::SameRoundOneNode`]), or for a run made once (round 0) the
/// median of those runs' light steps ([`LightFrom::OneNodeMedian`]). `None`
/// when there is none: no one-node run of the same HTTP version has one
/// (HTTP/2, whose steps start at 50 %), or that round's was not made.
pub fn light_step(run: &RunRecord, runs: &[RunRecord]) -> Option<(Point, LightFrom)> {
    if let Some(own) = own_light_step(run) {
        return Some((own.clone(), LightFrom::OwnStep));
    }
    let donors = runs
        .iter()
        .filter(|r| r.kind == RunKind::OneNode && r.http == run.http);
    if run.round > 0 {
        let same = donors
            .filter(|r| r.round == run.round)
            .find_map(own_light_step)?;
        return Some((same.clone(), LightFrom::SameRoundOneNode));
    }
    let lights: Vec<&Point> = donors.filter_map(own_light_step).collect();
    let mid = |f: fn(&Point) -> Option<f64>| {
        let values: Vec<f64> = lights.iter().filter_map(|&p| f(p)).collect();
        median(&values)
    };
    (!lights.is_empty()).then(|| {
        let point = Point {
            percent: LIGHT_PCT,
            p50_us: mid(|p| p.p50_us),
            p99_us: mid(|p| p.p99_us),
            connector_p99_us: mid(|p| p.connector_p99_us),
            ..Point::default()
        };
        (point, LightFrom::OneNodeMedian)
    })
}

/// What a step over the bound is paired with (spec 02 H6, #176): the step
/// at the same percent of the same round's run at exactly the bound, among
/// `all`. `None` for a run of any other kind, or when that run was not made.
pub fn at_bound_step<'a>(run: &RunRecord, step: &Point, all: &'a [RunRecord]) -> Option<&'a Point> {
    if run.kind != RunKind::OverBound {
        return None;
    }
    all.iter()
        .filter(|r| r.kind == RunKind::AtBound && r.round == run.round && r.http == run.http)
        .find_map(|r| r.steps.iter().find(|p| p.percent == step.percent))
}

/// The levels of every step of `runs` (one kind, one run per round), each
/// run judged against its [`light_step`], found among `all` when it has
/// none of its own. Runs over the bound are judged against the runs at the
/// bound instead ([`judge_at_bound`]) when `all` has any.
pub fn levels(runs: &[&RunRecord], all: &[RunRecord]) -> Vec<Level> {
    let at_bound_made = all.iter().any(|r| r.kind == RunKind::AtBound);
    levels_judged(runs, all, at_bound_made)
}

/// [`levels`], with runs over the bound judged against the runs at the
/// bound when `at_bound_planned` (#176), even if none of those was made:
/// their steps are then not measured, never judged against the light step
/// instead.
fn levels_judged(runs: &[&RunRecord], all: &[RunRecord], at_bound_planned: bool) -> Vec<Level> {
    let lights: Vec<Option<(Point, LightFrom)>> = runs.iter().map(|r| light_step(r, all)).collect();
    let steps = runs.iter().map(|r| r.steps.len()).min().unwrap_or(0);
    let paired_at_bound =
        at_bound_planned && runs.first().is_some_and(|r| r.kind == RunKind::OverBound);
    (0..steps)
        .map(|k| {
            let at_bound: Vec<Option<&Point>> = runs
                .iter()
                .map(|r| at_bound_step(r, &r.steps[k], all))
                .collect();
            let mut l = level(runs, &lights, &at_bound, k);
            if paired_at_bound {
                l.status = judge_at_bound(&l);
            }
            l
        })
        .collect()
}

fn level(
    runs: &[&RunRecord],
    lights: &[Option<(Point, LightFrom)>],
    at_bound: &[Option<&Point>],
    k: usize,
) -> Level {
    let light: Vec<Option<&Point>> = lights.iter().map(|l| l.as_ref().map(|(p, _)| p)).collect();
    let single: Vec<Option<&Point>> = runs.iter().map(|r| r.single_user.as_ref()).collect();
    // Each round's step over the same round's baseline.
    let against = |bases: &[Option<&Point>], f: fn(&Point) -> Option<f64>| {
        let pairs: Vec<(f64, f64)> = runs
            .iter()
            .zip(bases)
            .filter_map(|(r, base)| Some((f((*base)?)?, f(&r.steps[k])?)))
            .collect();
        paired(&pairs, FLAT_PCT)
    };
    let mid = |f: fn(&Point) -> Option<f64>| {
        let values: Vec<f64> = runs.iter().filter_map(|r| f(&r.steps[k])).collect();
        median(&values).map(round1)
    };
    let rss: Vec<f64> = runs
        .iter()
        .filter_map(|r| {
            let zero = r.memory.as_ref()?.zero_connections.rss_bytes;
            Some((r.steps[k].rss_bytes?.saturating_sub(zero)) as f64 / r.sessions.max(1) as f64)
        })
        .collect();
    let first = &runs[0].steps[k];
    let mut level = Level {
        percent: first.percent,
        offered_rps: first.offered_rps,
        connections: runs[0].sessions * runs[0].nodes as u64,
        goodput_rps: mid(|p| Some(p.goodput_rps)),
        p50_us: mid(|p| p.p50_us),
        p99_us: mid(|p| p.p99_us),
        send_lag_p50_us: mid(|p| p.send_lag_p50_us),
        send_lag_p99_us: mid(|p| p.send_lag_p99_us),
        p50_vs_light_pct: against(&light, |p| p.p50_us),
        p99_vs_light_pct: against(&light, |p| p.p99_us),
        connector_p99_vs_light_pct: against(&light, |p| p.connector_p99_us),
        light_from: lights.iter().flatten().map(|(_, from)| *from).next(),
        p50_vs_single_pct: against(&single, |p| p.p50_us),
        p99_vs_single_pct: against(&single, |p| p.p99_us),
        connector_p99_vs_single_pct: against(&single, |p| p.connector_p99_us),
        p50_vs_at_bound_pct: against(at_bound, |p| p.p50_us),
        p99_vs_at_bound_pct: against(at_bound, |p| p.p99_us),
        connector_p99_vs_at_bound_pct: against(at_bound, |p| p.connector_p99_us),
        engine_server_p50_vs_at_bound_pct: against(at_bound, |p| p.engine_server_p50_us),
        engine_server_p99_vs_at_bound_pct: against(at_bound, |p| p.engine_server_p99_us),
        outside_server_p50_vs_at_bound_pct: against(at_bound, |p| p.outside_server_p50_us),
        outside_server_p99_vs_at_bound_pct: against(at_bound, |p| p.outside_server_p99_us),
        send_lag_p50_vs_at_bound_pct: against(at_bound, |p| p.send_lag_p50_us),
        send_lag_p99_vs_at_bound_pct: against(at_bound, |p| p.send_lag_p99_us),
        time_per_round: if matches!(runs[0].kind, RunKind::AtBound | RunKind::OverBound)
            && runs.iter().any(|r| {
                r.steps[k].engine_server_p99_us.is_some() || r.steps[k].send_lag_p99_us.is_some()
            }) {
            runs.iter()
                .map(|r| RoundTime::of(r.round, &r.steps[k]))
                .collect()
        } else {
            Vec::new()
        },
        errors: runs.iter().map(|r| r.steps[k].errors).sum(),
        shed: runs.iter().map(|r| r.steps[k].shed).sum(),
        refused: runs.iter().map(|r| r.steps[k].refused).sum(),
        load_generator_errors: runs.iter().map(|r| r.steps[k].load_generator_errors).sum(),
        rss_per_session_bytes: median(&rss).map(round1),
        auth_p50_us: mid(|p| p.auth_p50_us),
        auth_p99_us: mid(|p| p.auth_p99_us),
        tier1_hit_pct: mid(|p| p.tier1_hit_pct),
        jwt_claims_must_miss_p50_us: mid(|p| p.jwt_claims_must_miss_p50_us),
        jwt_claims_may_hit_p50_us: mid(|p| p.jwt_claims_may_hit_p50_us),
        ideal_tier1_hit_pct: mid(|p| p.ideal_tier1_hit_pct),
        ideal_verified_token_hit_pct: mid(|p| p.ideal_verified_token_hit_pct),
        token_cache: crate::cache_stats::StepTokenCache::median_of(
            runs.iter().filter_map(|r| r.steps[k].token_cache.as_ref()),
        ),
        rounds: runs.len(),
        status: Status::NotMeasured,
    };
    level.status = judge(&level);
    level
}

/// spec 02 H2 for one level, against the light step (#168): p50 and p99
/// flat (median ratio and 4 of 5 rounds within 105 %) with no error and
/// nothing shed; otherwise backend-bound when the connector's p99 rose past
/// 105 % of the light step's, or a fail. Not measured when the runs have no
/// light step. The light step itself is at 100 % by definition, so it
/// passes unless it had errors or shed requests. Not measured either when
/// the step was [`short_of_load`] (#184).
pub fn judge(level: &Level) -> Status {
    if level.light_from.is_none() || short_of_load(level) {
        return Status::NotMeasured;
    }
    let flat = |p: Option<&Paired>| within_target(p, level.rounds);
    let clean = level.errors == 0 && level.shed == 0;
    pass_or_why(
        flat(level.p50_vs_light_pct.as_ref()) && flat(level.p99_vs_light_pct.as_ref()) && clean,
        level.connector_p99_vs_light_pct.as_ref(),
    )
}

/// spec 02 H6 for one step over the bound, against the same round's run at
/// exactly the bound (#176): the connected sessions' p99 flat (median ratio
/// within H2's 105 %, and 4 of 5 of the rounds run within it, a round with
/// no run at the bound counting as not within) with no error and nothing
/// shed; otherwise backend-bound when the connector's p99 rose past 105 %
/// of the run at the bound's, or a fail. Not measured when no round has its
/// run at the bound, or when the load generator's send lag rose past 105 %
/// of the run at the bound's ([`send_lag_rose`], #183): then the load
/// generator, not the node, fell behind, and a step is backend-bound only
/// when the connector's p99 rose and the send lag did not. Requests refused
/// at the bound are neither errors nor sheds. Not measured either when the
/// step was [`short_of_load`] (#184).
pub fn judge_at_bound(level: &Level) -> Status {
    let p99 = level.p99_vs_at_bound_pct.as_ref();
    if p99.is_none() || send_lag_rose(level) || short_of_load(level) {
        return Status::NotMeasured;
    }
    pass_or_why(
        within_target(p99, level.rounds) && level.errors == 0 && level.shed == 0,
        level.connector_p99_vs_at_bound_pct.as_ref(),
    )
}

/// The load generator could not open some of the step's connections on its
/// own side (#184), and the engine failed or shed none of the step's
/// requests: the node was not sent the step's load, through no fault of its
/// own, so the step is not measured. An error or a shed of the engine's is
/// judged as ever, whatever load the node was sent.
pub fn short_of_load(level: &Level) -> bool {
    level.load_generator_errors > 0 && level.errors == 0 && level.shed == 0
}

/// spec 02 H6's send-lag rule (#183): the median of the per-round ratios of
/// the load generator's send lag p99 over the bound to the same round's run
/// at the bound is past 105 %. `false` when the report has no send lag
/// (made before #181): the rule cannot apply.
pub fn send_lag_rose(level: &Level) -> bool {
    level
        .send_lag_p99_vs_at_bound_pct
        .as_ref()
        .is_some_and(|lag| lag.median > FLAT_PCT)
}

/// spec 02 "Paired": the median of the per-round ratios at most 105 %, and
/// 4 of 5 of the `rounds` run at or under it.
fn within_target(ratio: Option<&Paired>, rounds: usize) -> bool {
    ratio.is_some_and(|p| p.median <= FLAT_PCT && p.within >= rounds_needed(rounds))
}

/// A step's status: pass when it held, else backend-bound when the
/// connector's p99 rose past 105 % of its baseline's (spec 02), else fail.
fn pass_or_why(held: bool, connector: Option<&Paired>) -> Status {
    if held {
        Status::Pass
    } else if connector.is_some_and(|c| c.median > FLAT_PCT) {
        Status::BackendBound
    } else {
        Status::Fail
    }
}

/// spec 02 H2's C_rps: the last level of the unbroken run of passes from
/// the first, and the first level that broke it (both by index).
pub fn capacity(levels: &[Level]) -> (Option<usize>, Option<usize>) {
    let broke = levels.iter().position(|l| l.status != Status::Pass);
    let top = match broke {
        Some(0) => None,
        Some(k) => Some(k - 1),
        None => levels.len().checked_sub(1),
    };
    (top, broke)
}

/// A target's verdict, as the report and the as-built note give it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    pub target: String,
    pub status: Status,
    pub measured: String,
    pub spread: String,
    pub proposed: String,
}

fn verdict(
    target: &str,
    status: Status,
    measured: String,
    spread: String,
    proposed: &str,
) -> Verdict {
    Verdict {
        target: target.into(),
        status,
        measured,
        spread,
        proposed: proposed.into(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Calibration {
    pub concurrency: usize,
    pub throughput_rps: f64,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub errors: u64,
    /// The first few errors, when there were any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_samples: Vec<String>,
    /// The node's stated rate: the throughput, to 10 req/s.
    pub stated_rps: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetSettings {
    pub rounds: usize,
    pub sessions: u64,
    pub steps: Vec<u32>,
    pub step_seconds: u64,
    pub single_sessions: u64,
    pub single_rate: f64,
    pub single_seconds: u64,
    pub h6_sessions: u64,
    pub stages_one_in: u64,
    pub single_stages_one_in: u64,
    pub connection_bound: u64,
    pub flat_pct: f64,
    /// The light step the levels were judged against ([`LIGHT_PCT`]); 0 in
    /// a report judged against the single-user pass (before #168) and not
    /// judged again since.
    #[serde(default)]
    pub light_pct: u32,
    /// `--overload-at`: only the overload rounds were run, at this C_rps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overload_at: Option<f64>,
    /// `--over-bound-at`: only H6 was run, at this rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_bound_at: Option<f64>,
    /// `--memory-at`: only H3 was run, at this rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_at: Option<f64>,
    /// Each run over the bound was planned with a run at exactly the bound,
    /// which H6 is judged against (#176). False in reports made before,
    /// whose H6 is judged against the 10 % step as then.
    #[serde(default)]
    pub h6_at_bound: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Levels {
    pub one_node: Vec<Level>,
    pub one_node_http2: Vec<Level>,
    pub two_nodes: Vec<Level>,
    pub overload: Vec<Level>,
    pub over_bound: Vec<Level>,
    /// The runs at exactly the bound, H6's baseline (#176); empty in
    /// reports made before it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub at_bound: Vec<Level>,
}

impl Levels {
    /// Each kind of level with its name, in the report's order.
    pub fn named(&self) -> [(&'static str, &[Level]); 6] {
        [
            ("one node", self.one_node.as_slice()),
            ("one node, HTTP/2", self.one_node_http2.as_slice()),
            ("two nodes", self.two_nodes.as_slice()),
            ("overload", self.overload.as_slice()),
            ("at the bound", self.at_bound.as_slice()),
            ("over the bound", self.over_bound.as_slice()),
        ]
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FleetReport {
    pub harness: String,
    pub workload: WorkloadInfo,
    pub stamp: Stamp,
    pub machine: Machine,
    /// `MemTotal` of `/proc/meminfo`.
    pub memory_total_bytes: Option<u64>,
    pub started_at: String,
    pub finished_at: String,
    pub elapsed_s: f64,
    pub layout: Layout,
    pub connector: String,
    pub database: String,
    pub settings: FleetSettings,
    pub calibration: Option<Calibration>,
    /// Every pass, in the order run.
    pub runs: Vec<RunRecord>,
    pub levels: Levels,
    /// H3 with the verified-token cache full, per HTTP version.
    #[serde(default)]
    pub token_cache_full: Vec<TokenCacheDelta>,
    /// spec 02's H1 to H6.
    pub targets: Vec<Verdict>,
    /// Runs that could not be made, and runs the load generator could not
    /// open all its connections for (#184): never a target's failure.
    pub infrastructure_failures: Vec<String>,
    /// The TIME_WAIT cap the run was made with (#184). `None` in reports
    /// made before, whose runs set it by hand or not at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_wait: Option<crate::time_wait::TimeWaitCap>,
    /// Runs made, but with errors the verdicts must allow for (a
    /// single-user pass with errors, sessions that could not connect), and
    /// what the verdicts left out because of them. A note names what
    /// happened, not whose fault it was: the error samples tell.
    #[serde(default)]
    pub run_notes: Vec<String>,
    /// What the engine failed to do outside every target (a calibration
    /// that served nothing). Not infrastructure: the run fails on it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_failures: Vec<String>,
}

/// The arguments of one child `run --open-loop` against `urls` (the first
/// node, then the others), tracing one request in `one_in`.
fn open_loop_args(urls: &[String], one_in: u64, overrides: &Overrides) -> Vec<String> {
    let mut args = vec![
        "--open-loop".to_string(),
        "--url".into(),
        urls[0].clone(),
        "--stages-one-in".into(),
        one_in.to_string(),
    ];
    let mut overrides = overrides.clone();
    overrides.node_urls = urls[1..].to_vec();
    args.extend(overrides.to_args());
    // `to_args` leaves the pid out: a profile's own run starts its engine.
    if let Some(pid) = overrides.engine_pid {
        args.extend(["--engine-pid".into(), pid.to_string()]);
    }
    args
}

/// One pass of the load test: what it measures, and with what load.
#[derive(Debug, Clone)]
struct Pass {
    kind: RunKind,
    /// From 1; 0 for a pass made once.
    round: usize,
    http: Http,
    nodes: usize,
    sessions: u64,
    /// The loaded run's 100 %, in requests per second.
    rate: f64,
    steps: Vec<u32>,
    /// A single-user pass first, for the ratios.
    single: bool,
    fill_token_cache: bool,
}

impl Pass {
    /// How the report's notes and the log name it.
    fn describe(&self) -> String {
        format!("{:?} round {} ({:?})", self.kind, self.round, self.http)
    }
}

/// The passes of `--memory-at`: per round, one node over HTTP/1.1, then one
/// over HTTP/2, each with `sessions` at `steps` of `rate` and no
/// single-user pass (the steps are judged against the light step).
fn memory_passes(rounds: usize, rate: f64, sessions: u64, steps: &[u32]) -> Vec<Pass> {
    (1..=rounds)
        .flat_map(|round| {
            [
                (RunKind::OneNode, Http::Http1),
                (RunKind::OneNodeHttp2, Http::Http2),
            ]
            .map(|(kind, http)| Pass {
                kind,
                round,
                http,
                nodes: 1,
                sessions,
                rate,
                steps: steps.to_vec(),
                single: false,
                fill_token_cache: false,
            })
        })
        .collect()
}

/// The passes of `--over-bound-at` (H6, #176): per round, one node at
/// exactly the connection bound and one with `h6_sessions` sessions (10 %
/// over it), each with `steps` and no single-user pass. The run at the bound
/// sends at [`at_bound_rate`], so each session sends at the same rate in
/// both. The run at the bound goes first in odd rounds and second in even
/// ones, so neither is always the first to meet the backend.
fn bound_passes(rounds: usize, rate: f64, h6_sessions: u64, steps: &[u32]) -> Vec<Pass> {
    (1..=rounds)
        .flat_map(|round| {
            let at_bound = at_bound_pass(round, rate, h6_sessions, steps);
            let over_bound = Pass {
                kind: RunKind::OverBound,
                sessions: h6_sessions,
                rate,
                ..at_bound.clone()
            };
            if round % 2 == 1 {
                [at_bound, over_bound]
            } else {
                [over_bound, at_bound]
            }
        })
        .collect()
}

/// The run at exactly the bound of `round` (0 for a run made once), paired
/// with a run over it at `rate` with `h6_sessions` sessions: one node,
/// HTTP/1.1, [`CONNECTION_BOUND`] sessions at [`at_bound_rate`], `steps`,
/// no single-user pass.
fn at_bound_pass(round: usize, rate: f64, h6_sessions: u64, steps: &[u32]) -> Pass {
    Pass {
        kind: RunKind::AtBound,
        round,
        http: Http::Http1,
        nodes: 1,
        sessions: CONNECTION_BOUND,
        rate: at_bound_rate(rate, h6_sessions),
        steps: steps.to_vec(),
        single: false,
        fill_token_cache: false,
    }
}

/// The rate of the run at the bound paired with a run over it at `rate`
/// with `h6_sessions` sessions: `rate`'s share of the bound's sessions, to
/// 0.1 req/s. Each session then sends at the same rate in both, so the run
/// at the bound is the run over it with no extra sessions (spec 02 H6): its
/// connected sessions offer what the run over the bound's connected ones
/// do, without the refused sessions' requests.
pub fn at_bound_rate(rate: f64, h6_sessions: u64) -> f64 {
    round1(rate * CONNECTION_BOUND as f64 / h6_sessions.max(1) as f64)
}

/// Child runs a load test makes without a single retry: the calibration;
/// per round a single-user pass and a loaded run for each of three passes,
/// and for the overload pass; H6's pair, its run at the bound and the run of
/// its refused sessions (#183); the two full-cache runs.
fn planned_runs(rounds: usize) -> u64 {
    1 + 8 * rounds as u64 + 4 + 2
}

/// Starts engines and child runs, and keeps what they report.
struct Fleet<'a> {
    args: &'a FleetArgs,
    root: PathBuf,
    workload_file: PathBuf,
    logs: PathBuf,
    exe: PathBuf,
    bin_dir: PathBuf,
    metadata: PathBuf,
    engine: Engine,
    layout: Layout,
    running: Running,
    /// The next child's run index: each draws fresh values of its own.
    run_index: u64,
    /// Run indexes left for single-user passes run again: each run needs its
    /// own, and there are [`crate::draw::MAX_RUNS`].
    spare_runs: u64,
}

impl Fleet<'_> {
    /// The URL of node `k`.
    fn url(&self, k: usize) -> String {
        format!("http://localhost:{}", self.engine.port + k as u16)
    }

    /// Starts `count` nodes, each afresh on its own core; their names. On a
    /// failure, stops those it started, so no engine outlives its pass.
    fn start_nodes(&mut self, count: usize) -> anyhow::Result<Vec<String>> {
        let mut names = Vec::new();
        for k in 0..count {
            let name = format!("node-{k}");
            let mut engine = self.engine.clone();
            engine.port += k as u16;
            crate::say(&format!("starting {name} on cpu {}", self.layout.nodes[k]));
            let started = self.running.start_engine(
                &name,
                &engine,
                &self.metadata,
                &self.bin_dir,
                &self.layout.nodes[k],
            );
            // A start that failed may have spawned the process all the same.
            names.push(name);
            if let Err(error) = started {
                self.stop(&names);
                return Err(error);
            }
        }
        Ok(names)
    }

    fn stop(&mut self, names: &[String]) {
        for name in names {
            self.running.stop(name);
        }
    }

    /// Runs one child `latency-harness run` with `args` on the load
    /// generator's cores, its report written to `<name>.json` among the
    /// logs.
    fn child(&mut self, name: &str, args: &[String]) -> anyhow::Result<Report> {
        let cores = self.layout.harness.clone();
        let (mut client, out) = self.command(name, args, &cores)?;
        let status = client.status().context("could not start the client")?;
        report_of(name, &out, status)
    }

    /// The command of one child `latency-harness run` with `args`, pinned to
    /// `cores`, and where it writes its report; it takes the next run index.
    fn command(
        &mut self,
        name: &str,
        args: &[String],
        cores: &str,
    ) -> anyhow::Result<(std::process::Command, PathBuf)> {
        ensure!(
            self.run_index < crate::draw::MAX_RUNS,
            "more than {} runs would repeat fresh values",
            crate::draw::MAX_RUNS
        );
        let out = self.logs.join(format!("{name}.json"));
        let _ = std::fs::remove_file(&out);
        let mut client = pinned(cores, &self.exe);
        client
            .arg("run")
            .arg("--workload")
            .arg(&self.workload_file)
            .args(["--quiet", "--run-index"])
            .arg(self.run_index.to_string())
            .arg("--out")
            .arg(&out)
            .args(args)
            .current_dir(&self.root);
        self.run_index += 1;
        crate::say(&format!("{name} (cpus {cores}): {}", args.join(" ")));
        Ok((client, out))
    }

    /// Starts the run of `pass`'s refused sessions (`apart`, #183) in the
    /// background, following the run that leads with `sync`; the child and
    /// where it writes its report.
    fn start_refused(
        &mut self,
        name: &str,
        pass: &Pass,
        apart: &RefusedApart,
        url: &str,
        sync: &Path,
    ) -> anyhow::Result<(std::process::Child, PathBuf)> {
        let _ = std::fs::remove_dir_all(sync);
        std::fs::create_dir_all(sync)
            .with_context(|| format!("could not create {}", sync.display()))?;
        let args = refused_args(apart, pass, self.args.step_seconds, url, sync);
        let (mut client, out) = self.command(name, &args, &apart.cores)?;
        let child = client
            .spawn()
            .context("could not start the refused sessions' client")?;
        Ok((child, out))
    }
}

/// The arguments of the run of `pass`'s refused sessions (`apart`, #183)
/// against `url`, following the run that leads with `sync`: its own
/// sessions from `first_session`, its share of the rate, the same steps,
/// its own source address, no stages (only the connected sessions' run
/// receives traces), no role check and no idle wait.
fn refused_args(
    apart: &RefusedApart,
    pass: &Pass,
    step_seconds: u64,
    url: &str,
    sync: &Path,
) -> Vec<String> {
    let mut args = vec!["--open-loop".to_string(), "--url".into(), url.into()];
    args.extend(
        Overrides {
            sessions: Some(apart.sessions),
            rate: Some(apart.stated_rps),
            steps: pass.steps.clone(),
            step_seconds: Some(step_seconds),
            http: Some(pass.http),
            idle_seconds: Some(0),
            source_addresses: vec![apart.source_address],
            skip_role_check: true,
            first_session: apart.first_session,
            follow: Some(sync.to_path_buf()),
            ..Overrides::default()
        }
        .to_args(),
    );
    args
}

/// How long the refused sessions' run may outlast the run it follows: its
/// steps end with that run's, and it waits for no traces.
const REFUSED_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

/// Waits for the refused sessions' run `child` (#183), named `name`, and
/// reads its report from `out`; stops it first when the run it follows
/// failed (`led` false), and after [`REFUSED_GRACE`] if it has not ended.
fn finish_refused(
    name: &str,
    child: &mut std::process::Child,
    out: &Path,
    led: bool,
) -> anyhow::Result<Report> {
    if !led {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("{name}: stopped, as the run of the connected sessions failed");
    }
    let deadline = Instant::now() + REFUSED_GRACE;
    let status = loop {
        if let Some(status) = child.try_wait().context("could not wait for the client")? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "{name}: still running {} s after the run of the connected sessions ended",
                REFUSED_GRACE.as_secs()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    report_of(name, out, status)
}

/// The report a child run named `name` wrote to `out`, after it exited with
/// `status`. A run with errors exits 1 but still writes its report.
fn report_of(name: &str, out: &Path, status: std::process::ExitStatus) -> anyhow::Result<Report> {
    ensure!(
        status.success() || out.is_file(),
        "{name}: the client failed ({status})"
    );
    let text = std::fs::read_to_string(out)
        .with_context(|| format!("could not read {}", out.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not a report", out.display()))
}

impl Fleet<'_> {
    /// The closed loop at the calibration concurrency on one node. An
    /// engine that served nothing is reported, not an error: it is the
    /// engine's failure, not the infrastructure's.
    fn calibrate(&mut self) -> anyhow::Result<Calibration> {
        let nodes = self.start_nodes(1)?;
        let concurrency = self.args.calibrate_concurrency;
        let url = self.url(0);
        let result = self.child(
            "calibrate",
            &[
                "--url".into(),
                url,
                "--concurrency".into(),
                concurrency.to_string(),
            ],
        );
        self.stop(&nodes);
        let report = result?;
        let run = report
            .profiles
            .first()
            .and_then(|p| p.runs.first())
            .context("the calibration run reported no run")?;
        Ok(Calibration {
            concurrency,
            throughput_rps: run.throughput_rps,
            p50_us: run.latency_us.as_ref().map(|l| l.p50),
            p99_us: run.latency_us.as_ref().map(|l| l.p99),
            errors: run.errors,
            error_samples: run.error_samples.iter().take(3).cloned().collect(),
            stated_rps: (run.throughput_rps / 10.0).round() * 10.0,
        })
    }

    /// One pass: engines started afresh, the single-user pass (when the
    /// pass has one), the loaded run, engines stopped.
    fn pass(&mut self, pass: &Pass) -> anyhow::Result<RunRecord> {
        let names = self.start_nodes(pass.nodes)?;
        let result = self.pass_on(pass, &names);
        self.stop(&names);
        result
    }

    /// The single-user pass of `pass` on `urls`: run again once, after
    /// [`RETRY_AFTER`], when it had errors and a run index is spare. Its
    /// point, whether it was run again, and the files it wrote.
    fn single_user(
        &mut self,
        pass: &Pass,
        label: &str,
        urls: &[String],
    ) -> anyhow::Result<(Option<Point>, bool, Vec<String>)> {
        let args = open_loop_args(
            urls,
            self.args.single_stages_one_in,
            &Overrides {
                sessions: Some(self.args.single_sessions),
                rate: Some(self.args.single_rate),
                steps: vec![100],
                step_seconds: Some(self.args.single_seconds),
                http: Some(pass.http),
                idle_seconds: Some(0),
                skip_role_check: true,
                ..Overrides::default()
            },
        );
        let mut files = Vec::new();
        let mut retried = false;
        loop {
            let name = format!("{label}-single{}", if retried { "-again" } else { "" });
            let report = self.child(&name, &args)?;
            files.push(format!("{name}.json"));
            let point = report
                .open_loop
                .context("the single-user pass reported no open loop")?
                .steps
                .first()
                .map(Point::of);
            if retried || point.as_ref().is_some_and(|p| p.errors == 0) || self.spare_runs == 0 {
                return Ok((point, retried, files));
            }
            // The backend can still be working off the requests a collapsed
            // run left behind (#135's first run: a pass right after one had
            // every request fail with "internal error").
            crate::say(&format!(
                "{label}: the single-user pass had errors; again in {} s",
                RETRY_AFTER.as_secs()
            ));
            std::thread::sleep(RETRY_AFTER);
            self.spare_runs -= 1;
            retried = true;
        }
    }

    fn pass_on(&mut self, pass: &Pass, names: &[String]) -> anyhow::Result<RunRecord> {
        let urls: Vec<String> = (0..names.len()).map(|k| self.url(k)).collect();
        let label = format!(
            "{}-r{}",
            serde_json::to_value(pass.kind)?.as_str().unwrap_or("run"),
            pass.round
        );
        let (single_user, single_user_retried, mut files) = if pass.single {
            self.single_user(pass, &label, &urls)?
        } else {
            (None, false, Vec::new())
        };
        let name = format!("{label}-loaded");
        // Over the bound, the refused sessions are sent by a run of their own
        // on the second node's core (#183), which follows this one.
        let apart = refused_apart(
            pass.kind,
            names.len(),
            pass.sessions,
            pass.rate,
            &self.layout.nodes[1],
            crate::memory::addresses_needed(CONNECTION_BOUND, crate::memory::local_ports()),
        );
        let sync = self.logs.join(format!("{label}-sync"));
        let (sessions, rate) = apart.as_ref().map_or((pass.sessions, pass.rate), |a| {
            (a.connected_sessions, a.connected_rps)
        });
        let args = open_loop_args(
            &urls,
            self.args.stages_one_in,
            &Overrides {
                sessions: Some(sessions),
                rate: Some(rate),
                steps: pass.steps.clone(),
                step_seconds: Some(self.args.step_seconds),
                http: Some(pass.http),
                engine_pid: self.running.pid(&names[0]),
                fill_token_cache: pass.fill_token_cache,
                lead: apart.as_ref().map(|_| sync.clone()),
                ..Overrides::default()
            },
        );
        let refused_name = format!("{label}-refused");
        let follower = apart
            .as_ref()
            .map(|a| self.start_refused(&refused_name, pass, a, &urls[0], &sync))
            .transpose()?;
        let report = self.child(&name, &args);
        let refused = follower.map(|(mut child, out)| {
            finish_refused(&refused_name, &mut child, &out, report.is_ok())
        });
        // The connected sessions' failure first: the refused ones' run is
        // only stopped for it.
        let report = report?;
        let refused = refused.transpose()?;
        files.push(format!("{name}.json"));
        let open = report
            .open_loop
            .context("the loaded run reported no open loop")?;
        let record = RunRecord {
            kind: pass.kind,
            round: pass.round,
            http: pass.http,
            nodes: names.len(),
            sessions: open.sessions,
            stated_rps: open.stated_rps,
            single_user,
            single_user_retried,
            connected: open.connect.connected,
            connect_errors: open.connect.errors,
            connect_error_samples: open.connect.error_samples.iter().take(3).cloned().collect(),
            load_generator: open.load_generator(),
            connect_shed: open.connect.shed,
            connect_refused: open.connect.refused,
            connect_s: open.connect.elapsed_s,
            role_check_failures: open
                .role_check
                .as_ref()
                .map_or(0, |c| (c.identical_pairs.len() + c.errors.len()) as u64),
            memory: open.memory,
            token_cache_fill: open.token_cache_fill,
            steps: open.steps.iter().map(Point::of).collect(),
            files,
            refused_apart: None,
        };
        match (apart, refused) {
            (Some(apart), Some(refused)) => with_refused_apart(
                record,
                apart,
                refused
                    .open_loop
                    .as_ref()
                    .context("the refused sessions' run reported no open loop")?,
                format!("{refused_name}.json"),
            ),
            _ => Ok(record),
        }
    }
}

/// Runs the whole load test and writes its report to `args.out`.
pub fn fleet(args: &FleetArgs) -> anyhow::Result<FleetReport> {
    ensure!(args.rounds > 0, "--rounds must be at least 1");
    ensure!(
        planned_runs(args.rounds) <= crate::draw::MAX_RUNS,
        "{} rounds need {} runs; each draws fresh values of its own and there are {}",
        args.rounds,
        planned_runs(args.rounds),
        crate::draw::MAX_RUNS
    );
    let begun = Instant::now();
    let started_at = crate::now();
    let root = std::path::absolute(&args.root)?;
    let workload_file = std::path::absolute(&args.workload)?;
    let out = std::path::absolute(&args.out)?;
    let workload = Workload::read_in(&workload_file, &root)?;
    let open_loop = workload
        .open_loop
        .as_ref()
        .with_context(|| format!("workload {} has no open_loop", workload.name))?;
    ensure!(
        workload.jwt.is_some(),
        "the open loop needs the workload's jwt"
    );
    let stack = workload
        .stack
        .as_ref()
        .with_context(|| format!("workload {} has no stack", workload.name))?;
    // Before anything starts: without the cap, one pass's ports are still in
    // TIME_WAIT at the next, whose sessions then fail to bind (#184).
    let time_wait = crate::time_wait::ensure_capped()?;
    let machine = Machine::detect();
    let layout = layout(machine.cpus)?;
    let steps = match (args.steps.is_empty(), args.memory_at) {
        (false, _) => args.steps.clone(),
        (true, Some(_)) => MEMORY_STEPS.to_vec(),
        (true, None) => default_steps(),
    };
    let sessions = args.sessions.unwrap_or(open_loop.sessions);
    let h6_sessions = args
        .h6_sessions
        .unwrap_or((CONNECTION_BOUND * 11).div_ceil(10));
    let settings = FleetSettings {
        rounds: args.rounds,
        sessions,
        steps: steps.clone(),
        step_seconds: args.step_seconds,
        single_sessions: args.single_sessions,
        single_rate: args.single_rate,
        single_seconds: args.single_seconds,
        h6_sessions,
        stages_one_in: args.stages_one_in,
        single_stages_one_in: args.single_stages_one_in,
        connection_bound: CONNECTION_BOUND,
        flat_pct: FLAT_PCT,
        light_pct: LIGHT_PCT,
        overload_at: args.overload_at,
        over_bound_at: args.over_bound_at,
        memory_at: args.memory_at,
        h6_at_bound: true,
    };

    let stem = out
        .file_stem()
        .map_or_else(|| "fleet".into(), |s| s.to_string_lossy().into_owned());
    let logs = out.with_file_name(format!("{stem}-logs"));
    std::fs::create_dir_all(&logs)
        .with_context(|| format!("could not create {}", logs.display()))?;
    let mut inputs = Vec::new();
    for path in &stack.engine.metadata {
        let text = std::fs::read_to_string(root.join(path))
            .with_context(|| format!("could not read {}", path.display()))?;
        inputs.push(serde_json::from_str(&text)?);
    }
    if let Some(synthetic) = &stack.engine.synthetic {
        inputs.push(synthetic.generate()?);
    }
    let metadata = logs.join("metadata.json");
    std::fs::write(
        &metadata,
        serde_json::to_vec_pretty(&crate::metadata::compose(&inputs)?)?,
    )?;

    let mut running = Running::new(&root, &logs);
    if let Some(compose) = &stack.compose {
        crate::say(&format!(
            "starting {} on cpus {}",
            compose.services.join(", "),
            layout.backend
        ));
        running.compose_up(compose, &layout.backend)?;
    }
    for process in &stack.processes {
        running.start_process(
            process,
            &std::path::absolute(&args.bin_dir)?,
            &layout.backend,
        )?;
    }
    let mut fleet = Fleet {
        args,
        root: root.clone(),
        workload_file: workload_file.clone(),
        logs,
        exe: std::env::current_exe()?,
        bin_dir: std::path::absolute(&args.bin_dir)?,
        metadata,
        engine: stack.engine.clone(),
        layout: layout.clone(),
        running,
        run_index: 0,
        spare_runs: crate::draw::MAX_RUNS - planned_runs(args.rounds),
    };

    let mut runs: Vec<RunRecord> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut engine_failures: Vec<String> = Vec::new();
    // `--overload-at`, `--over-bound-at` and `--memory-at` run their rounds
    // alone, with no calibration.
    let calibrated =
        if args.overload_at.is_some() || args.over_bound_at.is_some() || args.memory_at.is_some() {
            None
        } else {
            crate::say("calibrating one node");
            Some(fleet.calibrate())
        };
    let calibration = match calibrated {
        None => None,
        Some(Ok(c)) if c.stated_rps > 0.0 => Some(c),
        Some(Ok(c)) => {
            engine_failures.push(format!(
                "calibration: the engine served nothing: {} errors{}",
                c.errors,
                c.error_samples
                    .first()
                    .map_or_else(String::new, |e| format!(" (first: {e})"))
            ));
            None
        }
        Some(Err(error)) => {
            crate::say(&format!("infrastructure failure: calibration: {error:#}"));
            failures.push(format!("calibration: {error:#}"));
            None
        }
    };
    let mut run = |fleet: &mut Fleet, pass: Pass, runs: &mut Vec<RunRecord>| {
        let result = fleet.pass(&pass);
        keep(result, &pass.describe(), runs, &mut failures);
    };
    let at = |kind, round, http, nodes, rate, steps: &[u32]| Pass {
        kind,
        round,
        http,
        nodes,
        sessions,
        rate,
        steps: steps.to_vec(),
        single: true,
        fill_token_cache: false,
    };
    let overload = &[100, 150, 200, 50];
    if let Some(base) = args.overload_at {
        crate::say(&format!("overload only, at {base} req/s"));
        for round in 1..=args.rounds {
            run(
                &mut fleet,
                at(RunKind::Overload, round, Http::Http1, 1, base, overload),
                &mut runs,
            );
        }
    }
    if let Some(rate) = args.over_bound_at {
        crate::say(&format!(
            "over the bound only: per round, {h6_sessions} sessions at {rate} req/s and \
             {CONNECTION_BOUND} at {} req/s",
            at_bound_rate(rate, h6_sessions)
        ));
        for pass in bound_passes(args.rounds, rate, h6_sessions, &[LIGHT_PCT, 100]) {
            run(&mut fleet, pass, &mut runs);
        }
    }
    if let Some(rate) = args.memory_at {
        crate::say(&format!(
            "memory per session only, {sessions} sessions at {rate} req/s, steps {steps:?} %"
        ));
        for pass in memory_passes(args.rounds, rate, sessions, &steps) {
            run(&mut fleet, pass, &mut runs);
        }
    }
    if let Some(calibration) = &calibration {
        let rate = calibration.stated_rps;
        crate::say(&format!("stated rate of one node: {rate} req/s"));
        for round in 1..=args.rounds {
            let passes = [
                at(RunKind::OneNode, round, Http::Http1, 1, rate, &steps),
                at(
                    RunKind::OneNodeHttp2,
                    round,
                    Http::Http2,
                    1,
                    rate,
                    &[50, 100],
                ),
                at(RunKind::TwoNodes, round, Http::Http1, 2, rate * 2.0, &steps),
            ];
            for pass in passes {
                run(&mut fleet, pass, &mut runs);
            }
        }
        let one_node = levels(&of_kind(&runs, RunKind::OneNode), &runs);
        let base = capacity_rps(&one_node).unwrap_or(rate * f64::from(steps[0]) / 100.0);
        crate::say(&format!("overload and the bound at {base} req/s"));
        for round in 1..=args.rounds {
            run(
                &mut fleet,
                at(RunKind::Overload, round, Http::Http1, 1, base, overload),
                &mut runs,
            );
        }
        run(
            &mut fleet,
            at_bound_pass(0, base, h6_sessions, &[100]),
            &mut runs,
        );
        let over_bound = Pass {
            sessions: h6_sessions,
            ..at(RunKind::OverBound, 0, Http::Http1, 1, base, &[100])
        };
        run(&mut fleet, over_bound, &mut runs);
        for http in [Http::Http1, Http::Http2] {
            let full = Pass {
                single: false,
                fill_token_cache: true,
                ..at(RunKind::TokenCacheFull, 0, http, 1, rate, &[10])
            };
            run(&mut fleet, full, &mut runs);
        }
    }
    drop(fleet);

    let mut report = FleetReport {
        harness: crate::HARNESS.into(),
        workload: WorkloadInfo::new(
            &workload,
            &workload_file
                .strip_prefix(&root)
                .unwrap_or(&workload_file)
                .display()
                .to_string(),
        ),
        stamp: Stamp::detect(),
        machine,
        memory_total_bytes: memory_total(),
        started_at,
        finished_at: crate::now(),
        elapsed_s: round1(begun.elapsed().as_secs_f64()),
        layout,
        connector: CONNECTOR.into(),
        database: DATABASE.into(),
        settings,
        calibration,
        runs,
        levels: Levels::default(),
        token_cache_full: Vec::new(),
        targets: Vec::new(),
        infrastructure_failures: failures,
        time_wait: Some(time_wait),
        run_notes: Vec::new(),
        engine_failures,
    };
    judge_runs(&mut report);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        &out,
        format!("{}\n", serde_json::to_string_pretty(&report)?),
    )
    .with_context(|| format!("could not write {}", out.display()))?;
    ensure!(
        report.infrastructure_failures.is_empty(),
        "{} infrastructure failure(s) (runs not made, or made short of the load generator's own \
         connections; never a target's): {}; the report is {}",
        report.infrastructure_failures.len(),
        report.infrastructure_failures.join("; "),
        out.display()
    );
    ensure!(
        report.engine_failures.is_empty(),
        "the engine failed outside the targets: {}; the report is {}",
        report.engine_failures.join("; "),
        out.display()
    );
    Ok(report)
}

/// Keeps a pass that was made; lists one that could not be as an
/// infrastructure failure, and one the load generator could not open all
/// its connections for as one too, kept with its figures (#184).
fn keep(
    result: anyhow::Result<RunRecord>,
    what: &str,
    runs: &mut Vec<RunRecord>,
    failures: &mut Vec<String>,
) {
    match result {
        Ok(record) => {
            if let Some(failure) = load_generator_failure(&record) {
                crate::say(&format!("infrastructure failure: {what}: {failure}"));
                failures.push(format!("{what}: {failure}"));
            }
            runs.push(record);
        }
        Err(error) => {
            crate::say(&format!("infrastructure failure: {what}: {error:#}"));
            failures.push(format!("{what}: {error:#}"));
        }
    }
}

/// Derives everything the report judges from its runs and settings: the
/// levels, H3 with the token cache full, the targets and the notes.
pub fn judge_runs(report: &mut FleetReport) {
    let runs = &report.runs;
    let of = |kind: RunKind| levels(&of_kind(runs, kind), runs);
    // H6 against the runs at the bound (#176) when they were planned, even
    // if none was made; a report made before them, against the 10 % step.
    let at_bound_planned =
        report.settings.h6_at_bound || runs.iter().any(|r| r.kind == RunKind::AtBound);
    report.levels = Levels {
        one_node: of(RunKind::OneNode),
        one_node_http2: of(RunKind::OneNodeHttp2),
        two_nodes: of(RunKind::TwoNodes),
        overload: of(RunKind::Overload),
        over_bound: levels_judged(&of_kind(runs, RunKind::OverBound), runs, at_bound_planned),
        at_bound: of(RunKind::AtBound),
    };
    report.settings.light_pct = LIGHT_PCT;
    report.token_cache_full = [Http::Http1, Http::Http2]
        .into_iter()
        .filter_map(|http| token_cache_full(runs, http))
        .collect();
    report.targets = targets(
        runs,
        &report.levels,
        report.settings.sessions,
        report.settings.h6_sessions,
        at_bound_planned,
    );
    report.run_notes = run_notes(runs);
}

/// Reads a `fleet` report, judges it again from its runs ([`judge_runs`]),
/// says each step's and target's verdict before and after
/// ([`verdict_changes`]) and writes it to `out` (back to `path` when
/// `None`). The measured figures are the runs' and do not change.
pub fn rejudge(path: &Path, out: Option<&Path>) -> anyhow::Result<FleetReport> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let mut report: FleetReport = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a fleet report", path.display()))?;
    let (old_levels, old_targets) = (report.levels.clone(), report.targets.clone());
    judge_runs(&mut report);
    for line in verdict_changes(&old_levels, &old_targets, &report.levels, &report.targets) {
        crate::say(&format!("rejudge: {line}"));
    }
    let out = out.unwrap_or(path);
    std::fs::write(out, format!("{}\n", serde_json::to_string_pretty(&report)?))
        .with_context(|| format!("could not write {}", out.display()))?;
    Ok(report)
}

/// Each level's and target's verdict in `old` and in `new`, one line each,
/// in the report's order, `same` or `changed` at the end.
pub fn verdict_changes(
    old: &Levels,
    old_targets: &[Verdict],
    new: &Levels,
    new_targets: &[Verdict],
) -> Vec<String> {
    let line = |what: String, before: Option<Status>, after: Status| {
        let before = before.map_or_else(|| "none".into(), |s| format!("{s:?}"));
        let after = format!("{after:?}");
        let mark = if before == after { "same" } else { "changed" };
        format!("{what}: {before} -> {after} ({mark})")
    };
    let mut out = Vec::new();
    for ((name, before), (_, after)) in old.named().into_iter().zip(new.named()) {
        for (k, l) in after.iter().enumerate() {
            let was = before.get(k).map(|b| b.status);
            out.push(line(format!("{name} {} %", l.percent), was, l.status));
        }
    }
    // H3 is judged twice, once per HTTP version: pair targets by position
    // among those of the same name.
    for (k, v) in new_targets.iter().enumerate() {
        let nth = new_targets[..k]
            .iter()
            .filter(|t| t.target == v.target)
            .count();
        let was = old_targets
            .iter()
            .filter(|t| t.target == v.target)
            .nth(nth)
            .map(|t| t.status);
        out.push(line(v.target.clone(), was, v.status));
    }
    out
}

/// The infrastructure failure of a run the load generator could not open
/// all its connections for (#184), or `None`. Its sessions never reached
/// the engine, so they are not the engine's failures; over the bound (H6),
/// the slots they left free could be taken by sessions that should have
/// been refused, so the run's counts say nothing of the node either.
pub fn load_generator_failure(run: &RunRecord) -> Option<String> {
    let errors = &run.load_generator;
    (!errors.is_empty()).then(|| {
        format!(
            "the load generator could not open {} connections on its own side{}: its sockets or \
             source ports, not the engine (#184); the steps they were in, and H6 when it is an \
             H6 run, are not measured",
            errors.count,
            errors
                .samples
                .first()
                .map_or_else(String::new, |e| format!(" (first: {e})")),
        )
    })
}

/// What went wrong outside the engine in runs that were made.
pub fn run_notes(runs: &[RunRecord]) -> Vec<String> {
    let first = |samples: &[String]| {
        samples
            .first()
            .map_or_else(String::new, |e| format!(" (first: {e})"))
    };
    let mut notes = Vec::new();
    for r in runs {
        let name = format!("{:?} round {} ({:?})", r.kind, r.round, r.http);
        if let Some(single) = r.single_user.as_ref().filter(|s| s.errors > 0) {
            notes.push(format!(
                "{name}: its single-user pass had {} errors and {} successes{}{}",
                single.errors,
                single.requests,
                first(&single.error_samples),
                if single.p50_us.is_none() {
                    "; the round is left out of every ratio against single-user"
                } else {
                    ""
                },
            ));
        }
        if r.connect_errors > 0 && r.connected < r.sessions {
            notes.push(format!(
                "{name}: {} of {} sessions could not connect{}; its figures are over the {} \
                 that did",
                r.sessions - r.connected,
                r.sessions,
                first(&r.connect_error_samples),
                r.connected,
            ));
        } else if r.connect_errors > 0 {
            notes.push(format!(
                "{name}: {} connection attempts failed{} and were made again; all {} sessions \
                 connected",
                r.connect_errors,
                first(&r.connect_error_samples),
                r.sessions,
            ));
        }
        if let Some(failure) = load_generator_failure(r) {
            notes.push(format!("{name}: infrastructure: {failure}"));
        }
    }
    notes
}

fn of_kind(runs: &[RunRecord], kind: RunKind) -> Vec<&RunRecord> {
    runs.iter().filter(|r| r.kind == kind).collect()
}

/// C_rps of these levels, in requests per second.
fn capacity_rps(levels: &[Level]) -> Option<f64> {
    capacity(levels).0.map(|k| levels[k].offered_rps)
}

/// One round's own C_rps, as a percent of the stated rate: the last step of
/// the unbroken run from the first in which p50 and p99 stayed within 105 %
/// of the round's `light` step, with no error and nothing shed. `None`
/// when the first step broke it; `Err` when the round has no light-step
/// figures to compare with.
fn round_capacity(run: &RunRecord, light: Option<&Point>) -> Result<Option<u32>, ()> {
    let light = light.ok_or(())?;
    let (p50, p99) = light.p50_us.zip(light.p99_us).ok_or(())?;
    let within =
        |loaded: Option<f64>, alone: f64| loaded.is_some_and(|l| l / alone * 100.0 <= FLAT_PCT);
    let mut top = None;
    for p in &run.steps {
        if !(within(p.p50_us, p50) && within(p.p99_us, p99) && p.errors == 0 && p.shed == 0) {
            break;
        }
        top = Some(p.percent);
    }
    Ok(top)
}

/// Each round's own C_rps ([`round_capacity`]), for a verdict's spread,
/// each against its [`light_step`] found among `all`.
fn capacity_spread(runs: &[&RunRecord], all: &[RunRecord]) -> String {
    let rounds: Vec<String> = runs
        .iter()
        .map(|r| {
            let light = light_step(r, all);
            match round_capacity(r, light.as_ref().map(|(p, _)| p)) {
                Ok(Some(percent)) => format!("{percent} %"),
                Ok(None) => "none".into(),
                Err(()) => "no light-step figures".into(),
            }
        })
        .collect();
    if rounds.is_empty() {
        "n/a".into()
    } else {
        format!("C_rps per round: {}", rounds.join(", "))
    }
}

/// `MemTotal` of `/proc/meminfo`, in bytes (Linux).
fn memory_total() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// A figure with its unit, or `n/a`.
fn show(value: Option<f64>, unit: &str) -> String {
    value.map_or_else(|| "n/a".into(), |v| format!("{v}{unit}"))
}

/// A paired ratio's median, in percent, or `n/a`.
fn pct(p: Option<&Paired>) -> String {
    show(p.map(|p| p.median), " %")
}

/// A paired ratio's rounds within the target, as `k of n`, or `n/a`.
fn within(p: Option<&Paired>) -> String {
    p.map_or_else(
        || "n/a".into(),
        |p| format!("{} of {}", p.within, p.per_round.len()),
    )
}

fn spread_of(p: Option<&Paired>) -> String {
    p.map_or_else(
        || "n/a".into(),
        |p| {
            format!(
                "{} % to {} % over {} rounds, {} within",
                p.min,
                p.max,
                p.per_round.len(),
                p.within
            )
        },
    )
}

/// H3 with the verified-token cache filled to its bound before the reading
/// at zero connections, against the default runs of the same HTTP version.
/// The cache is node-wide, so most of what it adds is in that reading, which
/// the per-session figure subtracts: `fixed_per_session_bytes` spreads it
/// over the run's sessions, and `total_per_session_bytes` is the two summed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenCacheDelta {
    pub http: Http,
    pub sessions: u64,
    pub fill: Option<TokenCacheFill>,
    /// Its zero-connections RSS less the default runs' median.
    pub zero_connections_delta_bytes: Option<f64>,
    pub fixed_per_session_bytes: Option<f64>,
    /// The H3 figure of the full-cache run.
    pub per_session_bytes: Option<f64>,
    pub total_per_session_bytes: Option<f64>,
    /// The default runs' median H3 figure.
    pub default_per_session_bytes: Option<f64>,
    /// `total_per_session_bytes` less `default_per_session_bytes`.
    pub delta_per_session_bytes: Option<f64>,
}

/// [`TokenCacheDelta`] for `http`, when its full-cache run was made.
pub fn token_cache_full(runs: &[RunRecord], http: Http) -> Option<TokenCacheDelta> {
    let kind = match http {
        Http::Http1 => RunKind::OneNode,
        Http::Http2 => RunKind::OneNodeHttp2,
    };
    let full = runs
        .iter()
        .find(|r| r.kind == RunKind::TokenCacheFull && r.http == http)?;
    let memory = full.memory.as_ref()?;
    let defaults: Vec<&MemoryReport> = runs
        .iter()
        .filter(|r| r.kind == kind)
        .filter_map(|r| r.memory.as_ref())
        .collect();
    let zero: Vec<f64> = defaults
        .iter()
        .map(|m| m.zero_connections.rss_bytes as f64)
        .collect();
    let per: Vec<f64> = defaults
        .iter()
        .filter_map(|m| m.per_session_bytes)
        .collect();
    let zero_delta = median(&zero).map(|z| round1(memory.zero_connections.rss_bytes as f64 - z));
    let fixed = zero_delta.map(|z| round1(z / memory.sessions.max(1) as f64));
    let total = fixed
        .zip(memory.per_session_bytes)
        .map(|(f, p)| round1(f + p));
    let default = median(&per).map(round1);
    Some(TokenCacheDelta {
        http,
        sessions: memory.sessions,
        fill: full.token_cache_fill.clone(),
        zero_connections_delta_bytes: zero_delta,
        fixed_per_session_bytes: fixed,
        per_session_bytes: memory.per_session_bytes,
        total_per_session_bytes: total,
        default_per_session_bytes: default,
        delta_per_session_bytes: total.zip(default).map(|(t, d)| round1(t - d)),
    })
}

/// The status of a capacity, from the level that ended it.
fn capacity_status(levels: &[Level]) -> Status {
    match capacity(levels) {
        (Some(_), _) => Status::Pass,
        (None, Some(k)) if levels[k].status == Status::BackendBound => Status::BackendBound,
        (None, Some(k)) if levels[k].status == Status::NotMeasured => Status::NotMeasured,
        (None, Some(_)) => Status::Fail,
        (None, None) => Status::NotMeasured,
    }
}

/// Judges H1 to H6 from the runs and their levels; `h6_at_bound` when H6's
/// runs over the bound were planned with runs at the bound (#176).
pub fn targets(
    runs: &[RunRecord],
    levels: &Levels,
    sessions: u64,
    h6_sessions: u64,
    h6_at_bound: bool,
) -> Vec<Verdict> {
    let mut out = Vec::new();
    let one = &levels.one_node;
    let two = &levels.two_nodes;
    let (one_top, one_broke) = capacity(one);
    let c_rps = one_top.map(|k| one[k].offered_rps);
    let (two_top, two_broke) = capacity(two);
    let pair_rps = two_top.map(|k| two[k].offered_rps);
    let broke_text = |levels: &[Level], broke: Option<usize>| {
        broke.map_or_else(String::new, |k| {
            let l = &levels[k];
            format!(
                "; broken at {} % ({} req/s): {:?}, p50 {} and p99 {} of the {LIGHT_PCT} % \
                 step (single-user, for reference: {} and {}), connector p99 {} of the \
                 {LIGHT_PCT} % step, {} errors, {} shed",
                l.percent,
                l.offered_rps,
                l.status,
                pct(l.p50_vs_light_pct.as_ref()),
                pct(l.p99_vs_light_pct.as_ref()),
                pct(l.p50_vs_single_pct.as_ref()),
                pct(l.p99_vs_single_pct.as_ref()),
                pct(l.connector_p99_vs_light_pct.as_ref()),
                l.errors,
                l.shed
            )
        })
    };

    // H5 and H1.
    let scale = c_rps
        .zip(pair_rps)
        .map(|(one, two)| round1(two / one * 100.0) / 100.0);
    // A capacity that ended on a backend-bound step is the backend's, not
    // the engine's: short of a target, that is backend-bound (spec 02).
    let on_backend = |levels: &[Level], broke: Option<usize>| {
        broke.is_some_and(|k| levels[k].status == Status::BackendBound)
    };
    let backend = on_backend(one, one_broke) || on_backend(two, two_broke);
    let h5 = match (scale, capacity_status(two)) {
        (Some(s), _) if s >= SCALE_MIN => Status::Pass,
        (_, Status::BackendBound) => Status::BackendBound,
        (Some(_), _) if backend => Status::BackendBound,
        (Some(_), _) | (None, Status::Fail) => Status::Fail,
        _ => Status::NotMeasured,
    };
    let at_pair = two_top.map(|k| &two[k]);
    let h1_status = match (capacity_status(one), h5) {
        (Status::Pass, Status::Pass) => Status::Pass,
        (_, Status::BackendBound) | (Status::BackendBound, _) => Status::BackendBound,
        (Status::NotMeasured, _) | (_, Status::NotMeasured) => Status::NotMeasured,
        _ => Status::Fail,
    };
    let nodes_needed = runs
        .iter()
        .filter(|r| r.kind == RunKind::OneNode)
        .map(|r| r.sessions)
        .max()
        .map(|c_conn| 500_000_u64.div_ceil(c_conn.max(1)));
    out.push(verdict(
        "H1",
        h1_status,
        format!(
            "two nodes, {} sessions, at the pair's C_rps {}: p50 {} and p99 {} of the \
             {LIGHT_PCT} % step (single-user, for reference: {} and {}); 500,000 sessions not \
             run on one machine (infrastructure): at {} sessions a node, {} nodes, and at \
             C_rps {} nodes for 50,000 req/s",
            sessions,
            show(pair_rps, " req/s"),
            pct(at_pair.and_then(|l| l.p50_vs_light_pct.as_ref())),
            pct(at_pair.and_then(|l| l.p99_vs_light_pct.as_ref())),
            pct(at_pair.and_then(|l| l.p50_vs_single_pct.as_ref())),
            pct(at_pair.and_then(|l| l.p99_vs_single_pct.as_ref())),
            sessions,
            nodes_needed.map_or_else(|| "n/a".into(), |n| n.to_string()),
            c_rps.map_or_else(|| "n/a".into(), |c| (50_000.0 / c).ceil().to_string()),
        ),
        spread_of(at_pair.and_then(|l| l.p99_vs_light_pct.as_ref())),
        "p50 and p99 at most 105 % of the run's 10 % step (spec 02: of single-user) with \
         about 500,000 sessions on N nodes",
    ));

    // H2. The overload rounds start at the same rate, so their first step
    // measures C_rps again (against the same round's one-node light step).
    let again = levels.overload.first().map_or_else(String::new, |l| {
        format!(
            "; the overload rounds measured it again: p50 {} and p99 {} of the {LIGHT_PCT} % \
             step ({} of {} rounds within on p99; single-user, for reference: {} and {}), {:?}",
            pct(l.p50_vs_light_pct.as_ref()),
            pct(l.p99_vs_light_pct.as_ref()),
            l.p99_vs_light_pct.as_ref().map_or(0, |p| p.within),
            l.p99_vs_light_pct.as_ref().map_or(0, |p| p.per_round.len()),
            pct(l.p50_vs_single_pct.as_ref()),
            pct(l.p99_vs_single_pct.as_ref()),
            l.status,
        )
    });
    out.push(verdict(
        "H2",
        capacity_status(one),
        format!(
            "C_rps {} on one node with {} sessions{}{again}",
            show(c_rps, " req/s"),
            sessions,
            broke_text(one, one_broke)
        ),
        spread_of(one_top.and_then(|k| one[k].p99_vs_light_pct.as_ref())),
        "flat (p50 and p99 at most 105 % of the run's 10 % step, spec 02: of single-user; no \
         error, none shed) to C_rps",
    ));

    // H2a: C_conn is the run's sessions, or H6's when its step at C_rps
    // passed too.
    let over = levels.over_bound.last();
    let c_conn = if c_rps.is_none() {
        None
    } else if over.is_some_and(|l| l.status == Status::Pass) {
        // The sessions that held a connection: H6's, up to the bound.
        of_kind(runs, RunKind::OverBound)
            .iter()
            .map(|r| r.connected)
            .min()
            .or(Some(h6_sessions))
    } else {
        Some(sessions)
    };
    // spec 02: "A node below the floor fails H2a even if it is flat below
    // its own capacity", so a measured C_rps below it fails, even when the
    // step that ended it was backend-bound (the text says so).
    let h2a = match (c_conn, c_rps) {
        (Some(conn), Some(rps)) if conn >= FLOOR_SESSIONS && rps >= FLOOR_RPS => Status::Pass,
        (Some(_), Some(_)) => Status::Fail,
        _ => match capacity_status(one) {
            Status::BackendBound => Status::BackendBound,
            Status::NotMeasured => Status::NotMeasured,
            _ => Status::Fail,
        },
    };
    out.push(verdict(
        "H2a",
        h2a,
        format!(
            "C_conn {}, C_rps {} (a node is one core){}",
            c_conn.map_or_else(|| "n/a".into(), |c| c.to_string()),
            show(c_rps, " req/s"),
            if on_backend(one, one_broke) {
                "; the step that ended C_rps was backend-bound, so the engine's own capacity \
                 may be higher"
            } else {
                ""
            }
        ),
        capacity_spread(&of_kind(runs, RunKind::OneNode), runs),
        "C_conn at least 50,000 and C_rps at least 5,000 req/s per node",
    ));

    // H3, per HTTP version, then with the token cache full.
    for (kind, version, http) in [
        (RunKind::OneNode, Http::Http1, "HTTP/1.1"),
        (RunKind::OneNodeHttp2, Http::Http2, "HTTP/2"),
    ] {
        let budget = crate::memory::budget_bytes(version) as f64;
        let memory: Vec<&MemoryReport> = runs
            .iter()
            .filter(|r| r.kind == kind)
            .filter_map(|r| r.memory.as_ref())
            .collect();
        let per: Vec<f64> = memory.iter().filter_map(|m| m.per_session_bytes).collect();
        let growth: Vec<f64> = memory.iter().filter_map(|m| m.growth_bytes).collect();
        let growth_pct: Vec<f64> = memory.iter().filter_map(|m| m.growth_pct).collect();
        let leak_bound = crate::memory::leak_bound_bytes(version);
        let full = token_cache_full(runs, version);
        let per_median = median(&per).map(round1);
        let growth_median = median(&growth).map(round1);
        let growth_pct_median = median(&growth_pct).map(round1);
        let status = match (per_median, growth_median) {
            (Some(p), Some(g)) if p <= budget && g <= leak_bound => Status::Pass,
            (Some(_), _) => Status::Fail,
            _ => Status::NotMeasured,
        };
        let full_text = full.map_or_else(
            || "; with the verified-token cache full: not measured".into(),
            |d| {
                format!(
                    "; with the verified-token cache filled to its bound first: {} more RSS at \
                     zero connections ({} per session at {} sessions), {} per session above \
                     it, {} per session in all against the default's {}",
                    show(d.zero_connections_delta_bytes, " B"),
                    show(d.fixed_per_session_bytes, " B"),
                    d.sessions,
                    show(d.per_session_bytes, " B"),
                    show(d.total_per_session_bytes, " B"),
                    show(d.default_per_session_bytes, " B"),
                )
            },
        );
        out.push(verdict(
            "H3",
            status,
            format!(
                "{http}: {} per session at {} sessions (median), growth after the steps {} \
                 ({} of the first figure; at most {leak_bound} B){}",
                show(per_median, " B"),
                memory.first().map_or(0, |m| m.sessions),
                show(growth_median, " B"),
                show(growth_pct_median, " %"),
                full_text
            ),
            format!(
                "{} to {} B over {} rounds",
                show(per.iter().copied().reduce(f64::min), ""),
                show(per.iter().copied().reduce(f64::max), ""),
                per.len()
            ),
            match version {
                Http::Http1 => {
                    "at most 16 KiB per idle session on HTTP/1.1, growth at most 10 % of it"
                }
                Http::Http2 => {
                    "at most 40 KiB per idle session on HTTP/2, growth at most 10 % of it"
                }
            },
        ));
    }

    // H4, from the overload rounds: steps 100, 150, 200 and 50 % of C_rps.
    out.extend(overload_verdicts(runs, &levels.overload));

    // H5.
    out.push(verdict(
        "H5",
        h5,
        format!(
            "two nodes' C_rps {} against one node's {}: {} times{}",
            show(pair_rps, " req/s"),
            show(c_rps, " req/s"),
            show(scale, ""),
            broke_text(two, two_broke)
        ),
        format!(
            "one node: {}; two nodes: {}",
            capacity_spread(&of_kind(runs, RunKind::OneNode), runs),
            capacity_spread(&of_kind(runs, RunKind::TwoNodes), runs)
        ),
        "two nodes' C_rps at least 1.9 times one node's, H1 holding at that load",
    ));

    // H6: the connected sessions' p99 against the same round's run at
    // exactly the bound (#176), or, in a report made before it with no such
    // run, against the 10 % step as then.
    let bound_runs = of_kind(runs, RunKind::OverBound);
    let at_runs = of_kind(runs, RunKind::AtBound);
    let h6_runs: Vec<&RunRecord> = bound_runs.iter().chain(&at_runs).copied().collect();
    let h6 = h6_status(&h6_runs, over);
    // Each run's figure, in round order.
    let each = |of: &[&RunRecord], f: fn(&RunRecord) -> u64| {
        of.iter()
            .map(|&r| f(r).to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let at_last = levels.at_bound.last();
    let reference = format!(
        "for reference, against the {LIGHT_PCT} % step: p99 {}, connector p99 {}",
        pct(over.and_then(|l| l.p99_vs_light_pct.as_ref())),
        pct(over.and_then(|l| l.connector_p99_vs_light_pct.as_ref())),
    );
    let send_lag = send_lag_text(over, at_last);
    let latency = match (h6_at_bound, at_runs.is_empty()) {
        (false, _) => format!(
            "no run at the bound in this report (made before #176): the connected sessions' p99 \
             at the last step {} of the {LIGHT_PCT} % step (single-user, for reference: {}); \
             {send_lag}",
            pct(over.and_then(|l| l.p99_vs_light_pct.as_ref())),
            pct(over.and_then(|l| l.p99_vs_single_pct.as_ref())),
        ),
        (true, true) => format!(
            "each run over the bound was planned with a run at the bound, and none was made (see \
             the infrastructure failures): the connected sessions' p99 is not judged; {reference}"
        ),
        (true, false) => format!(
            "at the bound with no extra sessions, per run ({} run(s)): {} connected, {} refused, \
             {} failed; the connected sessions' p99 at the last step {} of the same round's run \
             at the bound ({} rounds within; median {} against {}), connector p99 {} of it; \
             {send_lag}; {reference}",
            at_runs.len(),
            each(&at_runs, |r| r.connected),
            each(&at_runs, |r| r.connect_refused),
            each(&at_runs, |r| r.connect_errors),
            pct(over.and_then(|l| l.p99_vs_at_bound_pct.as_ref())),
            within(over.and_then(|l| l.p99_vs_at_bound_pct.as_ref())),
            show(over.and_then(|l| l.p99_us), " us"),
            show(at_last.and_then(|l| l.p99_us), " us"),
            pct(over.and_then(|l| l.connector_p99_vs_at_bound_pct.as_ref())),
        ),
    };
    out.push(verdict(
        "H6",
        h6,
        if bound_runs.is_empty() {
            "not run".into()
        } else {
            format!(
                "{} sessions against a bound of {}, per run ({} run(s)): {} connected; {} refused \
                 with 503 (connection_bound); {} shed; {} failed; in the steps {} requests \
                 refused; {}{latency}",
                bound_runs[0].sessions,
                CONNECTION_BOUND,
                bound_runs.len(),
                each(&bound_runs, |r| r.connected),
                each(&bound_runs, |r| r.connect_refused),
                each(&bound_runs, |r| r.connect_shed),
                each(&bound_runs, |r| r.connect_errors),
                each(&bound_runs, |r| r.steps.iter().map(|p| p.refused).sum()),
                h6_load_generator_text(&bound_runs, &at_runs),
            )
        },
        if h6_at_bound {
            let lag = over
                .and_then(|l| l.send_lag_p99_vs_at_bound_pct.as_ref())
                .map_or_else(String::new, |lag| {
                    format!(
                        "; send lag p99 against the run at the bound: {}",
                        spread_of(Some(lag))
                    )
                });
            format!(
                "p99 at the last step against the run at the bound: {}{lag}; for reference, \
                 against the {LIGHT_PCT} % step: {}",
                spread_of(over.and_then(|l| l.p99_vs_at_bound_pct.as_ref())),
                spread_of(over.and_then(|l| l.p99_vs_light_pct.as_ref()))
            )
        } else {
            format!(
                "p99 at the last step against the {LIGHT_PCT} % step: {}",
                spread_of(over.and_then(|l| l.p99_vs_light_pct.as_ref()))
            )
        },
        "past the bound, a new connection's first request gets 503 and is closed; the connected \
         sessions' p99 at most 105 % of the same node's at the bound with no extra sessions, \
         paired within rounds",
    ));
    out
}

/// What H6's verdict says of the load generator's own failures (#184): the
/// connections it could not open per run over the bound and at it, which
/// are counted in none of the verdict's "failed", and that they leave H6
/// not measured ([`h6_status`]). Empty when there were none, as in every
/// report made before #184.
fn h6_load_generator_text(bound_runs: &[&RunRecord], at_runs: &[&RunRecord]) -> String {
    if bound_runs
        .iter()
        .chain(at_runs)
        .all(|r| r.load_generator.is_empty())
    {
        return String::new();
    }
    let each = |of: &[&RunRecord]| {
        of.iter()
            .map(|r| r.load_generator.count.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let at = if at_runs.is_empty() {
        String::new()
    } else {
        format!(" and {} at it", each(at_runs))
    };
    format!(
        "the load generator could not open {} connections over the bound{at} on its own side \
         (infrastructure, not the engine's; not counted as failed): the slots they left free may \
         have gone to sessions past the bound, so H6 is not measured unless a session failed on \
         the engine's side (#184); ",
        each(bound_runs)
    )
}

/// H6's verdict on a report with no send lag paired with a run at the bound:
/// #165's and #176's, made before #181.
pub const SEND_LAG_CANNOT_APPLY: &str = "the send-lag rule (#183) cannot apply: this report has \
                                         no send lag paired with a run at the bound (made before \
                                         #181)";

/// What H6's verdict says of spec 02's send-lag rule (#183) at the last step
/// over the bound (`over`), whose run at the bound's step is `at`.
fn send_lag_text(over: Option<&Level>, at: Option<&Level>) -> String {
    let Some(lag) = over.and_then(|l| l.send_lag_p99_vs_at_bound_pct.as_ref()) else {
        return SEND_LAG_CANNOT_APPLY.into();
    };
    let figures = format!(
        "the load generator's send lag p99 at the last step {} of the run at the bound's ({} \
         rounds within; median {} against {})",
        pct(Some(lag)),
        within(Some(lag)),
        show(over.and_then(|l| l.send_lag_p99_us), " us"),
        show(at.and_then(|l| l.send_lag_p99_us), " us"),
    );
    if lag.median > FLAT_PCT {
        format!(
            "{figures}: past 105 %, so the step is not measured (the load generator, not the \
             node, fell behind)"
        )
    } else {
        format!("{figures}: within 105 %, so the send-lag rule does not void the step")
    }
}

/// spec 02 H6 over the runs over the bound and at it (other kinds are left
/// out) and the last level over the bound (at C_rps): **pass** when, in
/// every run over the bound, no session connected past it, every session
/// that did not connect was refused with the `503` of the bound and none
/// failed or timed out; every run at the bound connected all its sessions,
/// none refused or failed; and the connected sessions' last step passed
/// (flat against the run at the bound, or the light step in a report with
/// no run at the bound). **Fail** when a run broke any of those; the last
/// step's status otherwise (not measured when it had nothing to be judged
/// against). **Not measured** when the load generator could not open some
/// of its connections in any of these runs (#184,
/// [`load_generator_failure`]): those sessions never reached the node, and
/// the slots they left free may have gone to sessions past the bound, so
/// the counts above say nothing of the node, neither a pass nor a fail.
/// What only the engine can have done still fails H6 then: a session that
/// failed on its side (the load generator's failures are never counted in
/// `connect_errors`), more sessions connected than the bound, or a session
/// refused in the run at the bound.
pub fn h6_status(h6_runs: &[&RunRecord], last: Option<&Level>) -> Status {
    let of = |kind: RunKind| h6_runs.iter().filter(move |r| r.kind == kind);
    if of(RunKind::OverBound).next().is_none() {
        return Status::NotMeasured;
    }
    // What only the engine can have done fails H6 whatever the load
    // generator's own failures: a session failed, more sessions connected
    // than the bound, or the run at the bound refused one.
    let both = || of(RunKind::OverBound).chain(of(RunKind::AtBound));
    if both().any(|r| r.connect_errors > 0 || r.connected > CONNECTION_BOUND)
        || of(RunKind::AtBound).any(|r| r.connect_refused > 0)
    {
        return Status::Fail;
    }
    if both().any(|r| !r.load_generator.is_empty()) {
        return Status::NotMeasured;
    }
    let bounded = of(RunKind::OverBound).all(|r| {
        r.connected <= CONNECTION_BOUND
            && r.connect_errors == 0
            && r.connect_refused > 0
            && r.connected + r.connect_refused == r.sessions
    }) && of(RunKind::AtBound).all(|r| {
        r.connected <= CONNECTION_BOUND
            && r.connected == r.sessions
            && r.connect_errors == 0
            && r.connect_refused == 0
    });
    match last.map(|l| l.status) {
        _ if !bounded => Status::Fail,
        Some(Status::Pass) => Status::Pass,
        Some(Status::BackendBound) => Status::BackendBound,
        Some(Status::NotMeasured) => Status::NotMeasured,
        _ => Status::Fail,
    }
}

/// What spec 02 H4 (a) asks.
const H4_A: &str = "requests waiting at most Q = 512, none waiting longer than W = 10 ms";

/// The 150 % and 200 % steps of an overload round.
fn past_points<'a>(r: &&'a RunRecord) -> Vec<&'a Point> {
    r.steps.iter().skip(1).take(2).collect()
}

/// H4 (a) to (g) from the overload levels (100, 150, 200 and 50 % of
/// C_rps, in that order) and their runs.
fn overload_verdicts(all: &[RunRecord], levels: &[Level]) -> Vec<Verdict> {
    let mut out = Vec::new();
    let runs: Vec<&RunRecord> = of_kind(all, RunKind::Overload);
    let need = rounds_needed(runs.len());
    let at = |k: usize| levels.get(k);
    let past: Vec<&Level> = [at(1), at(2)].into_iter().flatten().collect();
    let errors: u64 = past.iter().map(|l| l.errors).sum();
    let shed: u64 = past.iter().map(|l| l.shed).sum();
    let measured = !past.is_empty();
    // What the 503s and the admitted requests said of admission control
    // (#164), at 150 % and 200 % of C_rps, per round.
    let all_past: Vec<&Point> = runs.iter().flat_map(past_points).collect();
    let waited: u64 = all_past.iter().map(|p| p.admitted_after_wait).sum();
    let without_retry_after: u64 = all_past.iter().map(|p| p.shed_without_retry_after).sum();
    let admission_seen = waited > 0 || all_past.iter().any(|p| !p.shed_reasons.is_empty());
    let mut reasons = std::collections::BTreeMap::<&str, u64>::new();
    for (reason, n) in all_past.iter().flat_map(|p| &p.shed_reasons) {
        *reasons.entry(reason.as_str()).or_default() += *n;
    }
    let reasons = reasons
        .iter()
        .map(|(reason, n)| format!("{n} {reason}"))
        .collect::<Vec<_>>()
        .join(", ");
    let worst = |pick: fn(&Point) -> Option<f64>| -> Vec<f64> {
        runs.iter()
            .filter_map(|r| past_points(r).into_iter().filter_map(pick).reduce(f64::max))
            .collect()
    };
    // (a): the longest wait of an admitted request, each round, against W.
    // Q bounds the waiters by construction (the admission crate's tests);
    // the harness sees the waits, not the queue.
    let waits = worst(|p| p.admission_wait_max_us);
    let wait_max = waits.iter().copied().reduce(f64::max);
    out.push(if !measured {
        verdict(
            "H4 (a)",
            Status::NotMeasured,
            String::new(),
            String::new(),
            H4_A,
        )
    } else if !admission_seen && errors > 0 {
        verdict(
            "H4 (a)",
            Status::Fail,
            "requests failed past C_rps and none was shed or queued: no admission queue on this \
             build (ADR 0020's admission control), so the requests waiting are not bounded by Q"
                .into(),
            String::new(),
            H4_A,
        )
    } else if !admission_seen {
        verdict(
            "H4 (a)",
            Status::NotMeasured,
            "no 503 and no admission wait past C_rps: the node never reached an admission limit \
             (or the build has none)"
                .into(),
            String::new(),
            H4_A,
        )
    } else {
        verdict(
            "H4 (a)",
            match wait_max {
                // Only `queue_full` 503s: no wait was seen to judge.
                None => Status::NotMeasured,
                Some(w) if w <= WAIT_BOUND_US => Status::Pass,
                Some(_) => Status::Fail,
            },
            format!(
                "{waited} admitted after a wait, the longest {} (W = {} µs); Q bounds the \
                 waiters in the layer",
                show(wait_max, " µs"),
                WAIT_BOUND_US
            ),
            format!("the longest wait per round: {waits:?} µs"),
            H4_A,
        )
    });
    out.push(verdict(
        "H4 (b)",
        if !measured {
            Status::NotMeasured
        } else if errors > 0 || without_retry_after > 0 {
            Status::Fail
        } else if shed > 0 {
            Status::Pass
        } else {
            Status::NotMeasured
        },
        format!(
            "at 150 % and 200 % of C_rps: {shed} answered 503 ({without_retry_after} without \
             Retry-After; reasons: {}), {errors} failed otherwise (timeouts, resets or other \
             statuses)",
            if reasons.is_empty() {
                "none"
            } else {
                reasons.as_str()
            }
        ),
        String::new(),
        "every request not admitted gets 503 with Retry-After, never a timeout or reset",
    ));
    // (c): a 503's time in the engine once shed (its Server-Timing total less
    // its admission wait), p99 per round.
    let answers = worst(|p| p.shed_answer_p99_us);
    let answer_p99 = median(&answers).map(round1);
    let servers = worst(|p| p.shed_server_p99_us);
    let c_within = answers.iter().filter(|&&a| a <= SHED_ANSWER_US).count();
    out.push(verdict(
        "H4 (c)",
        match answer_p99 {
            Some(a) if a <= SHED_ANSWER_US && c_within >= need => Status::Pass,
            Some(_) => Status::Fail,
            None => Status::NotMeasured,
        },
        format!(
            "{shed} 503s; the time to answer one once shed, p99: {} (median of the rounds' \
             worse step); with its wait, p99: {}",
            show(answer_p99, " µs"),
            show(median(&servers).map(round1), " µs")
        ),
        format!(
            "{} to {} µs over {} rounds, {c_within} within",
            show(answers.iter().copied().reduce(f64::min), ""),
            show(answers.iter().copied().reduce(f64::max), ""),
            answers.len()
        ),
        "a 503 answered in at most 1 ms at p99, server side",
    ));
    // spec 02's backend-bound rule: a latency target missed while the
    // connector's own p99 rose past 105 % of the light step's is the backend's.
    let on_backend = |levels: &[&Level]| {
        levels.iter().any(|l| {
            l.connector_p99_vs_light_pct
                .as_ref()
                .is_some_and(|c| c.median > FLAT_PCT)
        })
    };
    let range = |values: &[f64], unit: &str, within: usize| {
        format!(
            "{} to {}{unit} over {} rounds, {} within",
            show(values.iter().copied().reduce(f64::min), ""),
            show(values.iter().copied().reduce(f64::max), ""),
            values.len(),
            within
        )
    };
    // (d): admitted p99 against single-user p99 + W, per round.
    let over_w: Vec<f64> = runs
        .iter()
        .filter_map(|r| {
            let single = r.single_user.as_ref()?.p99_us?;
            let worst = r
                .steps
                .iter()
                .skip(1)
                .take(2)
                .filter_map(|p| p.p99_us)
                .reduce(f64::max)?;
            Some(round1(worst - single))
        })
        .collect();
    let admitted_over_w = median(&over_w).map(round1);
    let d_within = over_w.iter().filter(|&&x| x <= WAIT_BOUND_US).count();
    out.push(verdict(
        "H4 (d)",
        match admitted_over_w {
            Some(v) if v <= WAIT_BOUND_US && d_within >= need => Status::Pass,
            Some(_) if on_backend(&past) => Status::BackendBound,
            Some(_) => Status::Fail,
            None => Status::NotMeasured,
        },
        format!(
            "admitted p99 at 150 % and 200 % of C_rps exceeds single-user p99 by {} (median of \
             the rounds' worse step)",
            show(admitted_over_w, " µs")
        ),
        range(&over_w, " µs", d_within),
        "admitted p99 at most single-user p99 + W (10 ms)",
    ));
    // (e): goodput at 150 % and 200 %, against C_rps, per round.
    let goodput: Vec<f64> = runs
        .iter()
        .filter_map(|r| {
            let c = r.steps.first()?.offered_rps;
            let lower = r
                .steps
                .iter()
                .skip(1)
                .take(2)
                .map(|p| p.goodput_rps)
                .reduce(f64::min)?;
            (c > 0.0).then(|| round1(lower / c * 100.0))
        })
        .collect();
    let goodput_pct = median(&goodput).map(round1);
    let e_within = goodput.iter().filter(|&&g| g >= GOODPUT_MIN_PCT).count();
    out.push(verdict(
        "H4 (e)",
        match goodput_pct {
            Some(g) if g >= GOODPUT_MIN_PCT && e_within >= need => Status::Pass,
            Some(_) => Status::Fail,
            None => Status::NotMeasured,
        },
        format!(
            "goodput past C_rps {} of C_rps (median of the rounds' lower step)",
            show(goodput_pct, " %")
        ),
        range(&goodput, " %", e_within),
        "goodput at least 95 % of C_rps",
    ));
    // (f): RSS at 150 % and 200 % against RSS at 100 %, per round.
    let rss: Vec<f64> = runs
        .iter()
        .filter_map(|r| {
            let at_c = r.steps.first()?.rss_bytes? as f64;
            let worst = r
                .steps
                .iter()
                .skip(1)
                .take(2)
                .filter_map(|p| p.rss_bytes)
                .max()? as f64;
            (at_c > 0.0).then(|| round1(worst / at_c * 100.0))
        })
        .collect();
    let rss_pct = median(&rss).map(round1);
    let f_within = rss.iter().filter(|&&v| v <= RSS_MAX_PCT).count();
    out.push(verdict(
        "H4 (f)",
        match rss_pct {
            Some(v) if v <= RSS_MAX_PCT && f_within >= need => Status::Pass,
            Some(_) => Status::Fail,
            None => Status::NotMeasured,
        },
        format!(
            "RSS past C_rps {} of RSS at C_rps (median of the rounds)",
            show(rss_pct, " %")
        ),
        range(&rss, " %", f_within),
        "RSS within 110 % of RSS at C_rps",
    ));
    // (g): the 50 % step's settled p99 against the round's light step p99
    // (the same round's one-node 10 % step: the overload rounds have none
    // of their own), and against single-user p99 for reference.
    let settled = |base: fn(&RunRecord, &[RunRecord]) -> Option<f64>| -> Vec<(f64, f64)> {
        runs.iter()
            .filter_map(|r| Some((base(r, all)?, r.steps.get(3)?.settled_p99_us?)))
            .collect()
    };
    let recovery = paired(&settled(|r, all| light_step(r, all)?.0.p99_us), FLAT_PCT);
    let recovery_single = paired(&settled(|r, _| r.single_user.as_ref()?.p99_us), FLAT_PCT);
    let back: Vec<&Level> = at(3).into_iter().collect();
    out.push(verdict(
        "H4 (g)",
        match &recovery {
            Some(p) if p.median <= FLAT_PCT && p.within >= need => Status::Pass,
            Some(_) if on_backend(&back) => Status::BackendBound,
            Some(_) => Status::Fail,
            None => Status::NotMeasured,
        },
        format!(
            "back at 50 % of C_rps, p99 of the requests 5 s or more into the step {} of the \
             {LIGHT_PCT} % step (single-user, for reference: {})",
            pct(recovery.as_ref()),
            pct(recovery_single.as_ref()),
        ),
        spread_of(recovery.as_ref()),
        "within 5 s of the load dropping to 50 % of C_rps, p99 back within 105 % of the run's \
         10 % step (spec 02: H2's 105 %, of single-user)",
    ));
    out
}

/// The report's summary on stderr: the levels and the verdicts.
#[allow(clippy::print_stderr, reason = "a command-line tool's summary")]
pub fn summarize(report: &FleetReport) {
    let say = |line: String| eprintln!("latency-harness: {line}");
    if let Some(c) = &report.calibration {
        say(format!(
            "calibration: {} req/s at concurrency {} (p50 {}, p99 {}); stated rate {} req/s",
            c.throughput_rps,
            c.concurrency,
            show(c.p50_us, " us"),
            show(c.p99_us, " us"),
            c.stated_rps
        ));
    }
    for (name, levels) in report.levels.named() {
        for l in levels {
            say(level_line(name, l));
            // H6's pair, round by round: where end to end went (#181).
            for t in &l.time_per_round {
                say(format!(
                    "  {name} {} % round {}, p50 / p99: end to end {} / {}, connector {} / \
                     {}, server total {} / {}, server total less connector {} / {}, outside the \
                     server {} / {}, send lag {} / {}",
                    l.percent,
                    t.round,
                    show(t.p50_us, " us"),
                    show(t.p99_us, " us"),
                    show(t.connector_p50_us, " us"),
                    show(t.connector_p99_us, " us"),
                    show(t.server_total_p50_us, " us"),
                    show(t.server_total_p99_us, " us"),
                    show(t.engine_server_p50_us, " us"),
                    show(t.engine_server_p99_us, " us"),
                    show(t.outside_server_p50_us, " us"),
                    show(t.outside_server_p99_us, " us"),
                    show(t.send_lag_p50_us, " us"),
                    show(t.send_lag_p99_us, " us"),
                ));
            }
        }
    }
    for d in &report.token_cache_full {
        say(format!(
            "verified-token cache full, {:?}: +{} at zero connections, {} per session in all \
             against {} ({} more)",
            d.http,
            show(d.zero_connections_delta_bytes, " B"),
            show(d.total_per_session_bytes, " B"),
            show(d.default_per_session_bytes, " B"),
            show(d.delta_per_session_bytes, " B"),
        ));
    }
    for v in &report.targets {
        say(format!("{}: {:?}: {}", v.target, v.status, v.measured));
    }
    for f in &report.infrastructure_failures {
        say(format!("infrastructure failure: {f}"));
    }
    for n in &report.run_notes {
        say(format!("note: {n}"));
    }
}

/// A level's line in the summary on stderr: its latency, the load
/// generator's send lag beside it (#183), its ratios and its status.
pub fn level_line(name: &str, l: &Level) -> String {
    let at_bound = l
        .p99_vs_at_bound_pct
        .as_ref()
        .map_or_else(String::new, |p99| {
            format!(
                "against the run at the bound (the judge): p50 {}, p99 {} ({} rounds within), \
                 connector p99 {}, send lag p99 {}; not judged: send lag p50 {}, server total \
                 less connector p50 {}, p99 {}, outside the server p50 {}, p99 {}; {} refused; ",
                pct(l.p50_vs_at_bound_pct.as_ref()),
                pct(Some(p99)),
                within(Some(p99)),
                pct(l.connector_p99_vs_at_bound_pct.as_ref()),
                pct(l.send_lag_p99_vs_at_bound_pct.as_ref()),
                pct(l.send_lag_p50_vs_at_bound_pct.as_ref()),
                pct(l.engine_server_p50_vs_at_bound_pct.as_ref()),
                pct(l.engine_server_p99_vs_at_bound_pct.as_ref()),
                pct(l.outside_server_p50_vs_at_bound_pct.as_ref()),
                pct(l.outside_server_p99_vs_at_bound_pct.as_ref()),
                l.refused,
            )
        });
    format!(
        "{name} {} % ({} req/s, {} connections): goodput {}, p50 {}, p99 {} (send lag p50 {}, \
         p99 {}); {at_bound}against the {LIGHT_PCT} % step ({}): p50 {}, p99 {} ({} rounds \
         within), connector p99 {}; against single-user (reference): p50 {}, p99 {} ({} rounds \
         within), connector p99 {}; {} errors, {} shed, jwt span p50 {} must-miss / {} \
         may-hit, tier 1 hits {} (ideal {}), token hits ideal {}, {:?}",
        l.percent,
        l.offered_rps,
        l.connections,
        show(l.goodput_rps, " req/s"),
        show(l.p50_us, " us"),
        show(l.p99_us, " us"),
        show(l.send_lag_p50_us, " us"),
        show(l.send_lag_p99_us, " us"),
        l.light_from
            .map_or_else(|| "none".into(), |from| format!("{from:?}")),
        pct(l.p50_vs_light_pct.as_ref()),
        pct(l.p99_vs_light_pct.as_ref()),
        within(l.p99_vs_light_pct.as_ref()),
        pct(l.connector_p99_vs_light_pct.as_ref()),
        pct(l.p50_vs_single_pct.as_ref()),
        pct(l.p99_vs_single_pct.as_ref()),
        within(l.p99_vs_single_pct.as_ref()),
        pct(l.connector_p99_vs_single_pct.as_ref()),
        l.errors,
        l.shed,
        show(l.jwt_claims_must_miss_p50_us, " us"),
        show(l.jwt_claims_may_hit_p50_us, " us"),
        show(l.tier1_hit_pct, " %"),
        show(l.ideal_tier1_hit_pct, " %"),
        show(l.ideal_verified_token_hit_pct, " %"),
        l.status
    )
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    reason = "values rounded to 0.1 and compared exactly"
)]
mod tests {
    use super::*;

    #[test]
    fn each_part_gets_cores_of_its_own() {
        let l = layout(8).unwrap();
        assert_eq!(l.nodes, ["0", "1"]);
        assert_eq!((l.backend.as_str(), l.harness.as_str()), ("2-5", "6-7"));
        let l = layout(6).unwrap();
        assert_eq!((l.backend.as_str(), l.harness.as_str()), ("2-3", "4-5"));
        assert!(layout(4).is_err());
    }

    #[test]
    fn ratios_are_paired_within_rounds_and_judged_on_their_median() {
        let p = paired(
            &[
                (100.0, 103.0),
                (100.0, 110.0),
                (200.0, 200.0),
                (100.0, 104.0),
                (100.0, 99.0),
            ],
            FLAT_PCT,
        )
        .unwrap();
        assert_eq!(p.per_round, [103.0, 110.0, 100.0, 104.0, 99.0]);
        assert_eq!((p.median, p.min, p.max, p.within), (103.0, 99.0, 110.0, 4));
        assert!(paired(&[], FLAT_PCT).is_none());
        assert_eq!(rounds_needed(5), 4);
        assert_eq!(rounds_needed(1), 1);
    }

    fn point(p50: f64, p99: f64, connector_p99: f64) -> Point {
        Point {
            percent: 10,
            offered_rps: 100.0,
            p50_us: Some(p50),
            p99_us: Some(p99),
            connector_p99_us: Some(connector_p99),
            ..Point::default()
        }
    }

    /// [`point`] at `percent` % of a stated rate of 1,000 req/s.
    fn at(percent: u32, p50: f64, p99: f64, connector_p99: f64) -> Point {
        Point {
            percent,
            offered_rps: f64::from(percent) * 10.0,
            ..point(p50, p99, connector_p99)
        }
    }

    fn record(single: Point, steps: Vec<Point>) -> RunRecord {
        RunRecord {
            kind: RunKind::OneNode,
            round: 1,
            http: Http::Http1,
            nodes: 1,
            sessions: 1_000,
            stated_rps: 1_000.0,
            single_user: Some(single),
            single_user_retried: false,
            connected: 1_000,
            connect_errors: 0,
            connect_error_samples: Vec::new(),
            load_generator: Default::default(),
            connect_shed: 0,
            connect_refused: 0,
            connect_s: 1.0,
            memory: None,
            token_cache_fill: None,
            role_check_failures: 0,
            steps,
            files: Vec::new(),
            refused_apart: None,
        }
    }

    /// Five one-node rounds, numbered from 1, of the same `single` pass and
    /// `steps`.
    fn rounds(single: &Point, steps: &[Point]) -> Vec<RunRecord> {
        (1..=5)
            .map(|round| RunRecord {
                round,
                ..record(single.clone(), steps.to_vec())
            })
            .collect()
    }

    /// Five rounds of three steps against the 10 % step: flat, then the
    /// engine's p99 up with the connector flat (a fail), then both up
    /// (backend-bound).
    #[test]
    fn a_level_passes_flat_and_clean_and_capacity_is_its_unbroken_top() {
        let runs = rounds(
            &point(1000.0, 2000.0, 1500.0),
            &[
                at(10, 1010.0, 2050.0, 1510.0),
                at(20, 1020.0, 2400.0, 1500.0),
                at(30, 1500.0, 4000.0, 3000.0),
            ],
        );
        let refs: Vec<&RunRecord> = runs.iter().collect();
        let levels = levels(&refs, &runs);
        assert_eq!(levels.len(), 3);
        assert_eq!(levels[0].status, Status::Pass);
        assert_eq!(levels[0].light_from, Some(LightFrom::OwnStep));
        assert_eq!(levels[0].p99_vs_light_pct.as_ref().unwrap().median, 100.0);
        assert_eq!(levels[0].p99_vs_single_pct.as_ref().unwrap().median, 102.5);
        assert_eq!(levels[1].status, Status::Fail);
        assert_eq!(levels[2].status, Status::BackendBound);
        assert_eq!(capacity(&levels), (Some(0), Some(1)));

        let mut shed = levels[0].clone();
        shed.shed = 1;
        assert_eq!(judge(&shed), Status::Fail, "a shed request is not flat");
        let mut all_pass = levels[0].clone();
        all_pass.status = Status::Pass;
        assert_eq!(capacity(&[all_pass.clone(), all_pass]), (Some(1), None));
        assert_eq!(capacity(&levels[2..]), (None, Some(0)));
        assert_eq!(capacity_status(&levels[2..]), Status::BackendBound);
    }

    /// The single-user pass 20 % slower than the 10 % step, as in #135's
    /// first run, and steps 10 % to 40 %: the last 8 % over the 10 % step.
    fn single_user_slower_than_the_light_step() -> Vec<Level> {
        let runs = rounds(
            &point(1200.0, 2400.0, 1200.0),
            &[
                at(10, 1000.0, 2000.0, 1000.0),
                at(20, 1010.0, 2040.0, 1000.0),
                at(30, 1020.0, 2080.0, 1010.0),
                at(40, 1080.0, 2160.0, 1010.0),
            ],
        );
        let refs: Vec<&RunRecord> = runs.iter().collect();
        levels(&refs, &runs)
    }

    /// Steps within 5 % of the 10 % step pass, judged against it; the
    /// single-user column, kept for reference, reads them 15 % under, the
    /// loose reading the old judge passed them on.
    #[test]
    fn a_flat_run_passes_against_its_light_step_with_single_user_as_reference() {
        let levels = single_user_slower_than_the_light_step();
        let flat = &levels[2];
        assert_eq!(flat.status, Status::Pass);
        assert_eq!(flat.p50_vs_light_pct.as_ref().unwrap().median, 102.0);
        assert_eq!(flat.p99_vs_light_pct.as_ref().unwrap().median, 104.0);
        assert_eq!(flat.p50_vs_single_pct.as_ref().unwrap().median, 85.0);
        assert_eq!(flat.p99_vs_single_pct.as_ref().unwrap().median, 86.7);
        assert_eq!(
            flat.connector_p99_vs_single_pct.as_ref().unwrap().median,
            84.2
        );
    }

    /// A step 8 % over the 10 % step fails, where the single-user judge,
    /// reading it at 90 %, passed it.
    #[test]
    fn a_step_8_percent_over_the_light_step_fails() {
        let levels = single_user_slower_than_the_light_step();
        let over = &levels[3];
        assert_eq!(over.p50_vs_light_pct.as_ref().unwrap().median, 108.0);
        assert_eq!(over.p99_vs_light_pct.as_ref().unwrap().median, 108.0);
        assert_eq!(over.p99_vs_single_pct.as_ref().unwrap().median, 90.0);
        assert_eq!(
            over.connector_p99_vs_light_pct.as_ref().unwrap().median,
            101.0
        );
        assert_eq!(over.status, Status::Fail, "the connector stayed flat");
        assert_eq!(capacity(&levels), (Some(2), Some(3)));
    }

    /// The overload rounds and the run over the bound have no 10 % step of
    /// their own: the first take the same round's one-node step, the second
    /// the median of them. HTTP/2 has none of its own version: not judged.
    #[test]
    fn runs_with_no_light_step_borrow_the_one_node_runs() {
        let single = point(1.0, 1.0, 1.0);
        let mut all: Vec<RunRecord> = [(1, 1000.0), (2, 2000.0), (3, 3000.0)]
            .into_iter()
            .map(|(round, p50)| RunRecord {
                round,
                ..record(
                    single.clone(),
                    vec![at(10, p50, 2.0 * p50, p50), at(20, p50, 2.0 * p50, p50)],
                )
            })
            .collect();
        let overload = RunRecord {
            kind: RunKind::Overload,
            round: 2,
            ..record(
                single.clone(),
                vec![
                    at(100, 2100.0, 4000.0, 2000.0),
                    at(50, 2000.0, 4000.0, 2000.0),
                ],
            )
        };
        let over_bound = RunRecord {
            kind: RunKind::OverBound,
            round: 0,
            ..record(single.clone(), vec![at(100, 2000.0, 4000.0, 2000.0)])
        };
        let http2 = RunRecord {
            kind: RunKind::OneNodeHttp2,
            http: Http::Http2,
            round: 2,
            ..record(single, vec![at(50, 1.0, 1.0, 1.0), at(100, 1.0, 1.0, 1.0)])
        };
        all.extend([overload.clone(), over_bound.clone(), http2.clone()]);

        let (light, from) = light_step(&overload, &all).unwrap();
        assert_eq!(
            (light.p50_us, from),
            (Some(2000.0), LightFrom::SameRoundOneNode)
        );
        let (light, from) = light_step(&over_bound, &all).unwrap();
        assert_eq!(
            (light.p99_us, from),
            (Some(4000.0), LightFrom::OneNodeMedian)
        );
        assert!(light_step(&http2, &all).is_none());
        let mut lost_round = overload.clone();
        lost_round.round = 4;
        assert!(
            light_step(&lost_round, &all).is_none(),
            "no one-node run of round 4"
        );

        let overload_levels = levels(&[&overload], &all);
        let at_c = &overload_levels[0];
        assert_eq!(at_c.p50_vs_light_pct.as_ref().unwrap().median, 105.0);
        assert_eq!(at_c.status, Status::Pass);
        let h2 = levels(&[&http2], &all);
        assert!(
            h2.iter()
                .all(|l| l.status == Status::NotMeasured && l.light_from.is_none())
        );
    }

    /// A level of `percent` % at `rps` with `status`, from a real one.
    fn level_at(percent: u32, rps: f64, status: Status) -> Level {
        let run = record(point(1.0, 1.0, 1.0), vec![point(1.0, 1.0, 1.0)]);
        let mut l = levels(&[&run], &[]).remove(0);
        (l.percent, l.offered_rps, l.status) = (percent, rps, status);
        l
    }

    /// H6 passes only when no run connected past the bound, every other
    /// session was refused with the bound's `503`, none failed, and the
    /// connected sessions' last step passed.
    #[test]
    fn h6_needs_every_extra_session_refused_and_the_connected_ones_flat() {
        let bound = CONNECTION_BOUND;
        let over = |connected: u64, refused: u64, errors: u64| RunRecord {
            kind: RunKind::OverBound,
            sessions: bound + 100,
            connected,
            connect_refused: refused,
            connect_errors: errors,
            ..record(point(1.0, 1.0, 1.0), vec![point(1.0, 1.0, 1.0)])
        };
        let pass = level_at(100, 1000.0, Status::Pass);
        let backend = level_at(100, 1000.0, Status::BackendBound);
        let held = over(bound, 100, 0);
        assert_eq!(h6_status(&[&held, &held], Some(&pass)), Status::Pass);
        assert_eq!(h6_status(&[&held], Some(&backend)), Status::BackendBound);
        assert_eq!(
            h6_status(&[&held], Some(&level_at(100, 1000.0, Status::Fail))),
            Status::Fail
        );
        // No bound (main before #165): every session connected.
        let unbounded = over(bound + 100, 0, 0);
        assert_eq!(h6_status(&[&unbounded], Some(&pass)), Status::Fail);
        // One extra session timed out instead of being refused.
        let timed_out = over(bound, 99, 1);
        assert_eq!(h6_status(&[&held, &timed_out], Some(&pass)), Status::Fail);
        assert_eq!(h6_status(&[], Some(&pass)), Status::NotMeasured);
    }

    /// The error #183's first attempt and #167's first run met (#184).
    const BIND_98: &str = "could not bind 127.0.0.1: Address already in use (os error 98)";

    /// #184: in round 2 of an H6 pair, the connected sessions' run could not
    /// bind 1,000 of its source ports (TIME_WAIT), and 60 of the 100 sessions
    /// past the bound took the free slots. Before #184 those 1,000 were
    /// "failed" sessions and H6 a fail. Now they are the load generator's:
    /// an infrastructure failure, counted as failed nowhere, and H6 and the
    /// steps they were in are not measured. A session that failed on the
    /// engine's side still fails H6, with or without them.
    #[test]
    fn a_bind_failure_is_infrastructure_in_h6_and_a_failed_session_still_fails_it() {
        let mut runs = bound_rounds((40_000.0, 8_000.0), (41_000.0, 8_080.0));
        assert_eq!(bound_judged(&runs).1.status, Status::Pass, "as built");
        let short = &mut runs[3];
        assert_eq!((short.kind, short.round), (RunKind::OverBound, 2));
        (short.connected, short.connect_refused) = (CONNECTION_BOUND - 1_000 + 60, 40);
        short.load_generator = LoadGeneratorErrors {
            count: 1_000 + 250,
            samples: vec![BIND_98.into()],
        };
        short.steps[1].load_generator_errors = 250;

        let (levels, h6) = bound_judged(&runs);
        assert_eq!(h6.status, Status::NotMeasured, "{}", h6.measured);
        let last = levels.over_bound.last().unwrap();
        assert_eq!((last.load_generator_errors, last.errors), (250, 0));
        assert_eq!(last.status, Status::NotMeasured);
        assert_eq!(levels.over_bound[0].status, Status::Pass, "the 10 % step");
        for text in [
            "0, 0, 0 shed; 0, 0, 0 failed;",
            "the load generator could not open 0, 1250, 0 connections over the bound and 0, 0, \
             0 at it on its own side (infrastructure, not the engine's; not counted as failed)",
        ] {
            assert!(h6.measured.contains(text), "{text}: {}", h6.measured);
        }

        // Listed as an infrastructure failure, the run kept with its figures,
        // and noted; nothing says a session could not connect.
        let failure = load_generator_failure(&runs[3]).unwrap();
        assert!(
            failure.starts_with(&format!(
                "the load generator could not open 1250 connections on its own side (first: \
                 {BIND_98})"
            )),
            "{failure}"
        );
        let (mut kept, mut failures) = (Vec::new(), Vec::new());
        keep(
            Ok(runs[3].clone()),
            "over the bound, round 2",
            &mut kept,
            &mut failures,
        );
        keep(
            Ok(runs[1].clone()),
            "over the bound, round 1",
            &mut kept,
            &mut failures,
        );
        assert_eq!(kept.len(), 2);
        assert_eq!(failures, [format!("over the bound, round 2: {failure}")]);
        let notes = run_notes(&runs);
        assert_eq!(
            notes,
            [format!(
                "OverBound round 2 (Http1): infrastructure: {failure}"
            )]
        );

        // More sessions connected than the bound, or one refused at the
        // bound: only the engine can do that, so H6 fails with the bind
        // failures too.
        let mut over = runs.clone();
        over[3].connected = CONNECTION_BOUND + 1;
        assert_eq!(bound_judged(&over).1.status, Status::Fail);
        let mut at = runs.clone();
        at[2].connect_refused = 1;
        assert_eq!(bound_judged(&at).1.status, Status::Fail);

        // A session past the bound that timed out instead of being refused:
        // the engine's failure, which fails H6 with the bind failures too.
        runs[3].connect_errors = 1;
        let (_, h6) = bound_judged(&runs);
        assert_eq!(h6.status, Status::Fail, "{}", h6.measured);
        assert!(h6.measured.contains("0, 1, 0 failed;"), "{}", h6.measured);
        runs[3].load_generator = LoadGeneratorErrors::default();
        runs[3].steps[1].load_generator_errors = 0;
        let (_, h6) = bound_judged(&runs);
        assert_eq!(h6.status, Status::Fail, "{}", h6.measured);
        assert!(
            !h6.measured.contains("load generator could not"),
            "{}",
            h6.measured
        );
    }

    /// #184: a step the load generator could not send all of (some of its
    /// connections failed to bind) is not measured, flat or not; with an
    /// error of the engine's as well, it is judged as ever.
    #[test]
    fn a_step_short_of_its_load_is_not_measured_unless_the_engine_erred() {
        let mut r = record(
            point(1.0, 1.0, 1.0),
            vec![at(10, 100.0, 200.0, 1.0), at(20, 100.0, 200.0, 1.0)],
        );
        assert_eq!(levels(&[&r], &[])[1].status, Status::Pass);
        r.steps[1].load_generator_errors = 5;
        let short = levels(&[&r], &[]);
        assert_eq!(
            (short[0].status, short[1].status),
            (Status::Pass, Status::NotMeasured)
        );
        assert!(short_of_load(&short[1]));
        r.steps[1].shed = 1;
        assert_eq!(levels(&[&r], &[])[1].status, Status::Fail, "a shed");
        (r.steps[1].shed, r.steps[1].errors) = (0, 1);
        assert_eq!(levels(&[&r], &[])[1].status, Status::Fail, "an error");
    }

    /// Three rounds of a run at exactly the bound and one over it (100
    /// sessions over, all refused), the steps 10 % and 100 %. Both 10 %
    /// steps have p99 10,000 µs and connector p99 2,000 µs; at 100 %, the run
    /// at the bound has `at_100` and the run over it `over_100`, each (p99,
    /// connector p99).
    fn bound_rounds(at_100: (f64, f64), over_100: (f64, f64)) -> Vec<RunRecord> {
        (1..=3)
            .flat_map(|round| {
                let run = |kind, sessions, refused, (p99, connector)| RunRecord {
                    kind,
                    round,
                    sessions,
                    connected: CONNECTION_BOUND,
                    connect_refused: refused,
                    ..record(
                        point(1.0, 1.0, 1.0),
                        vec![
                            at(10, 3_000.0, 10_000.0, 2_000.0),
                            at(100, 3_000.0, p99, connector),
                        ],
                    )
                };
                [
                    run(RunKind::AtBound, CONNECTION_BOUND, 0, at_100),
                    run(RunKind::OverBound, CONNECTION_BOUND + 100, 100, over_100),
                ]
            })
            .collect()
    }

    /// The levels and the H6 verdict of `runs`, as a report judges them.
    fn bound_judged(runs: &[RunRecord]) -> (Levels, Verdict) {
        let levels = Levels {
            over_bound: levels(&of_kind(runs, RunKind::OverBound), runs),
            at_bound: levels(&of_kind(runs, RunKind::AtBound), runs),
            ..Levels::default()
        };
        let h6 = targets(runs, &levels, 50_000, CONNECTION_BOUND + 100, true)
            .into_iter()
            .find(|v| v.target == "H6")
            .unwrap();
        (levels, h6)
    }

    /// spec 02 H6 as Paul adopted it (#176): the connected sessions' p99
    /// over the bound against the same round's run at the bound, H2's
    /// 105 %. 102.5 % passes, though it is 410 % of the 10 % step (kept as
    /// a reference column, which the old judge read as backend-bound); 120 %
    /// fails with the connector flat, and is backend-bound with the
    /// connector's p99 up 12.5 % between the pair.
    #[test]
    fn h6_is_judged_against_the_run_at_the_bound_paired_within_rounds() {
        let runs = bound_rounds((40_000.0, 8_000.0), (41_000.0, 8_080.0));
        let (levels, h6) = bound_judged(&runs);
        let last = levels.over_bound.last().unwrap();
        let p99 = last.p99_vs_at_bound_pct.as_ref().unwrap();
        assert_eq!(p99.per_round, [102.5, 102.5, 102.5]);
        assert_eq!((p99.median, p99.within), (102.5, 3));
        assert_eq!(
            last.connector_p99_vs_at_bound_pct.as_ref().unwrap().median,
            101.0
        );
        assert_eq!(last.p99_vs_light_pct.as_ref().unwrap().median, 410.0);
        assert_eq!(judge(last), Status::BackendBound, "the old judge's reading");
        assert_eq!(last.status, Status::Pass);
        assert_eq!(last.refused, 0, "no step refused anything in these runs");
        assert_eq!(h6.status, Status::Pass);
        for text in [
            "the connected sessions' p99 at the last step 102.5 % of the same round's run at the \
             bound (3 of 3 rounds within; median 41000 us against 40000 us)",
            "for reference, against the 10 % step: p99 410 %",
            "at the bound with no extra sessions, per run (3 run(s)): 65536, 65536, 65536 \
             connected, 0, 0, 0 refused",
        ] {
            assert!(h6.measured.contains(text), "{text}: {}", h6.measured);
        }
        assert!(
            h6.spread
                .starts_with("p99 at the last step against the run at the bound: 102.5 %"),
            "{}",
            h6.spread
        );
        assert!(
            levels
                .at_bound
                .iter()
                .all(|l| l.p99_vs_at_bound_pct.is_none())
        );

        let (levels, h6) = bound_judged(&bound_rounds((40_000.0, 8_000.0), (48_000.0, 8_080.0)));
        assert_eq!(levels.over_bound[1].status, Status::Fail);
        assert_eq!(h6.status, Status::Fail, "{}", h6.measured);

        let (_, h6) = bound_judged(&bound_rounds((40_000.0, 8_000.0), (48_000.0, 9_000.0)));
        assert_eq!(h6.status, Status::BackendBound, "{}", h6.measured);

        // One round of three over 105 %: the median passes, the rounds do not.
        let mut one_round_up = bound_rounds((40_000.0, 8_000.0), (41_000.0, 8_000.0));
        one_round_up[3].steps[1].p99_us = Some(44_000.0);
        let (levels, _) = bound_judged(&one_round_up);
        let p99 = levels.over_bound[1].p99_vs_at_bound_pct.clone().unwrap();
        assert_eq!((p99.median, p99.within), (102.5, 2));
        assert_eq!(levels.over_bound[1].status, Status::Fail);

        // A shed request is not H2's latency, whatever the ratio.
        let mut shed = bound_rounds((40_000.0, 8_000.0), (41_000.0, 8_080.0));
        shed[1].steps[1].shed = 1;
        assert_eq!(bound_judged(&shed).1.status, Status::Fail);

        // A round whose run at the bound was lost has no pair, and counts as
        // not within: 2 rounds within of the 3 run do not pass ("Paired").
        let mut lost = runs.clone();
        lost.remove(2);
        let (levels, h6) = bound_judged(&lost);
        let p99 = levels.over_bound[1].p99_vs_at_bound_pct.clone().unwrap();
        assert_eq!((p99.per_round.len(), p99.within), (2, 2));
        assert_eq!(h6.status, Status::Fail);

        // Planned with runs at the bound, none made: H6 is not judged, never
        // judged against the 10 % step instead.
        let over_only: Vec<RunRecord> = runs
            .into_iter()
            .filter(|r| r.kind == RunKind::OverBound)
            .collect();
        let levels = Levels {
            over_bound: levels_judged(&of_kind(&over_only, RunKind::OverBound), &over_only, true),
            ..Levels::default()
        };
        assert_eq!(levels.over_bound[1].status, Status::NotMeasured);
        let h6 = targets(&over_only, &levels, 50_000, CONNECTION_BOUND + 100, true)
            .into_iter()
            .find(|v| v.target == "H6")
            .unwrap();
        assert_eq!(h6.status, Status::NotMeasured);
        assert!(h6.measured.contains("none was made"), "{}", h6.measured);
    }

    /// The run at the bound must hold exactly the bound's sessions: one
    /// refused or failed there is not a baseline, and H6 fails.
    #[test]
    fn h6_fails_when_the_run_at_the_bound_lost_a_session() {
        let pass = level_at(100, 1000.0, Status::Pass);
        let runs = bound_rounds((1.0, 1.0), (1.0, 1.0));
        let refs: Vec<&RunRecord> = runs.iter().collect();
        assert_eq!(h6_status(&refs, Some(&pass)), Status::Pass);
        let mut refused = runs.clone();
        (refused[0].connected, refused[0].connect_refused) = (CONNECTION_BOUND - 1, 1);
        let mut failed = runs.clone();
        (failed[0].connected, failed[0].connect_errors) = (CONNECTION_BOUND - 1, 1);
        for broken in [refused, failed] {
            let refs: Vec<&RunRecord> = broken.iter().collect();
            assert_eq!(h6_status(&refs, Some(&pass)), Status::Fail);
        }
        let at_only: Vec<&RunRecord> = runs.iter().filter(|r| r.kind == RunKind::AtBound).collect();
        assert_eq!(h6_status(&at_only, Some(&pass)), Status::NotMeasured);
    }

    /// Where end to end went at one step (#181), p50 and p99 in µs.
    #[derive(Clone, Copy)]
    struct Split {
        engine_server: (f64, f64),
        outside_server: (f64, f64),
        send_lag: (f64, f64),
    }

    /// Sets the 100 % step of each run of `runs` to `at` for the runs at the
    /// bound and `over` for the others; the root span is the engine's time
    /// plus a 1,000 µs connector round trip.
    fn split_at_100(runs: &mut [RunRecord], at: Split, over: Split) {
        for r in runs {
            let split = if r.kind == RunKind::AtBound { at } else { over };
            let step = &mut r.steps[1];
            (step.engine_server_p50_us, step.engine_server_p99_us) =
                (Some(split.engine_server.0), Some(split.engine_server.1));
            step.server_total_p99_us = Some(split.engine_server.1 + 1_000.0);
            (step.outside_server_p50_us, step.outside_server_p99_us) =
                (Some(split.outside_server.0), Some(split.outside_server.1));
            (step.send_lag_p50_us, step.send_lag_p99_us) =
                (Some(split.send_lag.0), Some(split.send_lag.1));
        }
    }

    /// The engine's server-side total less the connector round trip, end to
    /// end less that total and the send lag are paired with the run at the
    /// bound like the connector's p99, per round (#181). With the send lag
    /// within 105 % of the run at the bound's, they judge nothing: the
    /// levels' statuses and H6's status are those of the same runs without
    /// them, and H6's text says the send-lag rule (#183) did not void the
    /// step where it said the rule could not apply.
    #[test]
    fn the_split_of_end_to_end_is_paired_with_the_run_at_the_bound_and_judges_nothing_in_105() {
        for (at_100, over_100) in [
            ((40_000.0, 8_000.0), (41_000.0, 8_080.0)),
            ((40_000.0, 8_000.0), (48_000.0, 8_080.0)),
            ((40_000.0, 8_000.0), (48_000.0, 9_000.0)),
        ] {
            let plain = bound_rounds(at_100, over_100);
            let mut split = plain.clone();
            split_at_100(
                &mut split,
                Split {
                    engine_server: (500.0, 1_000.0),
                    outside_server: (2_000.0, 30_000.0),
                    send_lag: (20.0, 50.0),
                },
                Split {
                    engine_server: (600.0, 4_000.0),
                    outside_server: (2_100.0, 36_000.0),
                    send_lag: (21.0, 52.0),
                },
            );
            let ((plain_levels, plain_h6), (levels, h6)) =
                (bound_judged(&plain), bound_judged(&split));
            let statuses =
                |l: &Levels| -> Vec<Status> { l.over_bound.iter().map(|l| l.status).collect() };
            assert_eq!(statuses(&levels), statuses(&plain_levels));
            assert_eq!(h6.status, plain_h6.status);
            assert_eq!(
                h6.measured,
                plain_h6.measured.replace(
                    SEND_LAG_CANNOT_APPLY,
                    "the load generator's send lag p99 at the last step 104 % of the run at the \
                     bound's (3 of 3 rounds within; median 52 us against 50 us): within 105 %, \
                     so the send-lag rule does not void the step"
                )
            );
            assert_eq!(
                h6.spread,
                plain_h6.spread.replace(
                    "; for reference",
                    "; send lag p99 against the run at the bound: 104 % to 104 % over 3 rounds, \
                     3 within; for reference"
                )
            );

            let last = levels.over_bound.last().unwrap();
            let ratio = |p: Option<&Paired>| p.map(|p| (p.per_round.clone(), p.median));
            assert_eq!(
                ratio(last.engine_server_p50_vs_at_bound_pct.as_ref()),
                Some((vec![120.0; 3], 120.0))
            );
            assert_eq!(
                ratio(last.engine_server_p99_vs_at_bound_pct.as_ref()),
                Some((vec![400.0; 3], 400.0))
            );
            assert_eq!(
                ratio(last.outside_server_p99_vs_at_bound_pct.as_ref()),
                Some((vec![120.0; 3], 120.0))
            );
            assert_eq!(
                ratio(last.send_lag_p99_vs_at_bound_pct.as_ref()),
                Some((vec![104.0; 3], 104.0))
            );
            assert_eq!(
                ratio(last.outside_server_p50_vs_at_bound_pct.as_ref()),
                Some((vec![105.0; 3], 105.0))
            );
            assert_eq!(
                ratio(last.send_lag_p50_vs_at_bound_pct.as_ref()),
                Some((vec![105.0; 3], 105.0))
            );
            assert_eq!(
                (last.send_lag_p50_us, last.send_lag_p99_us),
                (Some(21.0), Some(52.0))
            );
            // Each round's figures, in the order of the runs, at and over.
            let rounds: Vec<(usize, Option<f64>, Option<f64>)> = last
                .time_per_round
                .iter()
                .map(|t| (t.round, t.engine_server_p99_us, t.server_total_p99_us))
                .collect();
            assert_eq!(
                rounds,
                [1_usize, 2, 3].map(|r| (r, Some(4_000.0), Some(5_000.0)))
            );
            assert_eq!(last.time_per_round[0].p99_us, Some(over_100.0));
            assert_eq!(last.time_per_round[0].connector_p99_us, Some(over_100.1));
            let at_last = levels.at_bound.last().unwrap();
            assert_eq!(at_last.time_per_round.len(), 3);
            assert_eq!(
                at_last.time_per_round[2].engine_server_p99_us,
                Some(1_000.0)
            );
            assert!(at_last.engine_server_p99_vs_at_bound_pct.is_none());
            // The 10 % steps had no such figures.
            assert!(levels.over_bound[0].time_per_round.is_empty());
            assert!(
                levels.over_bound[0]
                    .engine_server_p99_vs_at_bound_pct
                    .is_none()
            );
        }
    }

    /// spec 02 H6's send-lag rule (#183): a step whose load generator's send
    /// lag p99 rose past 105 % of the run at the bound's is not measured, in
    /// each case the old rule would judge it (pass, fail, backend-bound), so
    /// a step is backend-bound only when the connector's p99 rose and the
    /// send lag did not. At exactly 105 % the step is judged as before.
    #[test]
    fn h6_is_not_measured_when_the_load_generator_fell_behind() {
        let at = Split {
            engine_server: (500.0, 1_000.0),
            outside_server: (2_000.0, 30_000.0),
            send_lag: (20.0, 50.0),
        };
        for (over_100, old) in [
            ((41_000.0, 8_080.0), Status::Pass),
            ((48_000.0, 8_080.0), Status::Fail),
            ((48_000.0, 9_000.0), Status::BackendBound),
        ] {
            let lagged = |p99: f64| {
                let mut runs = bound_rounds((40_000.0, 8_000.0), over_100);
                let send_lag = (20.0, p99);
                split_at_100(&mut runs, at, Split { send_lag, ..at });
                bound_judged(&runs)
            };
            let (levels, h6) = lagged(75.0);
            let last = levels.over_bound.last().unwrap();
            assert!(send_lag_rose(last));
            assert_eq!(last.status, Status::NotMeasured, "was {old:?}");
            assert_eq!(h6.status, Status::NotMeasured, "{}", h6.measured);
            assert!(
                h6.measured.contains(
                    "the load generator's send lag p99 at the last step 150 % of the run at the \
                     bound's (0 of 3 rounds within; median 75 us against 50 us): past 105 %, so \
                     the step is not measured (the load generator, not the node, fell behind)"
                ),
                "{}",
                h6.measured
            );
            assert!(
                h6.spread
                    .contains("send lag p99 against the run at the bound: 150 %")
            );

            let (levels, h6) = lagged(52.5);
            let last = levels.over_bound.last().unwrap();
            assert_eq!(
                last.send_lag_p99_vs_at_bound_pct.as_ref().map(|p| p.median),
                Some(105.0)
            );
            assert!(!send_lag_rose(last));
            assert_eq!((last.status, h6.status), (old, old), "{}", h6.measured);
        }
        // A report with no send lag (made before #181): the rule cannot apply.
        let (levels, h6) = bound_judged(&bound_rounds((40_000.0, 8_000.0), (48_000.0, 9_000.0)));
        assert!(!send_lag_rose(levels.over_bound.last().unwrap()));
        assert_eq!(h6.status, Status::BackendBound);
        assert!(
            h6.measured.contains(SEND_LAG_CANNOT_APPLY),
            "{}",
            h6.measured
        );
    }

    /// #183's report, judged again with #184's rules: its run capped
    /// TIME_WAIT by hand and had no load generator failure, so every level
    /// and target keeps its verdict, H6 says nothing of the load generator's
    /// connections, and nothing is listed as infrastructure.
    #[test]
    fn the_h6_report_of_183_is_judged_again_to_the_same_verdicts() {
        let text = include_str!(
            "../../../docs/adr/0020/as-built/183-send-lag-rule-and-refused-sessions-apart.json"
        );
        let file: serde_json::Value = serde_json::from_str(text).unwrap();
        let mut report: FleetReport = serde_json::from_value(file["report"].clone()).unwrap();
        assert!(report.time_wait.is_none(), "made before #184");
        let (old_levels, old_targets) = (report.levels.clone(), report.targets.clone());
        judge_runs(&mut report);
        let changes = verdict_changes(&old_levels, &old_targets, &report.levels, &report.targets);
        assert!(!changes.is_empty());
        assert!(
            changes.iter().all(|c| c.ends_with("(same)")),
            "{changes:#?}"
        );
        assert!(report.runs.iter().all(|r| r.load_generator.is_empty()));
        assert!(report.run_notes.is_empty(), "{:?}", report.run_notes);
        assert!(report.infrastructure_failures.is_empty());
        let h6 = report.targets.iter().find(|v| v.target == "H6").unwrap();
        assert_eq!(h6.status, Status::Fail);
        assert!(h6.measured.contains("0, 0, 0 failed;"), "{}", h6.measured);
        assert!(
            !h6.measured.contains("load generator could not"),
            "{}",
            h6.measured
        );
    }

    /// #181's report, judged again under the send-lag rule (#183): its send
    /// lag rose to 917.8 % of the run at the bound's at 100 % (598.1 % at
    /// 10 %), so both steps over the bound and H6 are not measured, where
    /// they were a fail, backend-bound and backend-bound. Nothing else
    /// changes.
    #[test]
    fn the_h6_report_of_181_is_judged_again_not_measured_by_the_send_lag_rule() {
        let text =
            include_str!("../../../docs/adr/0020/as-built/181-where-the-over-bound-p99-goes.json");
        let file: serde_json::Value = serde_json::from_str(text).unwrap();
        let mut report: FleetReport = serde_json::from_value(file["report"].clone()).unwrap();
        let (old_levels, old_targets) = (report.levels.clone(), report.targets.clone());
        judge_runs(&mut report);
        let changes = verdict_changes(&old_levels, &old_targets, &report.levels, &report.targets);
        let changed: Vec<&str> = changes
            .iter()
            .filter(|c| !c.ends_with("(same)"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            changed,
            [
                "over the bound 10 %: Fail -> NotMeasured (changed)",
                "over the bound 100 %: BackendBound -> NotMeasured (changed)",
                "H6: BackendBound -> NotMeasured (changed)",
            ]
        );
        let last = report.levels.over_bound.last().unwrap();
        assert_eq!(
            last.send_lag_p99_vs_at_bound_pct.as_ref().map(|p| p.median),
            Some(917.8)
        );
        assert_eq!(
            last.p99_vs_at_bound_pct.as_ref().map(|p| p.median),
            Some(705.6)
        );
        let h6 = report.targets.iter().find(|v| v.target == "H6").unwrap();
        for text in [
            "the load generator's send lag p99 at the last step 917.8 % of the run at the bound's \
             (0 of 3 rounds within;",
            "past 105 %, so the step is not measured (the load generator, not the node, fell \
             behind)",
        ] {
            assert!(h6.measured.contains(text), "{text}: {}", h6.measured);
        }
        // Every level now gives its send lag, at the bound too.
        assert!(
            report
                .levels
                .at_bound
                .iter()
                .chain(&report.levels.over_bound)
                .all(|l| l.send_lag_p99_us.is_some())
        );
    }

    /// Every level gives the load generator's send lag beside its latency
    /// (#183), in the report and in its line of the summary on stderr.
    #[test]
    fn every_level_gives_its_send_lag_in_the_report_and_the_summary() {
        let mut step = at(10, 1_000.0, 2_000.0, 1_500.0);
        (step.send_lag_p50_us, step.send_lag_p99_us) = (Some(950.0), Some(1_920.0));
        let runs = rounds(&point(1.0, 1.0, 1.0), &[step]);
        let refs: Vec<&RunRecord> = runs.iter().collect();
        let l = levels(&refs, &runs).remove(0);
        assert_eq!(
            (l.send_lag_p50_us, l.send_lag_p99_us),
            (Some(950.0), Some(1_920.0))
        );
        assert!(
            level_line("one node", &l).starts_with(
                "one node 10 % (100 req/s, 1000 connections): goodput 0 req/s, p50 1000 us, p99 \
                 2000 us (send lag p50 950 us, p99 1920 us); against the 10 % step"
            ),
            "{}",
            level_line("one node", &l)
        );
        let plain = levels(
            &[&record(point(1.0, 1.0, 1.0), vec![at(10, 1.0, 1.0, 1.0)])],
            &[],
        );
        assert!(level_line("one node", &plain[0]).contains("(send lag p50 n/a, p99 n/a)"));
    }

    /// H6's refused sessions are sent apart (#183): a one-node run over the
    /// bound becomes the bound's sessions at their share of the rate (the run
    /// at the bound's), and the rest from session 65,536 at the rest of the
    /// rate, each at the same rate per session, on the second node's core,
    /// from the address after the connected sessions' own.
    #[test]
    fn a_run_over_the_bound_sends_its_refused_sessions_apart_on_the_second_node_s_core() {
        let apart = refused_apart(RunKind::OverBound, 1, 72_090, 1_011.0, "1", 3).unwrap();
        assert_eq!(
            apart,
            RefusedApart {
                cores: "1".into(),
                first_session: CONNECTION_BOUND,
                sessions: 6_554,
                stated_rps: 91.9,
                source_address: "127.0.0.4".parse().unwrap(),
                connected_sessions: CONNECTION_BOUND,
                connected_rps: 919.1,
            }
        );
        let per_session = |rate: f64, sessions: u64| rate / sessions as f64;
        let whole = per_session(1_011.0, 72_090);
        for (rate, sessions) in [(919.1, 65_536), (91.9, 6_554)] {
            assert!((per_session(rate, sessions) - whole).abs() / whole < 1e-3);
        }
        assert!(refused_apart(RunKind::AtBound, 1, CONNECTION_BOUND, 919.1, "1", 3).is_none());
        assert!(refused_apart(RunKind::OverBound, 2, 72_090, 1_011.0, "1", 3).is_none());
        assert!(refused_apart(RunKind::OverBound, 1, CONNECTION_BOUND, 1_011.0, "1", 3).is_none());

        let passes = bound_passes(1, 1_011.0, 72_090, &[10, 100]);
        let pass = &passes[1];
        assert_eq!(pass.kind, RunKind::OverBound);
        let args = refused_args(&apart, pass, 20, "http://localhost:3000", Path::new("sync"));
        let text = args.join(" ");
        for part in [
            "--open-loop --url http://localhost:3000",
            "--sessions 6554",
            "--rate 91.9",
            "--steps 10,100",
            "--step-seconds 20",
            "--http http1",
            "--idle-seconds 0",
            "--source-address 127.0.0.4",
            "--skip-role-check",
            "--first-session 65536",
            "--follow sync",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("--stages-one-in"), "{text}");
    }

    /// The refused sessions' run is added into the run over the bound (#183):
    /// H6 then reads the run as it read one child run with every session.
    #[test]
    fn the_refused_sessions_run_is_added_into_the_run_over_the_bound() {
        let mut connected = record(
            point(1.0, 1.0, 1.0),
            vec![
                at(10, 900.0, 2_000.0, 1_000.0),
                at(100, 950.0, 5_300.0, 3_300.0),
            ],
        );
        (connected.kind, connected.sessions, connected.stated_rps) =
            (RunKind::OverBound, CONNECTION_BOUND, 919.1);
        connected.connected = CONNECTION_BOUND;
        connected.steps[0].offered_rps = 91.9;
        connected.steps[1].offered_rps = 919.1;
        connected.files = vec!["overbound-r1-loaded.json".into()];
        let step = |percent: u32, offered: f64, refused: u64| {
            serde_json::json!({
                "percent": percent, "offered_rps": offered, "seconds": 20,
                "scheduled": refused, "requests": 0, "errors": 0, "error_samples": [],
                "shed": 0, "refused": refused, "goodput_rps": 0.0, "connections_open": 0,
                "reconnects": refused,
            })
        };
        let refused = |steps: serde_json::Value| -> crate::open_loop::OpenLoopReport {
            serde_json::from_value(serde_json::json!({
                "sessions": 6_554, "first_session": 65_536, "http": "http1",
                "stated_rps": 91.9, "rate_per_session_at_100": 0.014, "roles": [],
                "endpoints_pct": {}, "source_addresses": ["127.0.0.4"],
                "source_addresses_needed": 1, "ports_per_address": 28_232,
                "warmup": {"requests": 0, "errors": 0, "shed": 0, "error_samples": []},
                "connect": {
                    "connected": 0, "errors": 0, "shed": 0, "refused": 6_554,
                    "error_samples": [], "elapsed_s": 1.2, "connections_open": 0
                },
                "steps": steps, "errors": 0
            }))
            .unwrap()
        };
        let apart = refused_apart(RunKind::OverBound, 1, 72_090, 1_011.0, "1", 3).unwrap();
        let both = with_refused_apart(
            connected.clone(),
            apart.clone(),
            &refused(serde_json::json!([
                step(10, 9.2, 175),
                step(100, 91.9, 1_862)
            ])),
            "overbound-r1-refused.json".into(),
        )
        .unwrap();
        assert_eq!(
            (
                both.sessions,
                both.stated_rps,
                both.connected,
                both.connect_refused
            ),
            (72_090, 1_011.0, CONNECTION_BOUND, 6_554)
        );
        let counts: Vec<(f64, u64, u64)> = both
            .steps
            .iter()
            .map(|p| (p.offered_rps, p.refused, p.reconnects))
            .collect();
        assert_eq!(counts, [(101.1, 175, 175), (1_011.0, 1_862, 1_862)]);
        assert_eq!(
            both.steps[1].p99_us,
            Some(5_300.0),
            "the connected sessions' p99"
        );
        assert_eq!(
            both.files,
            ["overbound-r1-loaded.json", "overbound-r1-refused.json"]
        );
        assert_eq!(both.refused_apart.as_ref(), Some(&apart));
        let pass = level_at(100, 1_011.0, Status::Pass);
        assert_eq!(h6_status(&[&both], Some(&pass)), Status::Pass);

        // #184: the refused sessions' run's own failures to bind are added
        // in too, apart from the errors, and leave H6 not measured.
        let mut short = refused(serde_json::json!([
            step(10, 9.2, 175),
            step(100, 91.9, 1_862)
        ]));
        let bind = LoadGeneratorErrors {
            count: 3,
            samples: vec![BIND_98.replace("127.0.0.1", "127.0.0.4")],
        };
        short.connect.load_generator = bind.clone();
        short.steps[1].load_generator = LoadGeneratorErrors { count: 2, ..bind };
        let both =
            with_refused_apart(connected.clone(), apart.clone(), &short, String::new()).unwrap();
        assert_eq!((both.load_generator.count, both.connect_errors), (5, 0));
        let short_steps: Vec<u64> = both.steps.iter().map(|p| p.load_generator_errors).collect();
        assert_eq!(short_steps, [0, 2]);
        assert_eq!(h6_status(&[&both], Some(&pass)), Status::NotMeasured);

        let other_steps = refused(serde_json::json!([step(100, 91.9, 1_862)]));
        assert!(with_refused_apart(connected, apart, &other_steps, String::new()).is_err());
    }

    /// Only H6's pair keeps each round's split (#181); the other runs' levels
    /// do not, though their steps have it.
    #[test]
    fn only_the_runs_at_and_over_the_bound_keep_each_round_s_split() {
        let mut steps = vec![at(10, 1.0, 1.0, 1.0)];
        steps[0].engine_server_p99_us = Some(500.0);
        steps[0].send_lag_p99_us = Some(50.0);
        let one_node = record(point(1.0, 1.0, 1.0), steps.clone());
        assert!(levels(&[&one_node], &[])[0].time_per_round.is_empty());
        let at_bound = RunRecord {
            kind: RunKind::AtBound,
            ..record(point(1.0, 1.0, 1.0), steps)
        };
        assert_eq!(levels(&[&at_bound], &[])[0].time_per_round.len(), 1);
    }

    /// A step's split of end to end (#181) comes from its stages and its
    /// send lag, and a step with no stages has none.
    #[test]
    fn a_point_carries_where_its_step_s_time_went() {
        let latency = |p50: f64, p99: f64| {
            serde_json::json!({
                "min": 1.0, "mean": p50, "p50": p50, "p95": p99, "p99": p99, "p99_9": p99,
                "max": p99,
            })
        };
        let step = |stages: bool| -> StepReport {
            let mut json = serde_json::json!({
                "percent": 100, "offered_rps": 10.0, "seconds": 1, "scheduled": 10,
                "requests": 10, "errors": 0, "error_samples": [], "shed": 0,
                "latency_us": latency(3_000.0, 9_000.0), "goodput_rps": 10.0,
                "connections_open": 1, "reconnects": 0,
                "send_lag_us": latency(20.0, 90.0),
            });
            if stages {
                json["stages"] = serde_json::json!({
                    "one_in": 1, "traced": 10, "complete": 10,
                    "connector_round_trip_us": latency(1_000.0, 2_000.0),
                    "engine_overhead_us": latency(2_000.0, 7_000.0),
                    "server_total_us": latency(1_500.0, 4_000.0),
                    "engine_server_us": latency(500.0, 2_000.0),
                    "outside_server_us": latency(1_500.0, 5_000.0),
                });
            }
            serde_json::from_value(json).unwrap()
        };
        let p = Point::of(&step(true));
        assert_eq!(
            (p.server_total_p50_us, p.server_total_p99_us),
            (Some(1_500.0), Some(4_000.0))
        );
        assert_eq!(
            (p.engine_server_p50_us, p.engine_server_p99_us),
            (Some(500.0), Some(2_000.0))
        );
        assert_eq!(
            (p.outside_server_p50_us, p.outside_server_p99_us),
            (Some(1_500.0), Some(5_000.0))
        );
        assert_eq!(
            (p.send_lag_p50_us, p.send_lag_p99_us),
            (Some(20.0), Some(90.0))
        );
        let p = Point::of(&step(false));
        assert_eq!(
            (p.engine_server_p99_us, p.server_total_p99_us),
            (None, None)
        );
        assert_eq!(p.send_lag_p99_us, Some(90.0));
    }

    /// #176's report, made before the split of end to end (#181), judged
    /// again: every level and target keeps its verdict, and its levels have
    /// no split. It has no send lag, so the send-lag rule (#183) cannot apply,
    /// and H6's text says so where it said nothing of it.
    #[test]
    fn the_h6_report_of_176_is_judged_again_to_the_same_verdicts() {
        let text = include_str!(
            "../../../docs/adr/0020/as-built/176-h6-against-the-run-at-the-bound.json"
        );
        let file: serde_json::Value = serde_json::from_str(text).unwrap();
        let mut report: FleetReport = serde_json::from_value(file["report"].clone()).unwrap();
        let (old_levels, old_targets) = (report.levels.clone(), report.targets.clone());
        judge_runs(&mut report);
        let changes = verdict_changes(&old_levels, &old_targets, &report.levels, &report.targets);
        assert!(!changes.is_empty());
        assert!(
            changes.iter().all(|c| c.ends_with("(same)")),
            "{changes:#?}"
        );
        let h6 = report.targets.iter().find(|v| v.target == "H6").unwrap();
        assert_eq!(h6.status, Status::BackendBound);
        let old_h6 = old_targets.iter().find(|v| v.target == "H6").unwrap();
        assert_eq!(
            h6.measured,
            old_h6.measured.replacen(
                "of it; for reference",
                &format!("of it; {SEND_LAG_CANNOT_APPLY}; for reference"),
                1
            )
        );
        assert_eq!(h6.spread, old_h6.spread);
        for l in report
            .levels
            .over_bound
            .iter()
            .chain(&report.levels.at_bound)
        {
            assert!(l.time_per_round.is_empty());
            assert!(l.engine_server_p99_vs_at_bound_pct.is_none());
        }
        let last = report.levels.over_bound.last().unwrap();
        assert_eq!(
            last.p99_vs_at_bound_pct.as_ref().map(|p| p.median),
            Some(1_223.6)
        );
    }

    /// #165's reports, made before the run at the bound, judged again: H6
    /// keeps its verdict against the 10 % step, and says why.
    #[test]
    fn reports_with_no_run_at_the_bound_still_judge_h6_against_the_light_step() {
        let text = include_str!("../../../docs/adr/0020/as-built/165-connection-bound.json");
        let builds: serde_json::Value = serde_json::from_str(text).unwrap();
        for (build, status) in [("before", Status::Fail), ("after", Status::BackendBound)] {
            let mut report: FleetReport = serde_json::from_value(builds[build].clone()).unwrap();
            let (old_levels, old_targets) = (report.levels.clone(), report.targets.clone());
            judge_runs(&mut report);
            assert!(report.levels.at_bound.is_empty());
            let (old, new) = (
                old_levels.over_bound.last().unwrap(),
                report.levels.over_bound.last().unwrap(),
            );
            assert!(new.p99_vs_at_bound_pct.is_none());
            assert_eq!(new.p99_vs_light_pct, old.p99_vs_light_pct);
            assert_eq!(new.status, old.status);
            let h6 = report.targets.iter().find(|v| v.target == "H6").unwrap();
            assert_eq!(h6.status, status, "{build}");
            assert!(
                h6.measured.contains("no run at the bound in this report"),
                "{}",
                h6.measured
            );
            // No send lag either (#183): the rule cannot apply, and says so.
            assert!(
                h6.measured.ends_with(&format!("; {SEND_LAG_CANNOT_APPLY}")),
                "{}",
                h6.measured
            );
            let changes =
                verdict_changes(&old_levels, &old_targets, &report.levels, &report.targets);
            let line = format!("H6: {status:?} -> {status:?} (same)");
            assert!(changes.contains(&line), "{line}: {changes:#?}");
        }
    }

    /// Both capacities ended on backend-bound steps, the pair's at 1.5
    /// times one node's: H5 and H1 are the backend's, not failures; H2a
    /// fails all the same, a capacity below the floor (spec 02).
    #[test]
    fn a_capacity_that_ended_on_the_backend_is_backend_bound_short_of_a_target() {
        let levels = Levels {
            one_node: vec![
                level_at(10, 100.0, Status::Pass),
                level_at(20, 200.0, Status::BackendBound),
            ],
            two_nodes: vec![
                level_at(10, 150.0, Status::Pass),
                level_at(20, 300.0, Status::BackendBound),
            ],
            ..Levels::default()
        };
        let verdict = |target: &str| {
            targets(&[], &levels, 50_000, 72_090, false)
                .into_iter()
                .find(|v| v.target == target)
                .unwrap()
        };
        assert_eq!(verdict("H5").status, Status::BackendBound);
        assert_eq!(verdict("H1").status, Status::BackendBound);
        assert_eq!(verdict("H2").status, Status::Pass);
        let h2a = verdict("H2a");
        assert_eq!(h2a.status, Status::Fail);
        assert!(h2a.measured.contains("backend-bound"), "{}", h2a.measured);

        let mut engine = levels.clone();
        engine.two_nodes[1].status = Status::Fail;
        engine.one_node[1].status = Status::Fail;
        let h5 = targets(&[], &engine, 50_000, 72_090, false)
            .into_iter()
            .find(|v| v.target == "H5")
            .unwrap();
        assert_eq!(h5.status, Status::Fail, "{}", h5.measured);
    }

    /// Each round's own C_rps: the top of its unbroken run of steps flat
    /// against its light step.
    #[test]
    fn a_rounds_capacity_is_its_last_flat_step_from_the_first() {
        let step = |percent: u32, p99: f64| at(percent, 100.0, p99, 1.0);
        let flat_then_up = record(
            point(1.0, 1.0, 1.0),
            vec![
                step(10, 100.0),
                step(20, 104.0),
                step(30, 120.0),
                step(40, 100.0),
            ],
        );
        let up_at_once = record(point(1.0, 1.0, 1.0), vec![step(100, 106.0)]);
        let light = step(10, 100.0);
        assert_eq!(
            round_capacity(&flat_then_up, own_light_step(&flat_then_up)),
            Ok(Some(20))
        );
        assert_eq!(round_capacity(&up_at_once, Some(&light)), Ok(None));
        assert_eq!(round_capacity(&up_at_once, None), Err(()));
        let mut light_failed = flat_then_up.clone();
        light_failed.steps[0].errors = 3;
        let mut no_light = flat_then_up.clone();
        no_light.steps.remove(0);
        assert_eq!(
            capacity_spread(&[&flat_then_up, &light_failed, &no_light], &[]),
            "C_rps per round: 20 %, none, no light-step figures"
        );
    }

    /// Back at 50 %, p99 against the same round's one-node 10 % step, not
    /// the overload round's own single-user pass: still up with the
    /// connector's p99 up too, H4 (g) is the backend's; with the connector
    /// flat, the engine's failure, though p99 equals single-user's.
    #[test]
    fn h4_g_is_judged_against_the_light_step() {
        let status = |settled: f64, connector: f64| {
            let mut all = rounds(&point(1.0, 1.0, 1.0), &[at(10, 100.0, 100.0, 100.0)]);
            for round in 1..=5 {
                let mut back = at(50, 100.0, settled, connector);
                back.settled_p99_us = Some(settled);
                let flat = at(100, 100.0, 100.0, 100.0);
                let mut r = record(
                    point(100.0, 300.0, 100.0),
                    vec![flat.clone(), flat.clone(), flat, back],
                );
                (r.kind, r.round) = (RunKind::Overload, round);
                all.push(r);
            }
            let overload = of_kind(&all, RunKind::Overload);
            overload_verdicts(&all, &levels(&overload, &all))
                .into_iter()
                .find(|v| v.target == "H4 (g)")
                .unwrap()
                .status
        };
        assert_eq!(status(300.0, 200.0), Status::BackendBound);
        assert_eq!(status(300.0, 100.0), Status::Fail);
        assert_eq!(status(104.0, 100.0), Status::Pass);
    }

    /// H4 (a) to (c) from what the 503s and the admitted requests said of
    /// admission control (#164): with none of it, (a) is not measured, or fails
    /// when requests failed (a build without admission control); with 503s
    /// that carry everything, all pass; a 503 without Retry-After fails (b),
    /// a slow one fails (c).
    #[test]
    fn h4_a_to_c_read_the_admission_headers() {
        let past = |wait_max: f64, answer: f64, without_retry_after: u64| {
            let mut p = point(100.0, 100.0, 100.0);
            p.shed = 10;
            p.shed_reasons = [
                ("queue_full".to_string(), 4),
                ("wait_timeout".to_string(), 6),
            ]
            .into_iter()
            .collect();
            p.shed_without_retry_after = without_retry_after;
            p.shed_answer_p99_us = Some(answer);
            p.shed_server_p99_us = Some(answer + 10_000.0);
            p.admitted_after_wait = 3;
            p.admission_wait_max_us = Some(wait_max);
            p
        };
        let statuses = |steps: Vec<Point>| {
            let runs: Vec<RunRecord> = (1..=5)
                .map(|round| {
                    let mut r = record(point(100.0, 100.0, 100.0), steps.clone());
                    (r.kind, r.round) = (RunKind::Overload, round);
                    r
                })
                .collect();
            let overload = of_kind(&runs, RunKind::Overload);
            let verdicts = overload_verdicts(&runs, &levels(&overload, &runs));
            ["H4 (a)", "H4 (b)", "H4 (c)"]
                .map(|target| verdicts.iter().find(|v| v.target == target).unwrap().status)
        };
        let c = point(100.0, 100.0, 100.0);
        let plain = || point(100.0, 100.0, 100.0);
        assert_eq!(
            statuses(vec![c.clone(), plain(), plain(), plain()]),
            [
                Status::NotMeasured,
                Status::NotMeasured,
                Status::NotMeasured
            ]
        );
        let mut timed_out = plain();
        timed_out.errors = 5;
        assert_eq!(
            statuses(vec![c.clone(), timed_out.clone(), timed_out, plain()])[..2],
            [Status::Fail, Status::Fail]
        );
        let good = past(9_000.0, 40.0, 0);
        assert_eq!(
            statuses(vec![c.clone(), good.clone(), good, plain()]),
            [Status::Pass, Status::Pass, Status::Pass]
        );
        let mut no_wait = past(0.0, 40.0, 0);
        (no_wait.admitted_after_wait, no_wait.admission_wait_max_us) = (0, None);
        assert_eq!(
            statuses(vec![c.clone(), no_wait.clone(), no_wait, plain()])[0],
            Status::NotMeasured
        );
        let bad = past(12_000.0, 1_500.0, 1);
        assert_eq!(
            statuses(vec![c, bad.clone(), bad, plain()]),
            [Status::Fail, Status::Fail, Status::Fail]
        );
    }

    #[test]
    fn errors_outside_the_engine_are_noted_and_steps_judged_against_the_light_step() {
        let mut single = point(1.0, 1.0, 1.0);
        (single.errors, single.p50_us, single.p99_us) = (12, None, None);
        single.error_samples = vec!["internal error".into()];
        let mut r = record(
            single,
            vec![at(10, 100.0, 200.0, 1.0), at(20, 110.0, 260.0, 1.0)],
        );
        (r.connect_errors, r.connected) = (3, 997);
        r.connect_error_samples = vec!["could not bind 127.0.0.1".into()];
        let notes = run_notes(std::slice::from_ref(&r));
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("12 errors") && notes[0].contains("left out of every ratio"));
        assert!(notes[1].contains("3 of 1000 sessions could not connect"));
        assert!(notes[1].contains("could not bind"));

        let levels = levels(&[&r], &[]);
        assert!(
            levels[1].p99_vs_single_pct.is_none(),
            "no single-user latency to pair with"
        );
        assert_eq!(levels[1].p99_vs_light_pct.as_ref().unwrap().median, 130.0);
        assert_eq!(levels[1].p50_vs_light_pct.as_ref().unwrap().median, 110.0);
        assert_eq!(levels[1].status, Status::Fail);
    }

    /// #135's first run, judged again: its measured figures stay, and the
    /// verdicts move to the 10 % step (#168's as-built note has the table).
    #[test]
    fn the_first_load_test_report_is_judged_again_against_the_light_step() {
        let text = include_str!("../../../docs/adr/0020/as-built/135-first-load-test.json");
        let mut report: FleetReport = serde_json::from_str(text).unwrap();
        assert_eq!(report.settings.light_pct, 0, "judged against single-user");
        let (old_levels, old_targets) = (report.levels.clone(), report.targets.clone());
        judge_runs(&mut report);
        assert_eq!(report.settings.light_pct, LIGHT_PCT);

        let one: Vec<Status> = report.levels.one_node.iter().map(|l| l.status).collect();
        assert_eq!(
            one[..4],
            [
                Status::Pass,
                Status::Pass,
                Status::BackendBound,
                Status::BackendBound
            ]
        );
        let thirty = &report.levels.one_node[2];
        let p99 = thirty.p99_vs_light_pct.as_ref().unwrap();
        assert_eq!((p99.median, p99.within), (103.7, 3));
        let connector = thirty.connector_p99_vs_light_pct.as_ref().unwrap();
        assert_eq!(connector.median, 105.8);
        assert_eq!(thirty.p99_vs_single_pct.as_ref().unwrap().median, 95.0);
        assert!(
            report
                .levels
                .one_node_http2
                .iter()
                .all(|l| l.status == Status::NotMeasured)
        );
        let overload = &report.levels.overload[0];
        assert_eq!(overload.light_from, Some(LightFrom::SameRoundOneNode));
        assert_eq!(
            report.levels.over_bound[0].light_from,
            Some(LightFrom::OneNodeMedian)
        );

        let h2 = report.targets.iter().find(|v| v.target == "H2").unwrap();
        assert!(
            h2.measured.starts_with("C_rps 674 req/s"),
            "{}",
            h2.measured
        );
        let changes = verdict_changes(&old_levels, &old_targets, &report.levels, &report.targets);
        for line in [
            "one node 20 %: Pass -> Pass (same)",
            "one node 30 %: Pass -> BackendBound (changed)",
            "one node, HTTP/2 50 %: BackendBound -> NotMeasured (changed)",
            "overload 100 %: Fail -> BackendBound (changed)",
            "H2: Pass -> Pass (same)",
        ] {
            assert!(changes.iter().any(|c| c == line), "{line}: {changes:#?}");
        }
    }

    fn memory(http: Http, zero: u64, per_session: f64) -> MemoryReport {
        let reading = crate::memory::Reading {
            at_s: 0.0,
            rss_bytes: zero,
            tcp: None,
        };
        MemoryReport {
            pid: 1,
            http,
            sessions: 1_000,
            idle_seconds: 5,
            zero_connections: reading.clone(),
            idle_sessions: reading,
            per_session_bytes: Some(per_session),
            budget_bytes: 16_384,
            within_budget: Some(true),
            idle_after_steps: None,
            per_session_after_bytes: None,
            growth_pct: None,
            growth_bytes: None,
        }
    }

    /// The cache adds 40 MB at zero connections (40,000 B a session over
    /// 1,000) and 500 B a session above it.
    #[test]
    fn the_full_token_cache_counts_its_fixed_cost_per_session_too() {
        let mut runs: Vec<RunRecord> = [80_000_000, 81_000_000, 79_000_000]
            .into_iter()
            .map(|zero| {
                let mut r = record(point(1.0, 1.0, 1.0), Vec::new());
                r.memory = Some(memory(Http::Http1, zero, 10_000.0));
                r
            })
            .collect();
        let mut full = record(point(1.0, 1.0, 1.0), Vec::new());
        full.kind = RunKind::TokenCacheFull;
        full.memory = Some(memory(Http::Http1, 120_000_000, 10_500.0));
        runs.push(full);
        let d = token_cache_full(&runs, Http::Http1).unwrap();
        assert_eq!(d.zero_connections_delta_bytes, Some(40_000_000.0));
        assert_eq!(d.fixed_per_session_bytes, Some(40_000.0));
        assert_eq!(d.total_per_session_bytes, Some(50_500.0));
        assert_eq!(d.default_per_session_bytes, Some(10_000.0));
        assert_eq!(d.delta_per_session_bytes, Some(40_500.0));
        assert!(token_cache_full(&runs, Http::Http2).is_none());
    }

    #[test]
    fn the_child_arguments_name_every_node_and_setting() {
        let urls = vec![
            "http://localhost:3000".to_string(),
            "http://localhost:3001".into(),
        ];
        let args = open_loop_args(
            &urls,
            20,
            &Overrides {
                sessions: Some(50_000),
                rate: Some(3_000.0),
                steps: vec![10, 20],
                step_seconds: Some(20),
                http: Some(Http::Http2),
                idle_seconds: Some(0),
                engine_pid: Some(7),
                skip_role_check: true,
                fill_token_cache: true,
                ..Overrides::default()
            },
        );
        let line = args.join(" ");
        assert_eq!(
            line,
            "--open-loop --url http://localhost:3000 --stages-one-in 20 --sessions 50000 \
             --rate 3000 --steps 10,20 --step-seconds 20 --http http2 --idle-seconds 0 \
             --skip-role-check --node-url http://localhost:3001 --fill-token-cache \
             --engine-pid 7"
        );
    }

    #[test]
    fn the_memory_passes_are_one_node_over_each_http_version_per_round() {
        let passes = memory_passes(2, 3_370.0, 50_000, &MEMORY_STEPS);
        let shape: Vec<_> = passes
            .iter()
            .map(|p| (p.kind, p.round, p.http, p.nodes, p.single))
            .collect();
        assert_eq!(
            shape,
            vec![
                (RunKind::OneNode, 1, Http::Http1, 1, false),
                (RunKind::OneNodeHttp2, 1, Http::Http2, 1, false),
                (RunKind::OneNode, 2, Http::Http1, 1, false),
                (RunKind::OneNodeHttp2, 2, Http::Http2, 1, false),
            ]
        );
        for pass in &passes {
            assert_eq!(pass.steps, [10, 30]);
            assert_eq!(pass.sessions, 50_000);
            assert!((pass.rate - 3_370.0).abs() < 1e-9);
            assert!(!pass.fill_token_cache);
        }
        // Two runs a round, within what the load test plans for.
        assert!(passes.len() as u64 <= planned_runs(2));
    }

    /// Each round pairs a run at exactly the bound with one over it, the
    /// order turned every round, each session sending at the same rate in
    /// both: #165's 1,011 req/s over 72,090 sessions is 919.1 over 65,536.
    #[test]
    fn the_bound_passes_pair_a_run_at_the_bound_with_one_over_it_in_each_round() {
        let passes = bound_passes(3, 1_011.0, 72_090, &[LIGHT_PCT, 100]);
        let shape: Vec<_> = passes
            .iter()
            .map(|p| (p.kind, p.round, p.sessions))
            .collect();
        let (bound, over) = (RunKind::AtBound, RunKind::OverBound);
        assert_eq!(
            shape,
            vec![
                (bound, 1, CONNECTION_BOUND),
                (over, 1, 72_090),
                (over, 2, 72_090),
                (bound, 2, CONNECTION_BOUND),
                (bound, 3, CONNECTION_BOUND),
                (over, 3, 72_090),
            ]
        );
        for pass in &passes {
            assert_eq!((pass.http, pass.nodes), (Http::Http1, 1));
            assert_eq!(pass.steps, [10, 100]);
            assert!(!pass.single && !pass.fill_token_cache);
            let rate = if pass.kind == bound { 919.1 } else { 1_011.0 };
            assert!((pass.rate - rate).abs() < 1e-9, "{}", pass.rate);
        }
        let per_session = |p: &Pass| p.rate / p.sessions as f64;
        assert!((per_session(&passes[0]) - per_session(&passes[1])).abs() < 1e-6);
        assert!(passes.len() as u64 <= planned_runs(3));
    }

    #[test]
    fn the_planned_runs_fit_the_fresh_values() {
        assert_eq!(planned_runs(5), 47);
        assert!(planned_runs(5) <= crate::draw::MAX_RUNS);
        assert!(planned_runs(8) > crate::draw::MAX_RUNS);
    }
}
