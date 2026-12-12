//! The JSON result. `run` and `bench` write the same shape: a [`Report`]
//! with one [`ProfileReport`] per profile run and one [`RunReport`] per
//! repetition. Latencies are in microseconds.

use std::collections::BTreeMap;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::load::Recorded;
use crate::stages::StagesReport;
use crate::stats::{Summary, median, spread_pct};
use crate::workload::{Cores, Kind, Phase, Request, User, Workload};

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub harness: String,
    pub workload: WorkloadInfo,
    pub stamp: Stamp,
    pub machine: Machine,
    pub started_at: String,
    pub finished_at: String,
    pub profiles: Vec<ProfileReport>,
    /// `run --open-loop` (and `bench --open-loop`): the sessions and the steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_loop: Option<crate::open_loop::OpenLoopReport>,
}

/// The settings every run of a report shares, with the requests in full, so
/// a report can be reproduced after its workload file has changed.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorkloadInfo {
    pub name: String,
    pub file: String,
    pub endpoint: String,
    pub requests: Vec<Request>,
    pub warmup: Phase,
    pub measure: Phase,
    /// The seed of the draws, when there are users or drawn variables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// The users requests are sent as (their JWT key is left out).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<User>,
}

impl WorkloadInfo {
    pub fn new(workload: &Workload, file: &str) -> Self {
        Self {
            name: workload.name.clone(),
            file: file.to_string(),
            endpoint: workload.endpoint.clone(),
            requests: workload.requests.clone(),
            warmup: workload.warmup,
            measure: workload.measure,
            seed: workload.draws().then_some(workload.seed),
            users: workload.users.clone(),
        }
    }
}

/// What the numbers were measured against.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stamp {
    /// The MokeQL commit the engine was built from.
    pub engine_commit: Option<String>,
    /// Whether the worktree had changes on top of `engine_commit`.
    pub engine_dirty: Option<bool>,
    /// The newest upstream commit in the engine's history, by its hash in
    /// MokeQL's history (the upstream split): the newest commit carrying a
    /// `V3_GIT_ORIGIN_REV_ID:` trailer, which every split commit has.
    pub upstream_commit: Option<String>,
    /// That commit's `V3_GIT_ORIGIN_REV_ID` trailer, upstream's own id for
    /// it. Neither is a hasura/graphql-engine hash: `git subtree split`
    /// rewrites those, and `scripts/sync-upstream.sh` redoes the split.
    pub upstream_origin_rev_id: Option<String>,
}

impl Stamp {
    /// From `MOKEQL_GIT_COMMIT`, `MOKEQL_GIT_DIRTY`, `MOKEQL_UPSTREAM_COMMIT`
    /// and `MOKEQL_UPSTREAM_ORIGIN_REV_ID` when set (`.github/boat/run` sets
    /// them, since a sandbox gets the files without their history), else
    /// from git.
    pub fn detect() -> Self {
        if let Some(engine_commit) = env("MOKEQL_GIT_COMMIT") {
            return Self {
                engine_commit: Some(engine_commit),
                engine_dirty: env("MOKEQL_GIT_DIRTY").map(|v| v == "true"),
                upstream_commit: env("MOKEQL_UPSTREAM_COMMIT"),
                upstream_origin_rev_id: env("MOKEQL_UPSTREAM_ORIGIN_REV_ID"),
            };
        }
        Self {
            engine_commit: git(&["rev-parse", "HEAD"]),
            engine_dirty: git(&["status", "--porcelain"]).map(|out| !out.is_empty()),
            upstream_commit: newest_upstream("%H"),
            upstream_origin_rev_id: newest_upstream("%B")
                .and_then(|message| origin_rev_id(&message)),
        }
    }
}

/// The value of the last `V3_GIT_ORIGIN_REV_ID:` line of a commit message.
/// (git does not see it as a trailer: it shares its paragraph with lines
/// that are not trailers.)
fn origin_rev_id(message: &str) -> Option<String> {
    message
        .lines()
        .filter_map(|line| line.strip_prefix("V3_GIT_ORIGIN_REV_ID:"))
        .map(|value| value.trim().to_string())
        .rfind(|value| !value.is_empty())
}

/// An environment variable, unless unset or empty.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// One field (a `git log` format) of the newest upstream commit.
fn newest_upstream(format: &str) -> Option<String> {
    git(&[
        "log",
        "-1",
        &format!("--format={format}"),
        "--grep=^V3_GIT_ORIGIN_REV_ID:",
        "HEAD",
    ])
    .filter(|value| !value.is_empty())
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What the numbers were measured on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Machine {
    /// The boat sandbox type (`MOKEQL_BOAT_TYPE`, set by `.github/boat/run`).
    pub sandbox_type: Option<String>,
    /// Cores this process may use.
    pub cpus: usize,
    pub os: String,
    pub arch: String,
}

impl Machine {
    pub fn detect() -> Self {
        Self {
            sandbox_type: env("MOKEQL_BOAT_TYPE"),
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProfileReport {
    pub name: String,
    /// With `bench --variant`: the engine build this entry measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<Variant>,
    pub concurrency: usize,
    /// `None` when `run` was used against an engine it did not start.
    pub engine_cores: Option<Cores>,
    /// The CPU list the engine was pinned to, as given to `taskset`.
    pub engine_cpus: Option<String>,
    /// The CPU list of the client, connectors and containers.
    pub others_cpus: Option<String>,
    pub runs: Vec<RunReport>,
    /// With two runs or more: how far apart the runs' p50 and p99 are.
    pub spread_pct: Option<Spread>,
    /// Each statistic's median across the runs, with its range and spread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub across_runs: Option<AcrossRuns>,
}

impl ProfileReport {
    /// Fills in `spread_pct` from the runs.
    pub fn compute_spread(&mut self) {
        if self.runs.len() < 2 {
            self.spread_pct = None;
            return;
        }
        let of = |pick: fn(&Latency) -> f64| {
            let values: Vec<f64> = self
                .runs
                .iter()
                .filter_map(|r| r.latency_us.as_ref().map(pick))
                .collect();
            (values.len() == self.runs.len())
                .then(|| spread_pct(&values))
                .flatten()
                .map(round1)
        };
        self.spread_pct = Some(Spread {
            p50: of(|l| l.p50),
            p99: of(|l| l.p99),
        });
    }
}

/// One engine build `bench` measures, side by side with others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    pub name: String,
    /// Where its `engine` binary is.
    pub bin_dir: String,
    /// With stages: one request in this many is traced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stages_one_in: Option<u64>,
}

/// One statistic over the runs of a profile: the median run's value, the
/// smallest and largest, and the spread, (largest − smallest) / smallest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcrossStat {
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub spread_pct: Option<f64>,
}

impl AcrossStat {
    /// `None` with no values.
    pub fn of(values: &[f64]) -> Option<Self> {
        let median = median(values)?;
        let min = values.iter().copied().reduce(f64::min)?;
        let max = values.iter().copied().reduce(f64::max)?;
        Some(Self {
            median: round1(median),
            min: round1(min),
            max: round1(max),
            spread_pct: spread_pct(values).map(round1),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcrossPercentiles {
    pub p50: AcrossStat,
    pub p95: AcrossStat,
    pub p99: AcrossStat,
}

impl AcrossPercentiles {
    fn of(latencies: &[&Latency]) -> Option<Self> {
        let pick = |f: fn(&Latency) -> f64| latencies.iter().map(|l| f(l)).collect::<Vec<_>>();
        Some(Self {
            p50: AcrossStat::of(&pick(|l| l.p50))?,
            p95: AcrossStat::of(&pick(|l| l.p95))?,
            p99: AcrossStat::of(&pick(|l| l.p99))?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcrossRuns {
    pub runs: usize,
    /// Over every request.
    pub latency_us: Option<AcrossPercentiles>,
    pub throughput_rps: Option<AcrossStat>,
    pub per_request: BTreeMap<String, RequestAcrossRuns>,
    /// Each twin's per-run ratios, across the runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub twins: BTreeMap<String, TwinAcrossRuns>,
    /// Each request sent by id with a `pair_of`, by its name: its p50 and
    /// p99 as a percentage of its twin's, across the runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pairs: BTreeMap<String, PairAcrossRuns>,
}

/// A pair's within-run ratios (id over text, in percent) across the runs:
/// the median run's ratio with its range and spread, and in how many runs
/// the request sent by id was lower.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairAcrossRuns {
    pub twin: String,
    pub p50_pct: AcrossStat,
    pub p99_pct: AcrossStat,
    pub p50_lower_runs: usize,
    pub p99_lower_runs: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestAcrossRuns {
    pub latency_us: Option<AcrossPercentiles>,
    /// With stages: each stage's p50 and p99, across the runs, in the order
    /// of [`crate::stages::RequestStages::stages`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<StageAcrossRuns>,
    /// With stages: the runs' median engine-overhead share, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_overhead_share_pct: Option<AcrossStat>,
    /// In a profile with `alone`: its throughput by itself, across the runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_rps: Option<AcrossStat>,
    /// With stages: the share of complete traces that joined another
    /// request's connector call, in percent, across the runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_share_pct: Option<AcrossStat>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageAcrossRuns {
    pub stage: String,
    pub p50_us: AcrossStat,
    pub p99_us: AcrossStat,
}

impl ProfileReport {
    /// Fills in `across_runs` from the runs.
    pub fn compute_across_runs(&mut self) {
        if self.runs.is_empty() {
            self.across_runs = None;
            return;
        }
        let runs = &self.runs;
        let names: Vec<&String> = runs[0].per_request.keys().collect();
        let mut per_request = BTreeMap::new();
        for name in names {
            let latencies: Vec<&Latency> = runs
                .iter()
                .filter_map(|r| r.per_request.get(name)?.latency_us.as_ref())
                .collect();
            let stage_runs: Vec<&crate::stages::RequestStages> = runs
                .iter()
                .filter_map(|r| r.stages.as_ref()?.per_request.get(name))
                .collect();
            let mut stages = Vec::new();
            let order = stage_runs
                .iter()
                .max_by_key(|s| s.stages.len())
                .map(|s| s.stages.iter().map(|l| l.stage.clone()).collect::<Vec<_>>())
                .unwrap_or_default();
            for stage in order {
                let found: Vec<&Latency> = stage_runs
                    .iter()
                    .filter_map(|s| s.stages.iter().find(|l| l.stage == stage))
                    .map(|l| &l.latency_us)
                    .collect();
                let p50: Vec<f64> = found.iter().map(|l| l.p50).collect();
                let p99: Vec<f64> = found.iter().map(|l| l.p99).collect();
                if let (Some(p50_us), Some(p99_us)) = (AcrossStat::of(&p50), AcrossStat::of(&p99)) {
                    stages.push(StageAcrossRuns {
                        stage,
                        p50_us,
                        p99_us,
                    });
                }
            }
            let shares: Vec<f64> = stage_runs
                .iter()
                .filter_map(|s| s.engine_overhead_share_pct.as_ref().map(|x| x.p50))
                .collect();
            let joined: Vec<f64> = stage_runs
                .iter()
                .filter_map(|s| s.joined_share_pct)
                .collect();
            per_request.insert(
                name.clone(),
                RequestAcrossRuns {
                    latency_us: AcrossPercentiles::of(&latencies),
                    stages,
                    engine_overhead_share_pct: AcrossStat::of(&shares),
                    throughput_rps: AcrossStat::of(
                        &runs
                            .iter()
                            .filter_map(|r| r.per_request.get(name)?.throughput_rps)
                            .collect::<Vec<_>>(),
                    ),
                    joined_share_pct: AcrossStat::of(&joined),
                },
            );
        }
        let twins = runs[0]
            .twins
            .keys()
            .filter_map(|name| {
                let ratios: Vec<&TwinRatio> =
                    runs.iter().filter_map(|r| r.twins.get(name)).collect();
                Some((name.clone(), TwinAcrossRuns::of(&ratios)?))
            })
            .collect();
        let mut pairs = BTreeMap::new();
        for (name, pair) in &runs[0].pairs {
            let ratios: Vec<&PairRatio> = runs.iter().filter_map(|r| r.pairs.get(name)).collect();
            let p50: Vec<f64> = ratios.iter().map(|r| r.p50_pct).collect();
            let p99: Vec<f64> = ratios.iter().map(|r| r.p99_pct).collect();
            if let (Some(p50_pct), Some(p99_pct)) = (AcrossStat::of(&p50), AcrossStat::of(&p99)) {
                pairs.insert(
                    name.clone(),
                    PairAcrossRuns {
                        twin: pair.twin.clone(),
                        p50_pct,
                        p99_pct,
                        p50_lower_runs: p50.iter().filter(|&&r| r < 100.0).count(),
                        p99_lower_runs: p99.iter().filter(|&&r| r < 100.0).count(),
                    },
                );
            }
        }
        let throughput: Vec<f64> = runs.iter().map(|r| r.throughput_rps).collect();
        self.across_runs = Some(AcrossRuns {
            twins,
            pairs,
            runs: runs.len(),
            latency_us: AcrossPercentiles::of(
                &runs
                    .iter()
                    .filter_map(|r| r.latency_us.as_ref())
                    .collect::<Vec<_>>(),
            ),
            throughput_rps: AcrossStat::of(&throughput),
            per_request,
        });
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Spread {
    pub p50: Option<f64>,
    pub p99: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunReport {
    /// Successful requests in the measured phase.
    pub requests: u64,
    pub errors: u64,
    pub error_samples: Vec<String>,
    pub elapsed_s: f64,
    /// Successful requests per second.
    pub throughput_rps: f64,
    /// Over every successful request; `None` when there were none.
    pub latency_us: Option<Latency>,
    pub per_request: BTreeMap<String, RequestReport>,
    /// Each twin's MCP request against its GraphQL request in this run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub twins: BTreeMap<String, TwinRatio>,
    /// Each request sent by id with a `pair_of`, by its name: its p50 and
    /// p99 in this run as a percentage of its twin's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pairs: BTreeMap<String, PairRatio>,
    /// With stages: the traced requests, stage by stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stages: Option<StagesReport>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RequestReport {
    /// The path it was sent to.
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twin: Option<String>,
    pub requests: u64,
    pub errors: u64,
    /// Sendings by id answered `PersistedQueryNotFound` and sent again with
    /// their text. A measured phase after warm-up should have none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub registrations: u64,
    pub latency_us: Option<Latency>,
    /// In a profile with `alone`: its successful requests per second while
    /// it ran by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_rps: Option<f64>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One run's ratio of a request sent by id to its twin sent as text, in
/// percent, to 0.1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairRatio {
    pub twin: String,
    pub p50_pct: f64,
    pub p99_pct: f64,
}

/// A twin in one run: the MCP request's p50 and p99 as a percentage of the
/// GraphQL request's, both measured in the same run (the same round, against
/// the same engine), so their ratio is free of the drift between rounds.
/// Under 100 is MCP faster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TwinRatio {
    /// The GraphQL request's name.
    pub graphql: String,
    /// The MCP request's name.
    pub mcp: String,
    /// `None` when either had no successful request.
    pub p50_pct: Option<f64>,
    pub p99_pct: Option<f64>,
    /// In a profile with `alone`: the MCP request's throughput as a
    /// percentage of the GraphQL request's, each measured by itself. Over 100
    /// is MCP serving more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_pct: Option<f64>,
}

impl TwinRatio {
    fn new(graphql: (&str, Option<&RequestReport>), mcp: (&str, Option<&RequestReport>)) -> Self {
        // MCP's figure as a percentage of GraphQL's, to 0.1.
        let ratio = |g: f64, m: f64| (g > 0.0).then(|| round1(m / g * 100.0));
        let graphql_latency = graphql.1.and_then(|r| r.latency_us.as_ref());
        let mcp_latency = mcp.1.and_then(|r| r.latency_us.as_ref());
        let pct = |pick: fn(&Latency) -> f64| ratio(pick(graphql_latency?), pick(mcp_latency?));
        let throughput = |side: Option<&RequestReport>| side.and_then(|r| r.throughput_rps);
        let throughput_pct = throughput(graphql.1)
            .zip(throughput(mcp.1))
            .and_then(|(g, m)| ratio(g, m));
        Self {
            graphql: graphql.0.to_string(),
            mcp: mcp.0.to_string(),
            p50_pct: pct(|l| l.p50),
            p99_pct: pct(|l| l.p99),
            throughput_pct,
        }
    }
}

/// A twin's per-run ratios over the runs of a profile: the median of the
/// per-round ratios (as ADR 0017 pairs end-to-end comparisons), and in how
/// many of the runs with a ratio MCP was no slower (at most 100 %).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TwinAcrossRuns {
    pub graphql: String,
    pub mcp: String,
    pub p50_pct: Option<AcrossStat>,
    pub p99_pct: Option<AcrossStat>,
    /// Runs with a ratio: both requests had successful requests.
    pub runs: usize,
    pub runs_no_slower_p50: usize,
    pub runs_no_slower_p99: usize,
    /// In a profile with `alone`: the per-run throughput ratios (MCP over
    /// GraphQL, in percent), how many runs had one, and in how many of those
    /// MCP served at least as many requests per second (at least 100 %).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_pct: Option<AcrossStat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_with_throughput: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_no_lower_throughput: Option<usize>,
}

impl TwinAcrossRuns {
    fn of(ratios: &[&TwinRatio]) -> Option<Self> {
        let first = ratios.first()?;
        let values = |pick: fn(&TwinRatio) -> Option<f64>| {
            ratios.iter().filter_map(|r| pick(r)).collect::<Vec<_>>()
        };
        let (p50, p99) = (values(|r| r.p50_pct), values(|r| r.p99_pct));
        let throughput = values(|r| r.throughput_pct);
        let throughput_pct = AcrossStat::of(&throughput);
        Some(Self {
            graphql: first.graphql.clone(),
            mcp: first.mcp.clone(),
            p50_pct: AcrossStat::of(&p50),
            p99_pct: AcrossStat::of(&p99),
            runs: p50.len(),
            runs_no_slower_p50: p50.iter().filter(|&&p| p <= 100.0).count(),
            runs_no_slower_p99: p99.iter().filter(|&&p| p <= 100.0).count(),
            runs_with_throughput: throughput_pct.is_some().then_some(throughput.len()),
            runs_no_lower_throughput: throughput_pct
                .is_some()
                .then(|| throughput.iter().filter(|&&p| p >= 100.0).count()),
            throughput_pct,
        })
    }
}

/// A [`Summary`] in microseconds, to 0.1 µs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Latency {
    pub min: f64,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub p99_9: f64,
    pub max: f64,
}

impl From<Summary> for Latency {
    fn from(s: Summary) -> Self {
        #[allow(clippy::cast_precision_loss, reason = "nanoseconds to microseconds")]
        let us = |ns: u64| round1(ns as f64 / 1000.0);
        Self {
            min: us(s.min),
            mean: round1(s.mean / 1000.0),
            p50: us(s.p50),
            p95: us(s.p95),
            p99: us(s.p99),
            p99_9: us(s.p99_9),
            max: us(s.max),
        }
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

impl RunReport {
    /// The run of `workload` that recorded `recorded` (a checked workload,
    /// whose requests the samples follow, in order).
    pub fn new(workload: &Workload, recorded: Recorded) -> Self {
        let elapsed_s = recorded.elapsed.as_secs_f64();
        let mut per_request = BTreeMap::new();
        let mut all = Vec::new();
        let mut errors = 0;
        let registrations = recorded
            .registrations
            .into_iter()
            .chain(std::iter::repeat(0));
        // Only a run with `alone` times each request by itself.
        let alone_elapsed = recorded
            .alone_elapsed
            .into_iter()
            .map(Some)
            .chain(std::iter::repeat(None));
        for ((((request, samples), errs), registrations), alone_elapsed) in workload
            .requests
            .iter()
            .zip(recorded.samples)
            .zip(recorded.errors)
            .zip(registrations)
            .zip(alone_elapsed)
        {
            errors += errs;
            all.extend_from_slice(&samples);
            #[allow(clippy::cast_precision_loss, reason = "a request count as a rate")]
            let throughput_rps = alone_elapsed
                .map(|elapsed| elapsed.as_secs_f64())
                .filter(|&s| s > 0.0)
                .map(|s| round1(samples.len() as f64 / s));
            per_request.insert(
                request.name.clone(),
                RequestReport {
                    endpoint: workload.endpoint_of(request).to_string(),
                    kind: request.kind(),
                    twin: request.twin.clone(),
                    requests: samples.len() as u64,
                    errors: errs,
                    registrations,
                    latency_us: Summary::from_samples(samples).map(Latency::from),
                    throughput_rps,
                },
            );
        }
        // A checked workload's twins are well formed.
        let twins = workload
            .twins()
            .unwrap_or_default()
            .into_iter()
            .map(|twin| {
                let side = |index: usize| {
                    let name = workload.requests[index].name.as_str();
                    (name, per_request.get(name))
                };
                (
                    twin.name,
                    TwinRatio::new(side(twin.graphql), side(twin.mcp)),
                )
            })
            .collect();
        let pairs = pairs(&per_request, &workload.pairs());
        let requests = all.len() as u64;
        #[allow(clippy::cast_precision_loss, reason = "a request count as a rate")]
        let throughput_rps = if elapsed_s > 0.0 {
            round1(requests as f64 / elapsed_s)
        } else {
            0.0
        };
        Self {
            requests,
            errors,
            error_samples: recorded.error_samples,
            elapsed_s: (elapsed_s * 1000.0).round() / 1000.0,
            throughput_rps,
            latency_us: Summary::from_samples(all).map(Latency::from),
            per_request,
            twins,
            pairs,
            stages: None,
        }
    }
}

/// For each (request sent by id, its twin), the id request's p50 and p99
/// over the twin's, when both have latencies.
fn pairs(
    per_request: &BTreeMap<String, RequestReport>,
    pairs: &[(String, String)],
) -> BTreeMap<String, PairRatio> {
    pairs
        .iter()
        .filter_map(|(name, twin)| {
            let id = per_request.get(name)?.latency_us.as_ref()?;
            let text = per_request.get(twin)?.latency_us.as_ref()?;
            let pct = |a: f64, b: f64| (b > 0.0).then(|| round1(a / b * 100.0));
            Some((
                name.clone(),
                PairRatio {
                    twin: twin.clone(),
                    p50_pct: pct(id.p50, text.p50)?,
                    p99_pct: pct(id.p99, text.p99)?,
                },
            ))
        })
        .collect()
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    reason = "the values are rounded to 0.1 and compared exactly"
)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A checked workload of GraphQL requests called `names`.
    fn workload_of(names: &[&str]) -> Workload {
        let requests: Vec<serde_json::Value> = names
            .iter()
            .map(|n| serde_json::json!({"name": n, "query": "query { a }"}))
            .collect();
        workload_with(&requests)
    }

    fn workload_with(requests: &[serde_json::Value]) -> Workload {
        let w: Workload = serde_json::from_value(serde_json::json!({
            "name": "w",
            "endpoint": "/graphql",
            "requests": requests,
            "warmup": {"seconds": 1},
            "measure": {"seconds": 1},
            "profiles": [{"name": "p", "concurrency": 1, "engine_cores": "one"}]
        }))
        .unwrap();
        w.check().unwrap();
        w
    }

    #[test]
    fn a_run_report_sums_requests_and_errors_and_converts_to_microseconds() {
        let recorded = Recorded {
            samples: vec![vec![1_000, 3_000], vec![2_000]],
            errors: vec![0, 4],
            error_samples: vec!["e".into()],
            elapsed: Duration::from_secs(2),
            traced: vec![],
            sampled: 0,
            registrations: vec![],
            alone_elapsed: vec![],
        };
        let report = RunReport::new(&workload_of(&["a", "b"]), recorded);
        assert_eq!((report.requests, report.errors), (3, 4));
        assert!((report.throughput_rps - 1.5).abs() < 1e-9);
        let latency = report.latency_us.as_ref().unwrap();
        assert_eq!((latency.min, latency.p50, latency.max), (1.0, 2.0, 3.0));
        assert!((latency.mean - 2.0).abs() < 1e-9);
        assert_eq!(report.per_request["a"].requests, 2);
        assert_eq!(report.per_request["b"].errors, 4);
        assert_eq!(report.per_request["a"].endpoint, "/graphql");
        assert_eq!(report.per_request["a"].kind, Kind::Graphql);
        assert!(report.twins.is_empty());
        // A workload without twins writes no `twins` and no `twin`.
        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("twins").is_none());
        assert!(json["per_request"]["a"].get("twin").is_none());
        assert_eq!(json["per_request"]["a"]["endpoint"], "/graphql");
        assert_eq!(
            report.per_request["b"].latency_us.as_ref().unwrap().p99,
            2.0
        );
    }

    /// Two twins (GraphQL `g1` with MCP `m1`, `g2` with `m2`) and a request
    /// without one.
    fn twins_workload() -> Workload {
        let mcp = |name: &str, twin: &str| {
            serde_json::json!({
                "name": name,
                "endpoint": "/mcp",
                "body": {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}}},
                "headers": {"mcp-protocol-version": "2026-07-28", "mcp-method": "tools/list"},
                "twin": twin
            })
        };
        workload_with(&[
            serde_json::json!({"name": "g1", "query": "query { a }", "twin": "one"}),
            mcp("m1", "one"),
            serde_json::json!({"name": "g2", "query": "query { b }", "twin": "two"}),
            mcp("m2", "two"),
            serde_json::json!({"name": "solo", "query": "query { c }"}),
        ])
    }

    /// One run: each request's samples (µs, all the same but the last one,
    /// which is the p99 with 51 samples), in workload order.
    fn twin_run(w: &Workload, p50_p99_us: &[(u64, u64)]) -> RunReport {
        let samples = p50_p99_us
            .iter()
            .map(|&(p50, p99)| {
                let mut s = vec![p50 * 1000; 50];
                s.push(p99 * 1000);
                s
            })
            .collect::<Vec<_>>();
        RunReport::new(
            w,
            Recorded {
                errors: vec![0; samples.len()],
                samples,
                error_samples: vec![],
                elapsed: Duration::from_secs(1),
                traced: vec![],
                sampled: 0,
                registrations: vec![],
                alone_elapsed: vec![],
            },
        )
    }

    #[test]
    fn a_run_pairs_each_twin_and_names_each_requests_endpoint() {
        let w = twins_workload();
        let run = twin_run(
            &w,
            &[(1000, 2000), (900, 2200), (500, 800), (550, 800), (1, 1)],
        );
        assert_eq!(run.per_request["m1"].endpoint, "/mcp");
        assert_eq!(run.per_request["m1"].kind, Kind::Mcp);
        assert_eq!(run.per_request["m1"].twin.as_deref(), Some("one"));
        assert_eq!(run.per_request["g1"].endpoint, "/graphql");
        assert_eq!(run.per_request["solo"].twin, None);
        assert_eq!(
            run.twins["one"],
            TwinRatio {
                graphql: "g1".into(),
                mcp: "m1".into(),
                p50_pct: Some(90.0),
                p99_pct: Some(110.0),
                throughput_pct: None,
            }
        );
        assert_eq!(
            (run.twins["two"].p50_pct, run.twins["two"].p99_pct),
            (Some(110.0), Some(100.0))
        );
        assert_eq!(run.twins.len(), 2);
        let json = serde_json::to_value(&run).unwrap();
        assert_eq!(json["twins"]["one"]["p50_pct"], 90.0);
        assert_eq!(json["per_request"]["m1"]["kind"], "mcp");
    }

    #[test]
    fn a_twin_without_successes_on_one_side_has_no_ratio() {
        let w = twins_workload();
        let run = RunReport::new(
            &w,
            Recorded {
                samples: vec![vec![1_000], vec![], vec![1_000], vec![1_000], vec![1]],
                errors: vec![0, 3, 0, 0, 0],
                error_samples: vec![],
                elapsed: Duration::from_secs(1),
                traced: vec![],
                sampled: 0,
                registrations: vec![],
                alone_elapsed: vec![],
            },
        );
        assert_eq!(
            (run.twins["one"].p50_pct, run.twins["one"].p99_pct),
            (None, None)
        );
        assert_eq!(run.twins["two"].p50_pct, Some(100.0));
    }

    #[test]
    fn across_runs_takes_the_median_of_the_per_run_ratios() {
        let w = twins_workload();
        // MCP at 90 %, 105 % and 95 % of GraphQL at p50; 100 %, 120 %, 80 % at p99.
        let runs = vec![
            twin_run(&w, &[(1000, 2000), (900, 2000), (10, 10), (10, 10), (1, 1)]),
            twin_run(
                &w,
                &[(1000, 2000), (1050, 2400), (10, 10), (10, 10), (1, 1)],
            ),
            twin_run(
                &w,
                &[(2000, 3000), (1900, 2400), (10, 10), (10, 10), (1, 1)],
            ),
        ];
        let mut profile = ProfileReport {
            name: "p".into(),
            variant: None,
            concurrency: 1,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs,
            spread_pct: None,
            across_runs: None,
        };
        profile.compute_across_runs();
        let across = profile.across_runs.unwrap();
        let one = &across.twins["one"];
        assert_eq!((one.graphql.as_str(), one.mcp.as_str()), ("g1", "m1"));
        let p50 = one.p50_pct.as_ref().unwrap();
        assert_eq!((p50.median, p50.min, p50.max), (95.0, 90.0, 105.0));
        assert_eq!(one.p99_pct.as_ref().unwrap().median, 100.0);
        assert_eq!(one.runs, 3);
        assert_eq!((one.runs_no_slower_p50, one.runs_no_slower_p99), (2, 2));
        assert_eq!(across.twins["two"].runs_no_slower_p50, 3);
        // Not `alone`: no throughput per request, so no ratio of it.
        assert_eq!(one.throughput_pct, None);
        assert_eq!(one.runs_no_lower_throughput, None);
        assert_eq!(across.per_request["g1"].throughput_rps, None);
    }

    /// A run with `alone`: each request's samples over its own time.
    fn alone_run(w: &Workload, requests_and_ms: &[(usize, u64)]) -> RunReport {
        let samples: Vec<Vec<u64>> = requests_and_ms
            .iter()
            .map(|&(n, _)| vec![100_000; n])
            .collect();
        let alone_elapsed: Vec<Duration> = requests_and_ms
            .iter()
            .map(|&(_, ms)| Duration::from_millis(ms))
            .collect();
        RunReport::new(
            w,
            Recorded {
                errors: vec![0; samples.len()],
                samples,
                error_samples: vec![],
                elapsed: alone_elapsed.iter().sum(),
                traced: vec![],
                sampled: 0,
                registrations: vec![],
                alone_elapsed,
            },
        )
    }

    #[test]
    fn alone_each_request_has_its_throughput_and_each_twin_their_ratio() {
        let w = twins_workload();
        // g1 1,000 req/s, m1 1,100; g2 2,000, m2 1,900.
        let run = alone_run(
            &w,
            &[(500, 500), (550, 500), (1000, 500), (950, 500), (10, 10)],
        );
        assert_eq!(run.per_request["g1"].throughput_rps, Some(1000.0));
        assert_eq!(run.per_request["m1"].throughput_rps, Some(1100.0));
        assert_eq!(run.twins["one"].throughput_pct, Some(110.0));
        assert_eq!(run.twins["two"].throughput_pct, Some(95.0));
        let json = serde_json::to_value(&run).unwrap();
        assert_eq!(json["per_request"]["g1"]["throughput_rps"], 1000.0);
        assert_eq!(json["twins"]["one"]["throughput_pct"], 110.0);

        let second = alone_run(
            &w,
            &[(500, 500), (450, 500), (1000, 500), (1000, 500), (10, 10)],
        );
        let mut profile = ProfileReport {
            name: "p".into(),
            variant: None,
            concurrency: 8,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![run, second],
            spread_pct: None,
            across_runs: None,
        };
        profile.compute_across_runs();
        let across = profile.across_runs.unwrap();
        let one = &across.twins["one"];
        let throughput = one.throughput_pct.as_ref().unwrap();
        assert_eq!((throughput.min, throughput.max), (90.0, 110.0));
        assert_eq!(one.runs_with_throughput, Some(2));
        assert_eq!(one.runs_no_lower_throughput, Some(1));
        assert_eq!(across.twins["two"].runs_no_lower_throughput, Some(1));
        assert_eq!(
            across.per_request["g1"]
                .throughput_rps
                .as_ref()
                .unwrap()
                .median,
            1000.0
        );
    }

    #[test]
    fn the_origin_rev_id_is_read_from_the_message() {
        let message =
            "fix: a thing (#2559)\n\nCo-authored-by: A <a@b>\nV3_GIT_ORIGIN_REV_ID: cc07047a\n";
        assert_eq!(origin_rev_id(message).as_deref(), Some("cc07047a"));
        assert_eq!(origin_rev_id("no id here"), None);
    }

    #[test]
    fn a_run_with_no_successes_has_no_latency() {
        let recorded = Recorded {
            samples: vec![vec![]],
            errors: vec![2],
            error_samples: vec![],
            elapsed: Duration::from_secs(1),
            traced: vec![],
            sampled: 0,
            registrations: vec![],
            alone_elapsed: vec![],
        };
        let report = RunReport::new(&workload_of(&["a"]), recorded);
        assert!(report.latency_us.is_none());
        assert!(report.throughput_rps.abs() < f64::EPSILON);
    }

    #[test]
    fn spread_needs_two_runs() {
        let run = |p50: u64, p99: u64| {
            RunReport::new(
                &workload_of(&["a"]),
                Recorded {
                    samples: vec![
                        vec![p50 * 1000; 50]
                            .into_iter()
                            .chain([p99 * 1000])
                            .collect(),
                    ],
                    errors: vec![0],
                    error_samples: vec![],
                    elapsed: Duration::from_secs(1),
                    traced: vec![],
                    sampled: 0,
                    registrations: vec![],
                    alone_elapsed: vec![],
                },
            )
        };
        let mut profile = ProfileReport {
            name: "p".into(),
            variant: None,
            concurrency: 1,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![run(100, 200)],
            spread_pct: None,
            across_runs: None,
        };
        profile.compute_spread();
        assert!(profile.spread_pct.is_none());
        profile.runs.push(run(110, 300));
        profile.compute_spread();
        let spread = profile.spread_pct.unwrap();
        assert_eq!((spread.p50, spread.p99), (Some(10.0), Some(50.0)));
    }

    /// Three runs of one request, each with a stages report: every
    /// statistic becomes the median run's value with its range and spread.
    #[test]
    fn across_runs_takes_the_median_run_and_its_spread() {
        use crate::stages::{self, SpanRecord, TracedRequest};
        let trace = |connector_us: u64| {
            let span = |name: &str, dur_us: u64| SpanRecord {
                name: name.into(),
                start_ns: 0,
                end_ns: dur_us * 1000,
            };
            let mut spans: Vec<SpanRecord> = stages::STAGES
                .iter()
                .filter(|s| s.required)
                .flat_map(|s| s.spans.iter().map(|n| span(n, 1)))
                .collect();
            spans.retain(|s| s.name != "send_request");
            spans.push(span("send_request", connector_us));
            spans.push(span("/graphql", connector_us + 100));
            spans
        };
        let run = |p50_us: u64| {
            let mut report = RunReport::new(
                &workload_of(&["a"]),
                Recorded {
                    samples: vec![vec![p50_us * 1000; 10]],
                    errors: vec![0],
                    error_samples: vec![],
                    elapsed: Duration::from_secs(1),
                    traced: vec![],
                    sampled: 0,
                    registrations: vec![],
                    alone_elapsed: vec![],
                },
            );
            let traces = std::collections::HashMap::from([(1, trace(p50_us / 2))]);
            let traced = [TracedRequest {
                trace_id: 1,
                request: 0,
                latency_ns: p50_us * 1000,
            }];
            report.stages = Some(stages::summarize(
                &["a".into()],
                &[stages::Shape::Graphql],
                &traced,
                &traces,
                10,
                20,
            ));
            report
        };
        let mut profile = ProfileReport {
            name: "p".into(),
            variant: None,
            concurrency: 1,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![run(1000), run(1200), run(1100)],
            spread_pct: None,
            across_runs: None,
        };
        profile.compute_across_runs();
        let across = profile.across_runs.unwrap();
        assert_eq!(across.runs, 3);
        let p50 = across.latency_us.unwrap().p50;
        assert_eq!(
            (p50.median, p50.min, p50.max, p50.spread_pct),
            (1100.0, 1000.0, 1200.0, Some(20.0))
        );
        let a = &across.per_request["a"];
        assert_eq!(a.latency_us.as_ref().unwrap().p99.median, 1100.0);
        let connector = a
            .stages
            .iter()
            .find(|s| s.stage == "connector_round_trip")
            .unwrap();
        // send_request (half the latency) plus read_response_body (1 µs).
        assert_eq!(connector.p50_us.median, 551.0);
        // Overhead is end to end minus the connector: 1,100 - 551 of 1,100.
        assert_eq!(a.engine_overhead_share_pct.as_ref().unwrap().median, 49.9);
        // No trace joined.
        assert_eq!(a.joined_share_pct.as_ref().unwrap().median, 0.0);
        let names: Vec<&str> = a.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(names.first(), Some(&"auth"));
        assert_eq!(names.last(), Some(&"outside_server"));
    }

    #[test]
    fn pairs_compare_a_request_by_id_with_its_twin_run_by_run() {
        let workload = workload_with(&[
            serde_json::json!({"name": "by_id", "query": "query { a }", "send": "persisted", "pair_of": "text"}),
            serde_json::json!({"name": "text", "query": "query { a }"}),
        ]);
        let run = |id_us: u64, text_us: u64, registrations: u64| {
            RunReport::new(
                &workload,
                Recorded {
                    samples: vec![vec![id_us * 1000; 10], vec![text_us * 1000; 10]],
                    errors: vec![0, 0],
                    error_samples: vec![],
                    elapsed: Duration::from_secs(1),
                    traced: vec![],
                    sampled: 0,
                    registrations: vec![registrations, 0],
                    alone_elapsed: vec![],
                },
            )
        };
        let first = run(90, 100, 3);
        assert_eq!(first.per_request["by_id"].registrations, 3);
        assert_eq!(first.per_request["text"].registrations, 0);
        let ratio = &first.pairs["by_id"];
        assert_eq!(
            (ratio.twin.as_str(), ratio.p50_pct, ratio.p99_pct),
            ("text", 90.0, 90.0)
        );
        // Registrations are written only when there are some.
        let json = serde_json::to_value(&first).unwrap();
        assert_eq!(json["per_request"]["by_id"]["registrations"], 3);
        assert!(json["per_request"]["text"].get("registrations").is_none());

        let mut profile = ProfileReport {
            name: "p".into(),
            variant: None,
            concurrency: 1,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![first, run(105, 100, 0), run(95, 100, 0)],
            spread_pct: None,
            across_runs: None,
        };
        profile.compute_across_runs();
        let pair = &profile.across_runs.unwrap().pairs["by_id"];
        assert_eq!(pair.twin, "text");
        assert_eq!(
            (pair.p50_pct.median, pair.p50_pct.min, pair.p50_pct.max),
            (95.0, 90.0, 105.0)
        );
        assert_eq!((pair.p50_lower_runs, pair.p99_lower_runs), (2, 2));
    }

    /// A closed-loop report keeps the fields it had before the open loop
    /// (#134): `open_loop` is written only by `run --open-loop`.
    #[test]
    fn a_closed_loop_report_has_the_same_fields_as_before() {
        let w = workload_of(&["a"]);
        let run = twin_run(&w, &[(100, 200)]);
        let report = Report {
            harness: "h".into(),
            workload: WorkloadInfo::new(&w, "w.json"),
            stamp: Stamp {
                engine_commit: None,
                engine_dirty: None,
                upstream_commit: None,
                upstream_origin_rev_id: None,
            },
            machine: Machine::detect(),
            started_at: "s".into(),
            finished_at: "f".into(),
            profiles: vec![ProfileReport {
                name: "p".into(),
                variant: None,
                concurrency: 1,
                engine_cores: None,
                engine_cpus: None,
                others_cpus: None,
                runs: vec![run],
                spread_pct: None,
                across_runs: None,
            }],
            open_loop: None,
        };
        let json = serde_json::to_value(&report).unwrap();
        let keys = |v: &serde_json::Value| -> Vec<String> {
            let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(&json),
            [
                "finished_at",
                "harness",
                "machine",
                "profiles",
                "stamp",
                "started_at",
                "workload"
            ]
        );
        assert_eq!(
            keys(&json["profiles"][0]["runs"][0]),
            [
                "elapsed_s",
                "error_samples",
                "errors",
                "latency_us",
                "per_request",
                "requests",
                "throughput_rps"
            ]
        );
        assert_eq!(
            keys(&json["workload"]),
            ["endpoint", "file", "measure", "name", "requests", "warmup"]
        );
    }
}
