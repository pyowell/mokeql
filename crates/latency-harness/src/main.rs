//! `latency-harness run` and `latency-harness bench`; see the crate docs.

#![allow(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "a command-line tool: the report on stdout, progress on stderr"
)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};

use latency_harness::bench::{BenchArgs, bench};
use latency_harness::report::{Machine, ProfileReport, Report, RunReport, Stamp, WorkloadInfo};
use latency_harness::workload::Workload;
use latency_harness::{HARNESS, load, now};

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
        /// The engine's base URL; the workload's endpoint is appended.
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
    },
    /// Start the workload's stack, run every profile, and report.
    Bench {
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
        /// Runs per profile, back to back against the same engine.
        #[arg(long, default_value_t = 1)]
        repeat: usize,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let (report, out, print, quiet) = match cli.command {
        Commands::Run {
            workload,
            url,
            profile,
            out,
            quiet,
        } => {
            let print = out.is_none();
            (run(&workload, &url, profile.as_deref()), out, print, quiet)
        }
        Commands::Bench {
            workload,
            root,
            bin_dir,
            out,
            repeat,
        } => {
            let args = BenchArgs {
                workload,
                root,
                bin_dir,
                out: out.clone(),
                repeat,
            };
            (bench(&args), Some(out), true, false)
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

fn run(workload_file: &Path, url: &str, profile: Option<&str>) -> anyhow::Result<Report> {
    let workload = Workload::read(workload_file)?;
    let profile = workload.profile(profile)?;
    let started_at = now();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("could not start the async runtime")?;
    let target = format!("{}{}", url.trim_end_matches('/'), workload.endpoint);
    let recorded = runtime.block_on(load::run(
        &target,
        &workload.requests,
        profile.concurrency,
        workload.warmup,
        workload.measure,
    ))?;
    let names: Vec<String> = workload.requests.iter().map(|r| r.name.clone()).collect();
    Ok(Report {
        harness: HARNESS.into(),
        workload: WorkloadInfo::new(&workload, &workload_file.display().to_string()),
        stamp: Stamp::detect(),
        machine: Machine::detect(),
        started_at,
        finished_at: now(),
        profiles: vec![ProfileReport {
            name: profile.name.clone(),
            concurrency: profile.concurrency,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs: vec![RunReport::new(&names, recorded)],
            spread_pct: None,
        }],
    })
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
        .sum();
    if print {
        println!("{json}");
    }
    if quiet {
        return Ok(errors);
    }
    for profile in &report.profiles {
        for (n, run) in profile.runs.iter().enumerate() {
            let latency = run.latency_us.as_ref().map_or_else(
                || "no successful requests".to_string(),
                |l| format!("p50 {} us, p99 {} us", l.p50, l.p99),
            );
            eprintln!(
                "latency-harness: {} run {}: {latency}, {} req/s, {} requests, {} errors",
                profile.name,
                n + 1,
                run.throughput_rps,
                run.requests,
                run.errors
            );
            for error in &run.error_samples {
                eprintln!("latency-harness:   error: {error}");
            }
        }
        if let Some(spread) = &profile.spread_pct {
            eprintln!(
                "latency-harness: {} spread between runs: p50 {}, p99 {}",
                profile.name,
                pct(spread.p50),
                pct(spread.p99)
            );
        }
    }
    if let Some(out) = out {
        eprintln!("latency-harness: wrote {}", out.display());
    }
    Ok(errors)
}

fn pct(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| format!("{v} %"))
}
