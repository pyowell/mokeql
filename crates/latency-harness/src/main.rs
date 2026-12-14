//! `latency-harness run`, `bench` and `compare`; see the crate docs.

#![allow(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "a command-line tool: the report on stdout, progress on stderr"
)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};

use latency_harness::bench::{BenchArgs, bench, parse_variants};
use latency_harness::fleet::{self, FleetArgs};
use latency_harness::load::Sampling;
use latency_harness::open_loop::{self, Overrides, Settings, StageSampling};
use latency_harness::otlp::{Keep, Receiver};
use latency_harness::report::{Machine, ProfileReport, Report, RunReport, Stamp, WorkloadInfo};
use latency_harness::stack::OTLP_RECEIVER;
use latency_harness::workload::Workload;
use latency_harness::{HARNESS, compare, draw, load, now, overload_table, stages};

#[derive(Parser)]
#[command(version, about = "Client-side end-to-end latency harness")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Send a workload to a running engine and report its latencies.
    Run {
        /// The workload file (JSON).
        #[arg(long)]
        workload: PathBuf,
        /// The engine's base URL; each request's endpoint (or the
        /// workload's) is appended.
        #[arg(long, default_value = "http://localhost:3000")]
        url: String,
        /// The workload profile whose concurrency to use (default: the first).
        #[arg(long)]
        profile: Option<String>,
        /// Where to write the JSON report; without it, it is printed on stdout.
        #[arg(long)]
        out: Option<PathBuf>,
        /// No summary on stderr (`bench` prints its own, over all runs).
        #[arg(long, hide = true)]
        quiet: bool,
        /// Trace one request in this many and report its stages from the
        /// engine's spans (the engine must export to `--otlp-listen` and run
        /// with OTEL_TRACES_SAMPLER=parentbased_always_off).
        #[arg(long)]
        stages_one_in: Option<u64>,
        /// Where the OTLP/gRPC receiver of a run with stages listens.
        #[arg(long, default_value = OTLP_RECEIVER)]
        otlp_listen: SocketAddr,
        /// The run's index in its profile (`bench` sets it), so the runs
        /// that share an engine draw different fresh values.
        #[arg(long, hide = true, default_value_t = 0)]
        run_index: u64,
        /// Run the workload's `open_loop` instead of a profile: many
        /// sessions, each on its own connection, offering load in steps.
        /// With `--stages-one-in`, its steps are traced and report stages.
        #[arg(long)]
        open_loop: bool,
        /// The profile's concurrency instead of its own (closed loop).
        #[arg(long)]
        concurrency: Option<usize>,
        #[command(flatten)]
        open: Overrides,
    },
    /// Replay a workload's draws and print, as JSON, how often a cache
    /// keyed on (role, text, variable values) and one keyed on (every
    /// session variable, query) would hit in each request's first sendings.
    HitRates {
        #[arg(long)]
        workload: PathBuf,
        /// Sendings of each request to replay; repeatable.
        #[arg(long = "sendings", required = true)]
        sendings: Vec<u64>,
    },
    /// Start the workload's stack, run every profile, and report.
    Bench {
        /// Replay a seeded MCP session workload and estimate result-cache savings.
        #[arg(long, conflicts_with_all = ["open_loop", "stages", "stages_one_in", "Overrides"])]
        agent_sessions: bool,
        /// Measure ordered replay or an Invoice cache arm instead of projecting reuse.
        #[arg(long, requires = "agent_sessions")]
        probe: Option<latency_harness::agent_sessions::Probe>,
        /// Number of ordered lists for --probe (1 or 8).
        #[arg(long, requires = "probe", default_value_t = 8, value_parser = parse_clients)]
        clients: usize,
        #[arg(long)]
        workload: PathBuf,
        /// The repository root, which workload paths are relative to.
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Where the release binaries are.
        #[arg(long, default_value = "target/release")]
        bin_dir: PathBuf,
        /// Where to write the JSON report (it is also printed on stdout).
        #[arg(long)]
        out: PathBuf,
        /// Runs per profile: back to back against the same engine, or with
        /// several variants, each variant once per run.
        #[arg(long, default_value_t = 1)]
        repeat: usize,
        /// An engine build to measure, as NAME=DIR (the directory holding its
        /// `engine`); repeat it to compare builds. Without it: `--bin-dir`.
        #[arg(long = "variant", value_name = "NAME=DIR")]
        variants: Vec<String>,
        /// A variant (by name) whose runs trace one request in
        /// `--stages-one-in` and report stages; repeatable.
        #[arg(long = "stages", value_name = "NAME")]
        stages: Vec<String>,
        /// One request in this many is traced in a `--stages` variant.
        #[arg(long, default_value_t = 10)]
        stages_one_in: u64,
        /// Run the workload's `open_loop` once, against an engine started
        /// on its `open_loop.engine_cores`, instead of the profiles.
        #[arg(long)]
        open_loop: bool,
        #[command(flatten)]
        open: Overrides,
    },
    /// The high-concurrency load test of spec 02 ("High concurrency", H1 to
    /// H6): start the stack, then in each round a single-user pass and the
    /// loaded open-loop runs back to back on engines pinned to cores of
    /// their own, and judge each target on the median of the per-round
    /// ratios to the same round's 10 % step (the single-user pass is a
    /// reference column).
    Fleet {
        #[command(flatten)]
        args: FleetArgs,
    },
    /// Judge a `fleet` report again from the runs it holds (levels, targets,
    /// notes), say each step's and target's verdict before and after, and
    /// write it back: for a report made by an older harness.
    FleetRejudge {
        /// The `fleet` report (JSON) to judge and rewrite.
        #[arg(long)]
        report: PathBuf,
        /// Write the judged report here instead, leaving `--report` as it is.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Compare engine builds past capacity (#173): the overload runs of
    /// `fleet --overload-at` reports, per step and build, as a Markdown table
    /// on stdout, with each build's wait, p99 and goodput verdicts.
    OverloadTable {
        /// A build's report as LABEL=PATH; repeat it, also with the same
        /// label for one report per round.
        #[arg(long = "report", value_name = "LABEL=PATH", required = true)]
        reports: Vec<String>,
        /// The build the others' goodput is compared with (default: the
        /// first label).
        #[arg(long)]
        baseline: Option<String>,
        /// W, the admission wait bound, in milliseconds.
        #[arg(long, default_value_t = 10.0)]
        wait_ms: f64,
        /// Also write the table as JSON here.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Compare two variants of a `bench --variant` report round by round:
    /// exits 0 with no regression, 1 on a p50 or p99 regression over the
    /// threshold, 2 when it cannot judge (failed requests, missing runs).
    Compare {
        /// The `bench` report; repeat it to add the rounds of more reports
        /// of the same profiles and variants (a confirmation run).
        #[arg(long = "report", required = true)]
        reports: Vec<PathBuf>,
        /// The variant measured as the reference (the last good commit).
        #[arg(long, default_value = "reference")]
        reference: String,
        /// The variant judged against it.
        #[arg(long, default_value = "head")]
        candidate: String,
        /// A profile regresses when the median of its rounds' ratios is more
        /// than this many percent above 100 %.
        #[arg(long, default_value_t = compare::DEFAULT_THRESHOLD_PCT)]
        threshold_pct: f64,
        /// The reference's commit, for the summary.
        #[arg(long)]
        reference_commit: Option<String>,
        /// The candidate's commit, for the summary.
        #[arg(long)]
        candidate_commit: Option<String>,
        /// A commit after the reference, oldest first; repeatable.
        #[arg(long = "commit", value_name = "SHA")]
        commits: Vec<String>,
        /// Where to write the comparison (JSON).
        #[arg(long)]
        out: PathBuf,
        /// Where to write the comparison as Markdown.
        #[arg(long)]
        summary: PathBuf,
    },
}

#[test]
fn agent_replay_rejects_stage_sampling_and_open_loop_overrides() {
    let args = [
        "latency-harness",
        "bench",
        "--agent-sessions",
        "--workload",
        "w.json",
        "--out",
        "r.json",
    ];
    assert!(Cli::try_parse_from(args).is_ok());
    for extra in [
        ["--stages-one-in", "10"],
        ["--sessions", "3"],
        ["--first-session", "0"],
    ] {
        let error = Cli::try_parse_from(args.into_iter().chain(extra))
            .err()
            .expect("conflicting flags");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}

#[test]
fn session_probes_require_an_explicit_replay_and_supported_client_count() {
    let args = [
        "latency-harness",
        "bench",
        "--workload",
        "w",
        "--out",
        "r",
        "--probe",
    ];
    let parse = |mode, clients| {
        Cli::try_parse_from(args.into_iter().chain([
            mode,
            "--agent-sessions",
            "--clients",
            clients,
        ]))
    };
    assert!(parse("replay", "8").is_ok());
    assert!(parse("graphql-miss", "1").is_ok());
    assert!(parse("mcp-hit", "2").is_err());
    assert!(parse("write", "1").is_err());
    assert!(Cli::try_parse_from(args.into_iter().chain(["replay", "--clients", "8"])).is_err());
}

fn parse_clients(input: &str) -> Result<usize, String> {
    match input {
        "1" => Ok(1),
        "8" => Ok(8),
        _ => Err("expected 1 or 8 clients".into()),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let (report, out, print, quiet) = match cli.command {
        Commands::Compare {
            reports,
            reference,
            candidate,
            threshold_pct,
            reference_commit,
            candidate_commit,
            commits,
            out,
            summary,
        } => {
            let args = compare::CompareArgs {
                reference: &reference,
                candidate: &candidate,
                threshold_pct,
                reference_commit,
                candidate_commit,
                commits_since_reference: commits,
            };
            return match run_compare(&reports, &args, &out, &summary) {
                Ok(compare::Verdict::Pass) => ExitCode::SUCCESS,
                Ok(compare::Verdict::Regression) => ExitCode::FAILURE,
                Err(error) => {
                    eprintln!("latency-harness: {error:#}");
                    ExitCode::from(2)
                }
            };
        }
        Commands::Run {
            workload,
            url,
            profile,
            out,
            quiet,
            stages_one_in,
            otlp_listen,
            run_index,
            open_loop,
            concurrency,
            open,
        } => {
            let print = out.is_none();
            let with_stages = stages_one_in.map(|one_in| (one_in, otlp_listen));
            let report = if open_loop {
                run_open_loop(&workload, &url, &open, run_index, with_stages)
            } else {
                run(
                    &workload,
                    &url,
                    profile.as_deref(),
                    concurrency,
                    with_stages,
                    run_index,
                )
            };
            (report, out, print, quiet)
        }
        Commands::Fleet { args } => {
            return fleet_done(fleet::fleet(&args), "wrote", &args.out);
        }
        Commands::FleetRejudge { report: path, out } => {
            let written = out.as_deref().unwrap_or(path.as_path());
            return fleet_done(fleet::rejudge(&path, out.as_deref()), "wrote", written);
        }
        Commands::OverloadTable {
            reports,
            baseline,
            wait_ms,
            out,
        } => {
            return match overload_table(&reports, baseline.as_deref(), wait_ms, out.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("latency-harness: {error:#}");
                    ExitCode::from(2)
                }
            };
        }
        Commands::Bench {
            agent_sessions,
            probe,
            clients,
            workload,
            root,
            bin_dir,
            out,
            repeat,
            variants,
            stages,
            stages_one_in,
            open_loop,
            open,
        } => {
            let args =
                parse_variants(&variants, &stages, stages_one_in).map(|variants| BenchArgs {
                    workload,
                    root,
                    bin_dir,
                    out: out.clone(),
                    repeat,
                    variants,
                    open_loop: open_loop.then_some(open),
                });
            if agent_sessions {
                return match args.and_then(|args| {
                    latency_harness::agent_sessions::bench_with_probe(
                        &args,
                        probe.map(|p| (p, clients)),
                    )
                }) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("latency-harness: {error:#}");
                        ExitCode::from(2)
                    }
                };
            }
            let report = args.and_then(|args| bench(&args));
            (report, Some(out), true, false)
        }
        Commands::HitRates { workload, sendings } => {
            return match hit_rates(&workload, &sendings) {
                Ok(json) => {
                    println!("{json}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("latency-harness: {error:#}");
                    ExitCode::from(2)
                }
            };
        }
    };
    match report.and_then(|report| finish(&report, out.as_deref(), print, quiet)) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(errors) => {
            eprintln!("latency-harness: {errors} requests failed");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("latency-harness: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// The end of `fleet` and `fleet-rejudge`: the summary and what was
/// written to `path` (`verb`), or the error.
fn fleet_done(result: anyhow::Result<fleet::FleetReport>, verb: &str, path: &Path) -> ExitCode {
    match result {
        Ok(report) => {
            fleet::summarize(&report);
            eprintln!("latency-harness: {verb} {}", path.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("latency-harness: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// `overload-table`: the Markdown on stdout, the JSON at `out`.
fn overload_table(
    reports: &[String],
    baseline: Option<&str>,
    wait_ms: f64,
    out: Option<&Path>,
) -> anyhow::Result<()> {
    let builds = overload_table::read(reports)?;
    let table = overload_table::table(&builds, baseline, wait_ms)?;
    print!("{}", overload_table::markdown(&table));
    if let Some(out) = out {
        std::fs::write(out, format!("{}\n", serde_json::to_string_pretty(&table)?))
            .with_context(|| format!("could not write {}", out.display()))?;
    }
    Ok(())
}

/// The hit rates of every request, for each number of sendings, as JSON.
fn hit_rates(workload_file: &Path, sendings: &[u64]) -> anyhow::Result<String> {
    let workload = Workload::read(workload_file)?;
    let all = sendings
        .iter()
        .map(|&n| draw::hit_rates(&workload, n))
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(serde_json::to_string_pretty(&all)?)
}

/// Reads the `bench` reports, joins their rounds, compares, writes the comparison as JSON and as
/// Markdown, and prints the Markdown.
fn run_compare(
    reports: &[PathBuf],
    args: &compare::CompareArgs<'_>,
    out: &Path,
    summary: &Path,
) -> anyhow::Result<compare::Verdict> {
    let mut read = Vec::new();
    for path in reports {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let report: Report = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a harness report", path.display()))?;
        read.push(report);
    }
    anyhow::ensure!(!read.is_empty(), "no --report given");
    let first = read.remove(0);
    let report = compare::merge_rounds(first, read)?;
    let comparison = compare::compare(&report, args)?;
    let markdown = compare::summary(&comparison);
    write(
        out,
        &format!("{}\n", serde_json::to_string_pretty(&comparison)?),
    )?;
    write(summary, &markdown)?;
    eprintln!("{markdown}");
    Ok(comparison.verdict)
}

fn write(path: &Path, contents: &str) -> anyhow::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, contents).with_context(|| format!("could not write {}", path.display()))
}

/// `with_stages`: one request in this many traced, and where the
/// OTLP receiver listens.
fn run(
    workload_file: &Path,
    url: &str,
    profile: Option<&str>,
    concurrency: Option<usize>,
    with_stages: Option<(u64, SocketAddr)>,
    run_index: u64,
) -> anyhow::Result<Report> {
    anyhow::ensure!(
        with_stages.is_none_or(|(one_in, _)| one_in > 0),
        "--stages-one-in must be at least 1"
    );
    anyhow::ensure!(
        concurrency.is_none_or(|c| c > 0),
        "--concurrency must be at least 1"
    );
    let workload = Workload::read(workload_file)?;
    let mut profile = workload.profile(profile)?.clone();
    if let Some(concurrency) = concurrency {
        profile.concurrency = concurrency;
    }
    let profile = &profile;
    let started_at = now();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("could not start the async runtime")?;
    let names: Vec<String> = workload.requests.iter().map(|r| r.name.clone()).collect();
    let shapes: Vec<stages::Shape> = workload.requests.iter().map(stages::Shape::of).collect();
    let (recorded, stages) = runtime.block_on(async {
        let traced = match with_stages {
            Some((one_in, listen)) => {
                let prefix = trace_prefix();
                let receiver = Receiver::start(listen, Keep { prefix }).await?;
                Some((Sampling { one_in, prefix }, receiver))
            }
            None => None,
        };
        let recorded = load::run(
            url,
            &workload,
            profile.concurrency,
            traced.as_ref().map(|(sampling, _)| *sampling),
            run_index,
            profile.alone,
        )
        .await?;
        let stages = match traced {
            Some((sampling, receiver)) => {
                // The engine exports in batches; wait for the last ones.
                receiver
                    .wait_for_roots(
                        recorded.sampled,
                        Duration::from_secs(3),
                        Duration::from_secs(30),
                    )
                    .await;
                let received = receiver.finish().await;
                Some(stages::summarize(
                    &names,
                    &shapes,
                    &recorded.traced,
                    &received.traces,
                    sampling.one_in,
                    received.spans,
                ))
            }
            None => None,
        };
        anyhow::Ok((recorded, stages))
    })?;
    let mut run = RunReport::new(&workload, recorded);
    run.stages = stages;
    Ok(Report {
        harness: HARNESS.into(),
        workload: WorkloadInfo::new(&workload, &workload_file.display().to_string()),
        stamp: Stamp::detect(),
        machine: Machine::detect(),
        started_at,
        finished_at: now(),
        profiles: vec![ProfileReport {
            name: profile.name.clone(),
            variant: None,
            concurrency: profile.concurrency,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![run],
            spread_pct: None,
            across_runs: None,
        }],
        open_loop: None,
    })
}

/// The workload's open loop against the engine at `url`, with the
/// overrides of the command line.
fn run_open_loop(
    workload_file: &Path,
    url: &str,
    overrides: &Overrides,
    run_index: u64,
    with_stages: Option<(u64, SocketAddr)>,
) -> anyhow::Result<Report> {
    let workload = Workload::read(workload_file)?;
    let mut settings = Settings::new(
        workload
            .open_loop
            .as_ref()
            .with_context(|| format!("workload {} has no open_loop", workload.name))?,
        overrides,
        run_index,
    )?;
    if let Some((one_in, listen)) = with_stages {
        anyhow::ensure!(one_in > 0, "--stages-one-in must be at least 1");
        settings.stages = Some(StageSampling {
            one_in,
            prefix: trace_prefix(),
            listen,
        });
    }
    let started_at = now();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("could not start the async runtime")?;
    let report = runtime.block_on(open_loop::run(url, &workload, &settings))?;
    Ok(Report {
        harness: HARNESS.into(),
        workload: WorkloadInfo::new(&workload, &workload_file.display().to_string()),
        stamp: Stamp::detect(),
        machine: Machine::detect(),
        started_at,
        finished_at: now(),
        profiles: Vec::new(),
        open_loop: Some(report),
    })
}

/// The high 64 bits of every trace id this run samples: different in every
/// run, never 0 (a trace id of 0 is invalid).
fn trace_prefix() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mixed =
        (now.as_secs().wrapping_mul(1_000_000_007) ^ u64::from(now.subsec_nanos())).rotate_left(17);
    (mixed ^ (u64::from(std::process::id()) << 40)) | 1
}

/// Writes the report, prints a summary on stderr unless `quiet` (and the
/// report on stdout when `print`), and returns the number of failed requests.
fn finish(report: &Report, out: Option<&Path>, print: bool, quiet: bool) -> anyhow::Result<u64> {
    let json = serde_json::to_string_pretty(report)?;
    if let Some(out) = out {
        if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(out, format!("{json}\n"))
            .with_context(|| format!("could not write {}", out.display()))?;
    }
    let errors = report
        .profiles
        .iter()
        .flat_map(|p| &p.runs)
        .map(|r| r.errors)
        .sum::<u64>()
        + report
            .open_loop
            .as_ref()
            .map_or(0, open_loop::OpenLoopReport::failures);
    if print {
        println!("{json}");
    }
    if quiet {
        return Ok(errors);
    }
    for profile in &report.profiles {
        let label = match &profile.variant {
            Some(variant) => format!("{} {}", profile.name, variant.name),
            None => profile.name.clone(),
        };
        for (n, run) in profile.runs.iter().enumerate() {
            let latency = run.latency_us.as_ref().map_or_else(
                || "no successful requests".to_string(),
                |l| format!("p50 {} us, p99 {} us", l.p50, l.p99),
            );
            eprintln!(
                "latency-harness: {} run {}: {latency}, {} req/s, {} requests, {} errors",
                label,
                n + 1,
                run.throughput_rps,
                run.requests,
                run.errors
            );
            for error in &run.error_samples {
                eprintln!("latency-harness:   error: {error}");
            }
            if let Some(stages) = &run.stages {
                eprintln!(
                    "latency-harness:   stages: {} of {} traced requests complete, {} spans, {} joined ({})",
                    stages.complete,
                    stages.traced,
                    stages.spans_received,
                    stages.joined,
                    pct(stages.joined_share_pct)
                );
                if stages.joined > 0 {
                    for (name, request) in &stages.per_request {
                        eprintln!(
                            "latency-harness:     {name}: {} of {} joined ({})",
                            request.joined,
                            request.traces,
                            pct(request.joined_share_pct)
                        );
                    }
                }
            }
            for (name, twin) in &run.twins {
                eprintln!(
                    "latency-harness:   twin {name}: {} is {} of {} at p50, {} at p99",
                    twin.mcp,
                    pct(twin.p50_pct),
                    twin.graphql,
                    pct(twin.p99_pct)
                );
                if let Some(throughput) = twin.throughput_pct {
                    eprintln!(
                        "latency-harness:   twin {name}: {} serves {throughput} % of {}'s \
                         requests per second, each alone",
                        twin.mcp, twin.graphql
                    );
                }
            }
        }
        if let Some(spread) = &profile.spread_pct {
            eprintln!(
                "latency-harness: {} spread between runs: p50 {}, p99 {}",
                label,
                pct(spread.p50),
                pct(spread.p99)
            );
        }
        let across_twins = profile.across_runs.iter().flat_map(|a| &a.twins);
        for (name, twin) in across_twins {
            let median =
                |stat: Option<&latency_harness::report::AcrossStat>| pct(stat.map(|s| s.median));
            eprintln!(
                "latency-harness: {label} twin {name}: {} is {} of {} at p50, {} at p99 \
                 (medians of the per-run ratios); no slower in {} and {} of {} runs",
                twin.mcp,
                median(twin.p50_pct.as_ref()),
                twin.graphql,
                median(twin.p99_pct.as_ref()),
                twin.runs_no_slower_p50,
                twin.runs_no_slower_p99,
                twin.runs
            );
            if let (Some(throughput), Some(no_lower), Some(with)) = (
                &twin.throughput_pct,
                twin.runs_no_lower_throughput,
                twin.runs_with_throughput,
            ) {
                eprintln!(
                    "latency-harness: {label} twin {name}: {} serves {} of {}'s requests per \
                     second, each alone (median of the per-run ratios); no lower in {no_lower} \
                     of {with} runs",
                    twin.mcp,
                    pct(Some(throughput.median)),
                    twin.graphql,
                );
            }
        }
    }
    if let Some(open) = &report.open_loop {
        summarize_open_loop(open);
    }
    if let Some(out) = out {
        eprintln!("latency-harness: wrote {}", out.display());
    }
    Ok(errors)
}

fn pct(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| format!("{v} %"))
}

/// The open loop's summary on stderr: the role check, memory, each step.
fn summarize_open_loop(open: &open_loop::OpenLoopReport) {
    let say = |line: String| eprintln!("latency-harness: {line}");
    if let Some(check) = &open.role_check {
        say(format!(
            "roles: {} checked, {} pairs answer alike, {} errors",
            check.sessions.len(),
            check.identical_pairs.len(),
            check.errors.len()
        ));
        for pair in &check.identical_pairs {
            say(format!("  roles {} and {} answer alike", pair[0], pair[1]));
        }
        for error in &check.errors {
            say(format!("  error: {error}"));
        }
    }
    let connect = &open.connect;
    say(format!(
        "{} sessions ({:?}): {} connected in {} s, {} errors, {} shed",
        open.sessions,
        open.http,
        connect.connected,
        connect.elapsed_s,
        connect.errors,
        connect.shed
    ));
    if let Some(memory) = &open.memory {
        let per = |bytes: Option<f64>| bytes.map_or_else(|| "n/a".into(), |b| format!("{b} B"));
        say(format!(
            "memory per session {} (budget {} B), after the steps {}, growth {}",
            per(memory.per_session_bytes),
            memory.budget_bytes,
            per(memory.per_session_after_bytes),
            pct(memory.growth_pct)
        ));
    }
    for step in &open.steps {
        say(step.summary());
        for error in &step.error_samples {
            say(format!("  error: {error}"));
        }
    }
}
