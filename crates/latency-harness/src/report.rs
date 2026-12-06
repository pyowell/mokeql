//! The JSON result. `run` and `bench` write the same shape: a [`Report`]
//! with one [`ProfileReport`] per profile run and one [`RunReport`] per
//! repetition. Latencies are in microseconds.

use std::collections::BTreeMap;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::load::Recorded;
use crate::stats::{Summary, spread_pct};
use crate::workload::{Cores, Phase, Request, Workload};

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub harness: String,
    pub workload: WorkloadInfo,
    pub stamp: Stamp,
    pub machine: Machine,
    pub started_at: String,
    pub finished_at: String,
    pub profiles: Vec<ProfileReport>,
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
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RequestReport {
    pub requests: u64,
    pub errors: u64,
    pub latency_us: Option<Latency>,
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
    pub fn new(names: &[String], recorded: Recorded) -> Self {
        let elapsed_s = recorded.elapsed.as_secs_f64();
        let mut per_request = BTreeMap::new();
        let mut all = Vec::new();
        let mut errors = 0;
        for ((name, samples), errs) in names.iter().zip(recorded.samples).zip(recorded.errors) {
            errors += errs;
            all.extend_from_slice(&samples);
            per_request.insert(
                name.clone(),
                RequestReport {
                    requests: samples.len() as u64,
                    errors: errs,
                    latency_us: Summary::from_samples(samples).map(Latency::from),
                },
            );
        }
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
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    reason = "the values are rounded to 0.1 and compared exactly"
)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_run_report_sums_requests_and_errors_and_converts_to_microseconds() {
        let recorded = Recorded {
            samples: vec![vec![1_000, 3_000], vec![2_000]],
            errors: vec![0, 4],
            error_samples: vec!["e".into()],
            elapsed: Duration::from_secs(2),
        };
        let report = RunReport::new(&["a".into(), "b".into()], recorded);
        assert_eq!((report.requests, report.errors), (3, 4));
        assert!((report.throughput_rps - 1.5).abs() < 1e-9);
        let latency = report.latency_us.unwrap();
        assert_eq!((latency.min, latency.p50, latency.max), (1.0, 2.0, 3.0));
        assert!((latency.mean - 2.0).abs() < 1e-9);
        assert_eq!(report.per_request["a"].requests, 2);
        assert_eq!(report.per_request["b"].errors, 4);
        assert_eq!(
            report.per_request["b"].latency_us.as_ref().unwrap().p99,
            2.0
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
        };
        let report = RunReport::new(&["a".into()], recorded);
        assert!(report.latency_us.is_none());
        assert!(report.throughput_rps.abs() < f64::EPSILON);
    }

    #[test]
    fn spread_needs_two_runs() {
        let run = |p50: u64, p99: u64| {
            RunReport::new(
                &["a".into()],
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
                },
            )
        };
        let mut profile = ProfileReport {
            name: "p".into(),
            concurrency: 1,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![run(100, 200)],
            spread_pct: None,
        };
        profile.compute_spread();
        assert!(profile.spread_pct.is_none());
        profile.runs.push(run(110, 300));
        profile.compute_spread();
        let spread = profile.spread_pct.unwrap();
        assert_eq!((spread.p50, spread.p99), (Some(10.0), Some(50.0)));
    }
}
