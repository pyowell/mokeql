//! MokeQL's repository tasks.
//!
//! `cargo xtask pr` is the one pre-push command: the Checks workflow
//! (`.github/workflows/checks.yml`) and the Main workflow run exactly it, and
//! an agent runs it before pushing, on a boat sandbox:
//!
//! ```text
//! .github/boat/run cargo xtask pr
//! ```
//!
//! It runs, in order, stopping at the first failure:
//!
//! 0. `cargo xtask patches --check` (seconds): `MOKEQL_PATCHES.md` is current
//!    and every upstream file MokeQL edits carries the notice ([`patches`]).
//!    Then `cargo xtask brand-check` (seconds): no file has more matches of
//!    the upstream brand name than `brand-allowlist.toml` allows ([`brand`]).
//! 1. `cargo fmt --all -- --check`
//! 2. `cargo check --workspace --all-targets --locked`
//! 3. `cargo clippy --workspace --all-targets --locked`: warnings are reported
//!    and do not fail the run, as in the CI this replaces (the workspace turns
//!    on `clippy::pedantic` at warn level, and upstream never ran clippy with
//!    `-D warnings`). Making warnings fail is a ticket of its own.
//! 4. The offline tests: `cargo nextest run` over the workspace, leaving out
//!    the tests that need the Docker services of `just start-docker-test-deps`
//!    (see [`NEEDS_SERVICES`]), then the doctests (`cargo test --doc`), which
//!    nextest does not run.
//!
//! `cargo xtask offline [nextest arguments]` runs step 4 alone, e.g.
//! `cargo xtask offline -p open-dds`. `cargo xtask patches` writes
//! `MOKEQL_PATCHES.md` from the notices; `--check` is the first half of step 0,
//! `cargo xtask brand-check` the second.
//!
//! `cargo xtask bench-gate <base> [<head>]` is the instruction-count gate the
//! Checks workflow runs after `cargo xtask pr` (see [`bench_gate`]). It needs
//! the history of both revisions, so it runs in CI, not through
//! `.github/boat/run` (which sends no history).
//!
//! `cargo xtask bench [workload] [--repeat N]` runs the client-side latency
//! harness (`crates/latency-harness`): it builds the engine, the custom
//! connector and the harness in release mode, then `latency-harness bench`
//! starts the workload's containers, connectors and engine, runs each profile
//! N times back to back (2 unless given), and writes the JSON report to
//! `target/bench/<workload>.json` and stdout. It needs Linux, Docker and
//! `taskset`, so it runs on boat:
//!
//! ```text
//! .github/boat/run cargo xtask bench
//! ```
//!
//! `cargo xtask perf-full` is the one entry point of the expensive,
//! on-demand performance work (docs/spec/14-benchmarking-plan.md, "Expensive
//! checks run on demand"): the Perf workflow
//! (`.github/workflows/perf-full.yml`) runs it for a pull request labelled
//! `perf-full`, a manual dispatch and a release tag, never on every pull
//! request. It runs every step of [`perf_full_steps`] (`cargo xtask bench`,
//! the latency harness, then `cargo xtask load-test`, spec 02's
//! high-concurrency load test), even after one fails, and
//! copies each step's report into `target/perf-full/`, which the workflow
//! uploads. A new measurement joins by adding a step there, not a workflow.
//!
//! `cargo xtask bench-nightly --reference <rev>` is the nightly end-to-end
//! benchmark (`.github/workflows/bench-nightly.yml`, see [`bench_nightly`]):
//! the engine at the last good commit and at HEAD, side by side on the
//! benchmark workload, and a verdict on a p50 or p99 regression over 5 %.
//! It needs the history of both revisions, so it runs in CI.
//!
//! `cargo xtask supergraphs [arguments]` writes the synthetic supergraphs the
//! benchmarks use (`crates/utils/synthetic-supergraph`), by default every
//! preset into `target/synthetic-supergraphs`; `--permissions light` writes
//! them with row filters that cross no relationship (`-light` file names)
//! instead of the heavy default, and `--help` lists the other arguments.
//! Like every task it runs on boat, where the files last as long as the
//! sandbox, so run it in the same `.github/boat/run` as the command that
//! reads them, e.g.
//! `.github/boat/run bash -c 'cargo xtask supergraphs && <benchmark>'`.
//!
//! `cargo xtask mcpfs` is the mcpfs compatibility test (spec 14, item 5): it
//! builds mcpfs's FUSE binary at [`MCPFS_COMMIT`], starts the Docker services
//! the test reads (ndc-postgres on the Chinook data, the custom connector)
//! and runs the ignored test `crates/engine/tests/mcpfs.rs`, which mounts
//! `/mcp` for two roles in per-model and compact mode. It needs Linux with
//! FUSE (`/dev/fuse` and `fusermount3`, which `.github/boat/setup --mcpfs`
//! installs) and Docker, so `cargo xtask pr` never runs it:
//!
//! ```text
//! .github/boat/run bash -c '.github/boat/setup --mcpfs && cargo xtask mcpfs'
//! ```
//!
//! With `CI` set (boat's `run` and every workflow set it), builds use no
//! incremental state and line tables only for debuginfo, which a throwaway
//! machine never reuses and which saves disk and time.

#![allow(
    clippy::print_stderr,
    reason = "a command-line task reports its progress on stderr"
)]

mod baseline;
mod brand;
mod patches;
mod postgres;
mod sqlserver;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::time::Instant;

const USAGE: &str = "usage: cargo xtask <task>

tasks:
  pr                      the patch-list and brand checks, fmt check, cargo check, clippy
                          (warnings reported), offline tests and doctests: what CI runs,
                          and what to run before pushing (.github/boat/run cargo xtask pr)
  postgres-connector      qualify the vendored connector and single-node leases with real Postgres
  offline [nextest args]  the offline tests and doctests only
  sqlserver-connector     build, lint and test the SQL Server connector on boat with Docker
  patches [--check]       write MOKEQL_PATCHES.md from the MokeQL notices in upstream files;
                          --check writes nothing and fails when it is stale or a file that
                          differs from upstream lacks the notice
  brand-check             fails when a file has the upstream brand name more often than
                          brand-allowlist.toml allows (files outside it: never)
  bench-gate <base> [<head>]
                          the instruction-count gate: runs the iai_* benches on the
                          merge base of <base> and <head> (default HEAD), then on
                          <head>, and fails on a regression over 3% (Linux, valgrind,
                          iai-callgrind-runner: .github/boat/setup --bench)
  bench [workload] [--repeat N] [-- harness bench args]
                          the latency harness on a workload (default
                          crates/latency-harness/workloads/smoke.json, N = 2): starts
                          its stack, writes target/bench/<workload>.json
                          (.github/boat/run cargo xtask bench); after --, more
                          arguments for `latency-harness bench` (--variant, --stages)
  load-test [-- harness fleet args]
                          spec 02's high-concurrency load test (H1 to H6; hours, not
                          minutes): `latency-harness fleet` on the fleet workload, its
                          report target/bench/fleet-load-test.json; after --, more
                          arguments for `latency-harness fleet` (--rounds, --steps)
  perf-full               the expensive on-demand measurements (`bench`, `load-test`), each
                          report copied to target/perf-full/; what the Perf workflow runs
                          for the perf-full label, a manual dispatch and a release tag
  mcpfs                   the mcpfs compatibility test: builds mcpfs at its pinned commit,
                          starts the Docker services it reads and mounts /mcp for two
                          roles in each tool mode (Linux, FUSE and Docker:
                          .github/boat/run bash -c '.github/boat/setup --mcpfs && cargo xtask mcpfs')
  bench-nightly --reference <rev> [workload] [--repeat N] [--threshold-pct P]
                          the nightly: builds the engine at <rev> (the last good commit)
                          and at HEAD, runs both side by side on the workload (default
                          crates/latency-harness/workloads/chinook.json, N = 5 rounds)
                          and writes target/nightly/{bench,comparison}.json and
                          summary.md; verdict `regression` when a profile's p50 or p99,
                          as the median of the rounds' ratios, is over P % (5) slower,
                          confirmed by as many rounds again (judged on all of them);
                          fails only when it cannot measure
  supergraphs [args]      write the benchmarks' synthetic supergraphs (50, 500 and 2,000
                          models; 1, 10 and 20 roles) to target/synthetic-supergraphs,
                          on boat in the same run as what reads them; --permissions light
                          for row filters that cross no relationship;
                          `cargo xtask supergraphs --help` for the arguments";

const SMOKE_WORKLOAD: &str = "crates/latency-harness/workloads/smoke.json";

/// The benchmark workload (#37), which the nightly runs.
const CHINOOK_WORKLOAD: &str = "crates/latency-harness/workloads/chinook.json";
/// Where `cargo xtask bench-nightly` writes its builds and results.
const NIGHTLY_DIR: &str = "target/nightly";
/// Rounds of the nightly: each runs every profile of the workload once per
/// build. Five, as the baseline (#9) and phase 1's comparisons use.
const NIGHTLY_REPEAT: &str = "5";
/// The nightly's threshold, in percent: a p50 or p99 regression over 5 %
/// (docs/spec/14-benchmarking-plan.md, "Gate CI").
const NIGHTLY_THRESHOLD_PCT: &str = "5";

/// The tests that need the Docker services `just start-docker-test-deps`
/// starts (NDC connectors, Postgres, the auth webhook, plugins), as nextest
/// filtersets. `cargo xtask pr` leaves them out; every other test of the
/// workspace runs. Found by running the whole workspace on a boat sandbox
/// with no services (2026-12-05): these, and only these, failed with
/// "connection refused".
const NEEDS_SERVICES: &[&str] = &[
    // Real single-node Postgres working-set qualification (cargo xtask postgres-connector).
    "package(engine) & test(/owner::store::tests::postgres::/)",
    // crates/engine/tests/{execution,explain,plugins,relationship,mcp_tools_call,
    // mcp_command_tools,mcp_aggregate_call,mcp_compact}.rs call connectors and plugins over HTTP.
    "package(engine) & (binary(=execution) | binary(=explain) | binary(=plugins) | binary(=relationship) \
     | binary(=mcp_tools_call) | binary(=mcp_command_tools) | binary(=mcp_aggregate_call) \
     | binary(=mcp_compact))",
    // A connection_init with headers is checked by the auth webhook at
    // 127.0.0.1:3060 (tests/static/auth_config_v3.json).
    "package(graphql-ws) & (test(=test_graphql_ws_connection_init_client_headers) \
     | test(=test_graphql_ws_too_many_connection_inits) | test(=test_graphql_ws_subscribe_admin) \
     | test(=test_graphql_ws_subscribe_user_1) | test(=test_graphql_ws_subscribe_user_1_validation_error) \
     | test(=test_graphql_ws_connection_expiry) | test(=test_graphql_ws_keepalive))",
    // Queries the Postgres connector at localhost:8080.
    "package(jsonapi) & test(=test_get_succeeding_requests)",
];

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let task = args.next();
    let rest: Vec<String> = args.collect();
    let result = match task.as_deref() {
        Some("pr") if rest.is_empty() => pr(),
        Some("postgres-connector") if rest.is_empty() => postgres::run(),
        Some("offline") => offline(&rest),
        Some("sqlserver-connector") if rest.is_empty() => sqlserver::run(),
        Some("patches") if rest.is_empty() => patches::run(patches::Mode::Write),
        Some("patches") if rest == ["--check"] => patches::run(patches::Mode::Check),
        Some("brand-check") if rest.is_empty() => brand::run(),
        Some("bench-gate") => bench_gate(&rest),
        Some("bench") => bench(&rest),
        Some("load-test") => load_test(&rest),
        Some("perf-full") if rest.is_empty() => perf_full(),
        Some("bench-nightly") => bench_nightly(&rest),
        Some("supergraphs") => supergraphs(&rest),
        Some("mcpfs") if rest.is_empty() => mcpfs(),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failed) => {
            eprintln!("xtask: failed: {failed}");
            ExitCode::FAILURE
        }
    }
}

fn pr() -> Result<(), String> {
    let start = Instant::now();
    eprintln!("\nxtask: $ cargo xtask patches --check");
    patches::run(patches::Mode::Check)?;
    eprintln!("xtask: ok: cargo xtask patches --check");
    eprintln!("\nxtask: $ cargo xtask brand-check");
    brand::run()?;
    eprintln!("xtask: ok: cargo xtask brand-check");
    run("cargo", &["fmt", "--all", "--", "--check"])?;
    run(
        "cargo",
        &["check", "--workspace", "--all-targets", "--locked"],
    )?;
    run(
        "cargo",
        &["clippy", "--workspace", "--all-targets", "--locked"],
    )?;
    offline(&[])?;
    eprintln!(
        "xtask: cargo xtask pr passed in {}",
        minutes(start.elapsed().as_secs())
    );
    Ok(())
}

fn offline(extra: &[String]) -> Result<(), String> {
    let has_nextest = Command::new("cargo")
        .args(["nextest", "--version"])
        .output()
        .is_ok_and(|out| out.status.success());
    if !has_nextest {
        return Err(
            "cargo-nextest is not installed (.github/boat/setup installs the version CI uses)"
                .to_string(),
        );
    }
    let filter = format!(
        "not ({})",
        NEEDS_SERVICES
            .iter()
            .map(|set| format!("({set})"))
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let mut nextest: Vec<&str> = vec![
        "nextest",
        "run",
        "--workspace",
        "--locked",
        "--no-fail-fast",
        "-E",
        &filter,
    ];
    nextest.extend(extra.iter().map(String::as_str));
    run("cargo", &nextest)?;
    run(
        "cargo",
        &["test", "--doc", "--workspace", "--locked", "--no-fail-fast"],
    )
}

/// The bench targets the gate runs: every bench target of the workspace whose
/// name starts with `iai_` (a cargo `--bench` glob). A new hot path joins the
/// gate by adding an iai-callgrind bench target named `iai_<something>`.
const GATED_BENCHES: &str = "iai_*";

/// How much a benchmark's instruction count (callgrind's `Ir`) may grow
/// against the merge base before the gate fails: over 3% fails
/// (docs/spec/14-benchmarking-plan.md, "Gate CI").
const REGRESSION_LIMIT_PERCENT: u32 = 3;

/// The iai-callgrind baseline the merge base's counts are saved as (only
/// ASCII letters, digits and `_` are allowed in a baseline name).
const BASELINE: &str = "merge_base";

/// The two revisions `cargo xtask bench-gate` compares: `head` with the merge
/// base of `base` and `head`.
#[derive(Debug, PartialEq, Eq)]
struct GateRevs {
    base: String,
    head: String,
}

impl GateRevs {
    fn parse(args: &[String]) -> Result<Self, String> {
        let usage = || "usage: cargo xtask bench-gate <base> [<head>]".to_string();
        if args.iter().any(|arg| arg.starts_with('-')) {
            return Err(usage());
        }
        match args {
            [base] => Ok(Self {
                base: base.clone(),
                head: "HEAD".to_string(),
            }),
            [base, head] => Ok(Self {
                base: base.clone(),
                head: head.clone(),
            }),
            _ => Err(usage()),
        }
    }
}

/// One side of the comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    MergeBase,
    Head,
}

impl Side {
    /// The side's directory names under `target/bench-gate/`. Both the same
    /// length: under valgrind every address is fixed, and the build paths
    /// end up in the binaries, so paths of different lengths shift the memory
    /// layout and move counts by a few thousand instructions (mimalloc's
    /// first allocations, mostly) in code the pull request never touched.
    fn name(self) -> &'static str {
        match self {
            Side::MergeBase => "base",
            Side::Head => "head",
        }
    }

    /// Where this side's commit is checked out.
    fn worktree(self, gate: &Path) -> PathBuf {
        gate.join(self.name())
    }

    /// Where this side builds. Never shared with the other side: cargo hashes
    /// the workspace's own packages by their path relative to the workspace
    /// root, so in a shared target directory the head's packages look like
    /// the merge base's, are taken as fresh, and the head is measured with the
    /// merge base's binaries.
    fn target_dir(self, gate: &Path) -> PathBuf {
        gate.join(format!("target-{}", self.name()))
    }

    /// `cargo` arguments that run the gated benches on this side: the merge
    /// base saves its counts as a baseline, the head compares with it and
    /// fails over the limit.
    fn bench_args(self) -> Vec<String> {
        let mut args: Vec<String> = ["bench", "--locked", "--workspace", "--bench", GATED_BENCHES]
            .map(String::from)
            .to_vec();
        args.push("--".to_string());
        match self {
            Side::MergeBase => args.push(format!("--save-baseline={BASELINE}")),
            Side::Head => {
                args.push(format!("--baseline={BASELINE}"));
                args.push(format!("--callgrind-limits=ir={REGRESSION_LIMIT_PERCENT}%"));
            }
        }
        args
    }
}

/// What a `cargo bench` run of iai-callgrind benches came to, from its exit
/// code (iai-callgrind exits with 3 when a limit is exceeded).
#[derive(Debug, PartialEq, Eq)]
enum BenchOutcome {
    Passed,
    Regressed,
    Failed,
}

impl BenchOutcome {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(0) => BenchOutcome::Passed,
            Some(3) => BenchOutcome::Regressed,
            _ => BenchOutcome::Failed,
        }
    }
}

/// `cargo xtask bench-gate <base> [<head>]`: the instruction-count gate.
///
/// It judges the diff only. Both sides are measured in this one run, on this
/// machine, with no numbers kept from another day:
///
/// 1. `git merge-base <base> <head>`.
/// 2. A detached git worktree of each, under `target/bench-gate/`, each built
///    in a target directory of its own ([`Side::target_dir`] says why).
/// 3. On the merge base, if it has any `iai_*` bench target: every one of them
///    (`cargo bench --bench 'iai_*'`), saving the counts as the baseline
///    `merge_base` in `target/bench-gate/iai`.
/// 4. On the head: the same, compared with that baseline, with
///    `--callgrind-limits=ir=3%`. A benchmark whose instruction count grew by
///    more than 3% fails the gate; one the merge base lacks is shown and not
///    compared.
///
/// Needs Linux, valgrind and the iai-callgrind-runner of the workspace's
/// iai-callgrind version (`.github/boat/setup --bench` installs both).
fn bench_gate(args: &[String]) -> Result<(), String> {
    let start = Instant::now();
    let revs = GateRevs::parse(args)?;
    check_tool("valgrind")?;
    check_tool("iai-callgrind-runner")?;

    let head = commit(&revs.head)?;
    let merge_base = git(&["merge-base", &commit(&revs.base)?, &head])?;
    eprintln!(
        "xtask: bench gate: head {head} against its merge base {merge_base} with {}",
        revs.base
    );

    let root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?);
    let gate = root.join("target").join("bench-gate");
    // Nothing from an earlier run is reused: a fresh baseline every time.
    remove_worktrees(&gate);
    if let Err(err) = fs::remove_dir_all(&gate)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("could not clear {}: {err}", gate.display()));
    }
    fs::create_dir_all(&gate)
        .map_err(|err| format!("could not create {}: {err}", gate.display()))?;

    let result = compare(&gate, &merge_base, &head);
    remove_worktrees(&gate);
    result?;
    eprintln!(
        "xtask: bench gate passed in {}: no instruction count grew by more than {REGRESSION_LIMIT_PERCENT}%",
        minutes(start.elapsed().as_secs())
    );
    Ok(())
}

fn compare(gate: &Path, merge_base: &str, head: &str) -> Result<(), String> {
    if !has_gated_benches(head)? {
        return Err(format!(
            "the head has no bench target named {GATED_BENCHES}: nothing to gate on"
        ));
    }
    if has_gated_benches(merge_base)? {
        match run_benches(gate, Side::MergeBase, merge_base)? {
            BenchOutcome::Passed => {}
            BenchOutcome::Regressed | BenchOutcome::Failed => {
                return Err(format!(
                    "the merge base's benchmarks ({merge_base}) failed, so there is nothing to compare with"
                ));
            }
        }
    } else {
        eprintln!(
            "xtask: the merge base has no bench target named {GATED_BENCHES}: the head's benchmarks run without a baseline"
        );
    }
    match run_benches(gate, Side::Head, head)? {
        BenchOutcome::Passed => Ok(()),
        BenchOutcome::Regressed => Err(format!(
            "instruction counts grew by more than {REGRESSION_LIMIT_PERCENT}% against the merge base {merge_base}: \
             the benchmarks marked as regressed above"
        )),
        BenchOutcome::Failed => Err("the head's benchmarks failed".to_string()),
    }
}

/// Whether `commit` has an iai-callgrind bench target in the gate: a
/// `name = "iai_…"` line in any Cargo.toml.
fn has_gated_benches(commit: &str) -> Result<bool, String> {
    let status = Command::new("git")
        .args([
            "grep",
            "--quiet",
            "-E",
            "^name = \"iai_",
            commit,
            "--",
            "*Cargo.toml",
        ])
        .status()
        .map_err(|err| format!("git grep: could not start: {err}"))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("git grep in {commit} failed ({status})")),
    }
}

/// Checks out `commit` in `target/bench-gate/<side>` and runs the gated
/// benches there.
fn run_benches(gate: &Path, side: Side, commit: &str) -> Result<BenchOutcome, String> {
    let worktree = side.worktree(gate);
    let worktree_arg = worktree.to_string_lossy();
    git(&["worktree", "add", "--detach", &worktree_arg, commit])?;
    let home = gate.join("iai");
    let mut command = Command::new("cargo");
    command
        .args(side.bench_args())
        .current_dir(&worktree)
        // On the Linux runner, GNU ld emits a single writable LOAD segment.
        // With lld, Valgrind 3.22 can see two segments but just one mapping
        // and never load the symbols needed for Callgrind's collection toggle.
        .env("RUSTFLAGS", "-Clinker-features=-lld")
        .env("CARGO_TARGET_DIR", side.target_dir(gate))
        .env("IAI_CALLGRIND_HOME", &home);
    let status = run_to_end(&mut command)?;
    if status.success() {
        baseline::validate(&home, side)?;
    }
    Ok(BenchOutcome::from_code(status.code()))
}

fn remove_worktrees(gate: &Path) {
    for side in [Side::MergeBase, Side::Head] {
        let worktree = side.worktree(gate);
        if worktree.exists() {
            let worktree = worktree.to_string_lossy();
            if let Err(err) = git(&["worktree", "remove", "--force", &worktree]) {
                eprintln!("xtask: {err}");
            }
        }
    }
    let _ = git(&["worktree", "prune"]);
}

fn commit(rev: &str) -> Result<String, String> {
    git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
    ])
}

/// Whether `program` is on the PATH. Only that: iai-callgrind-runner has no
/// `--version`, and checks its own version against the library's when a
/// benchmark starts.
fn check_tool(program: &str) -> Result<(), String> {
    let found = Command::new(program)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if found {
        Ok(())
    } else {
        Err(format!(
            "{program} is not installed (.github/boat/setup --bench installs the version the gate uses)"
        ))
    }
}

/// Runs git and returns its trimmed standard output.
fn git(args: &[&str]) -> Result<String, String> {
    let line = format!("git {}", args.join(" "));
    let out = Command::new("git")
        .args(args)
        .output()
        .map_err(|err| format!("{line}: could not start: {err}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "{line} ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn bench(args: &[String]) -> Result<(), String> {
    let start = Instant::now();
    let mut workload: Option<&str> = None;
    let mut repeat = "2";
    let mut harness_args: Vec<&str> = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                harness_args.extend(args.by_ref().map(String::as_str));
            }
            "--repeat" => {
                repeat = args
                    .next()
                    .map(String::as_str)
                    .ok_or_else(|| format!("--repeat needs a number\n{USAGE}"))?;
            }
            path if workload.is_none() && !path.starts_with('-') => workload = Some(path),
            other => return Err(format!("bench: unexpected argument {other}\n{USAGE}")),
        }
    }
    let workload = workload.unwrap_or(SMOKE_WORKLOAD);
    let out = bench_report(workload)?;
    run(
        "cargo",
        &[
            "build",
            "--release",
            "--locked",
            "--bin",
            "mokeql",
            "--bin",
            "custom-connector",
            "--bin",
            "latency-harness",
        ],
    )?;
    let mut harness = vec![
        "bench",
        "--workload",
        workload,
        "--bin-dir",
        "target/release",
        "--out",
        &out,
        "--repeat",
        repeat,
    ];
    harness.extend(harness_args);
    run("target/release/latency-harness", &harness)?;
    eprintln!(
        "xtask: cargo xtask bench finished in {}; the report is {out}",
        minutes(start.elapsed().as_secs())
    );
    Ok(())
}

/// What `cargo xtask bench-nightly` measures, and against what.
#[derive(Debug, PartialEq, Eq)]
struct NightlyArgs {
    /// The last good commit, measured again beside the head.
    reference: String,
    workload: String,
    repeat: String,
    threshold_pct: String,
}

impl NightlyArgs {
    fn parse(args: &[String]) -> Result<Self, String> {
        let usage = || {
            "usage: cargo xtask bench-nightly --reference <rev> [workload] [--repeat N] [--threshold-pct P]"
                .to_string()
        };
        let mut reference = None;
        let mut workload = None;
        let mut repeat = NIGHTLY_REPEAT.to_string();
        let mut threshold_pct = NIGHTLY_THRESHOLD_PCT.to_string();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().cloned().ok_or_else(usage);
            match arg.as_str() {
                "--reference" => reference = Some(value()?),
                "--repeat" => repeat = value()?,
                "--threshold-pct" => threshold_pct = value()?,
                path if workload.is_none() && !path.starts_with('-') => {
                    workload = Some(path.to_string());
                }
                _ => return Err(usage()),
            }
        }
        if !matches!(repeat.parse::<u32>(), Ok(n) if n > 0) {
            return Err(format!(
                "--repeat {repeat}: need a whole number of 1 or more"
            ));
        }
        if !matches!(threshold_pct.parse::<f64>(), Ok(p) if p.is_finite() && p >= 0.0) {
            return Err(format!(
                "--threshold-pct {threshold_pct}: need a percentage of 0 or more"
            ));
        }
        Ok(Self {
            reference: reference.ok_or_else(usage)?,
            workload: workload.unwrap_or_else(|| CHINOOK_WORKLOAD.to_string()),
            repeat,
            threshold_pct,
        })
    }
}

/// The nightly end-to-end benchmark (`.github/workflows/bench-nightly.yml`):
/// builds the engine at the last good commit and at HEAD, runs both side by
/// side on the workload with `latency-harness bench --variant`, alternating
/// within each round, and compares them round by round with
/// `latency-harness compare`. A regression is confirmed with as many rounds
/// again (`bench-confirm.json`), judged on all the rounds together, so one
/// noisy bench alone does not report one. Writes, in `target/nightly/`, the
/// bench report (`bench.json`), the verdict (`comparison.json`, `verdict` is `pass` or
/// `regression`) and its Markdown (`summary.md`).
///
/// Succeeds whenever it reaches a verdict, a regression included: a failure
/// means the run could not measure (a build, the stack, the harness, failed
/// requests). Only a successful command lets the workflow read the verdict,
/// since a failed confirmation can leave the first comparison on disk.
fn bench_nightly(args: &[String]) -> Result<(), String> {
    let start = Instant::now();
    let args = NightlyArgs::parse(args)?;
    let root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?);
    // The bench and its binaries are named by paths relative to the root.
    env::set_current_dir(&root)
        .map_err(|err| format!("could not enter {}: {err}", root.display()))?;
    let head = commit("HEAD")?;
    let reference = commit(&args.reference)?;
    let since = git(&["rev-list", "--reverse", &format!("{reference}..{head}")])?;
    eprintln!(
        "xtask: nightly bench: head {head} against the last good commit {reference} ({} commits since)",
        since.lines().count()
    );

    let nightly = root.join(NIGHTLY_DIR);
    let source = nightly.join("reference-src");
    remove_worktree(&source);
    if let Err(err) = fs::remove_dir_all(&nightly)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("could not clear {}: {err}", nightly.display()));
    }
    let reference_bin = nightly.join("reference");
    fs::create_dir_all(&reference_bin)
        .map_err(|err| format!("could not create {}: {err}", reference_bin.display()))?;

    // The reference's engine, in a worktree and a target directory of its
    // own (a shared one can reuse the other side's binaries; see
    // `bench_gate`).
    git(&[
        "worktree",
        "add",
        "--force", // reuse this path if an interrupted run left a stale registration
        "--detach",
        &source.to_string_lossy(),
        &reference,
    ])?;
    let reference_target = nightly.join("reference-target");
    let mut build = Command::new("cargo");
    build
        .args(["build", "--release", "--locked", "--bin", "mokeql"])
        .current_dir(&source)
        .env("CARGO_TARGET_DIR", &reference_target);
    let built = run_to_end(&mut build);
    remove_worktree(&source);
    if !built?.success() {
        return Err(format!("the reference {reference} did not build"));
    }
    let binary = reference_target.join("release").join("mokeql");
    fs::copy(&binary, reference_bin.join("mokeql"))
        .map_err(|err| format!("could not copy {}: {err}", binary.display()))?;

    run(
        "cargo",
        &[
            "build",
            "--release",
            "--locked",
            "--bin",
            "mokeql",
            "--bin",
            "custom-connector",
            "--bin",
            "latency-harness",
        ],
    )?;

    let nightly_run = NightlyRun {
        args: &args,
        reference: &reference,
        head: &head,
        since: since.lines().collect(),
    };
    let first = format!("{NIGHTLY_DIR}/bench.json");
    nightly_run.bench(&first)?;
    let mut verdict = nightly_run.compare(&[&first])?;
    if verdict == Verdict::Regression {
        // Confirmed or not by as many rounds again, judged on all of them:
        // one noisy bench alone does not open an issue.
        eprintln!(
            "xtask: nightly bench: a regression; confirming with {} more rounds",
            args.repeat
        );
        let confirm = format!("{NIGHTLY_DIR}/bench-confirm.json");
        nightly_run.bench(&confirm)?;
        verdict = nightly_run.compare(&[&first, &confirm])?;
    }
    let took = minutes(start.elapsed().as_secs());
    match verdict {
        Verdict::Pass => {
            eprintln!("xtask: nightly bench in {took}: no regression; {NIGHTLY_DIR}/summary.md");
        }
        Verdict::Regression => {
            eprintln!("xtask: nightly bench in {took}: REGRESSION; {NIGHTLY_DIR}/summary.md");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Pass,
    Regression,
}

/// The two halves of a nightly measurement: `latency-harness bench` with
/// both builds, and `latency-harness compare` on one bench report or more.
struct NightlyRun<'a> {
    args: &'a NightlyArgs,
    reference: &'a str,
    head: &'a str,
    since: Vec<&'a str>,
}

impl NightlyRun<'_> {
    const BIN: &'static str = "target/release/latency-harness";

    fn bench(&self, out: &str) -> Result<(), String> {
        let reference_variant = format!("reference={NIGHTLY_DIR}/reference");
        run(
            Self::BIN,
            &[
                "bench",
                "--workload",
                &self.args.workload,
                "--bin-dir",
                "target/release",
                "--out",
                out,
                "--repeat",
                &self.args.repeat,
                "--variant",
                &reference_variant,
                "--variant",
                "head=target/release",
            ],
        )
    }

    /// Writes `comparison.json` and `summary.md`; removes them when the
    /// comparison fails, so a stale verdict is never read.
    fn compare(&self, reports: &[&str]) -> Result<Verdict, String> {
        let comparison = format!("{NIGHTLY_DIR}/comparison.json");
        let summary = format!("{NIGHTLY_DIR}/summary.md");
        let mut args = vec!["compare"];
        for report in reports {
            args.extend(["--report", report]);
        }
        args.extend([
            "--reference",
            "reference",
            "--candidate",
            "head",
            "--threshold-pct",
            &self.args.threshold_pct,
            "--reference-commit",
            self.reference,
            "--candidate-commit",
            self.head,
            "--out",
            &comparison,
            "--summary",
            &summary,
        ]);
        for sha in &self.since {
            args.extend(["--commit", sha]);
        }
        let mut command = Command::new(Self::BIN);
        command.args(&args);
        let status = run_to_end(&mut command)?;
        match status.code() {
            Some(0) => Ok(Verdict::Pass),
            Some(1) => Ok(Verdict::Regression),
            _ => {
                let _ = fs::remove_file(&comparison);
                let _ = fs::remove_file(&summary);
                Err(format!("the comparison failed ({status})"))
            }
        }
    }
}

fn remove_worktree(path: &Path) {
    if path.exists()
        && let Err(err) = git(&["worktree", "remove", "--force", &path.to_string_lossy()])
    {
        eprintln!("xtask: {err}");
    }
}

/// Where `cargo xtask bench <workload>` writes its report.
fn bench_report(workload: &str) -> Result<String, String> {
    let name = Path::new(workload)
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("bench: {workload} is not a file name"))?;
    Ok(format!("target/bench/{name}.json"))
}

/// Where `cargo xtask perf-full` gathers its steps' reports, for the Perf
/// workflow to upload as one artifact.
const PERF_FULL_OUT: &str = "target/perf-full";

/// One measurement of `cargo xtask perf-full`: the task that takes it, and
/// the report file that task writes.
struct PerfStep {
    /// How the log names the step: the xtask command line it amounts to.
    name: &'static str,
    run: fn() -> Result<(), String>,
    report: String,
}

/// The measurements `cargo xtask perf-full` runs, in order. A later
/// measurement (size and memory profiling, large load tests) joins here.
fn perf_full_steps() -> Result<Vec<PerfStep>, String> {
    Ok(vec![
        PerfStep {
            name: "cargo xtask bench",
            run: || bench(&[]),
            report: bench_report(SMOKE_WORKLOAD)?,
        },
        PerfStep {
            name: "cargo xtask load-test",
            run: || load_test(&[]),
            report: LOAD_TEST_REPORT.to_string(),
        },
    ])
}

/// The workload of `cargo xtask load-test`.
const FLEET_WORKLOAD: &str = "crates/latency-harness/workloads/fleet.json";
/// Where `cargo xtask load-test` writes its report; the runs it is made
/// of go to `target/bench/fleet-load-test-logs/`.
const LOAD_TEST_REPORT: &str = "target/bench/fleet-load-test.json";

/// spec 02's high-concurrency load test (`latency-harness fleet`, H1 to
/// H6) on one machine. Tens of thousands of connections need as many open
/// files, so the soft limit is raised to the hard one first; `fleet` itself
/// caps TIME_WAIT (`net.ipv4.tcp_max_tw_buckets`, through `sudo -n` when not
/// root) or refuses to start (#184). Fails only on infrastructure: a run
/// that could not be made, or one the load generator could not open all its
/// connections for; a target that fails is in the report, not in the exit
/// status.
fn load_test(extra: &[String]) -> Result<(), String> {
    let start = Instant::now();
    let extra: Vec<&str> = match extra.split_first() {
        None => Vec::new(),
        Some((dashes, rest)) if dashes == "--" => rest.iter().map(String::as_str).collect(),
        Some((other, _)) => {
            return Err(format!("load-test: unexpected argument {other}\n{USAGE}"));
        }
    };
    run(
        "cargo",
        &[
            "build",
            "--release",
            "--locked",
            "--bin",
            "mokeql",
            "--bin",
            "latency-harness",
        ],
    )?;
    let mut script = vec![
        "-c",
        "ulimit -n \"$(ulimit -Hn)\" && exec \"$@\"",
        "load-test",
        "target/release/latency-harness",
        "fleet",
        "--workload",
        FLEET_WORKLOAD,
        "--bin-dir",
        "target/release",
        "--out",
        LOAD_TEST_REPORT,
    ];
    script.extend(extra);
    run("bash", &script)?;
    eprintln!(
        "xtask: cargo xtask load-test finished in {}; the report is {LOAD_TEST_REPORT}",
        minutes(start.elapsed().as_secs())
    );
    Ok(())
}

/// Runs every step of [`perf_full_steps`], even after one fails, so one
/// broken measurement does not hide the others, and copies each report that
/// was written (a failed step's too) into [`PERF_FULL_OUT`]. Fails when any
/// step failed.
fn perf_full() -> Result<(), String> {
    let start = Instant::now();
    fs::create_dir_all(PERF_FULL_OUT)
        .map_err(|err| format!("could not create {PERF_FULL_OUT}: {err}"))?;
    let mut failed = Vec::new();
    for step in perf_full_steps()? {
        eprintln!("\nxtask: perf-full: $ {}", step.name);
        let report = Path::new(&step.report);
        // A report left from an earlier run must not pass for this one's.
        let _ = fs::remove_file(report);
        let ran = (step.run)();
        let gathered = gather_report(report);
        if let Err(err) = ran.and(gathered) {
            eprintln!("xtask: perf-full: failed: {}: {err}", step.name);
            failed.push(step.name);
        }
    }
    eprintln!(
        "xtask: cargo xtask perf-full finished in {}; the reports are in {PERF_FULL_OUT}/",
        minutes(start.elapsed().as_secs())
    );
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("perf-full steps failed: {}", failed.join(", ")))
    }
}

/// Copies one step's report into [`PERF_FULL_OUT`] under its own file name.
fn gather_report(report: &Path) -> Result<(), String> {
    let file = report
        .file_name()
        .ok_or_else(|| format!("{} is not a file name", report.display()))?;
    let copy = Path::new(PERF_FULL_OUT).join(file);
    fs::copy(report, &copy).map_err(|err| {
        format!(
            "could not copy {} to {}: {err}",
            report.display(),
            copy.display()
        )
    })?;
    eprintln!("xtask: perf-full: report {}", copy.display());
    Ok(())
}

/// mcpfs, the client `cargo xtask mcpfs` mounts `/mcp` with, at a pinned
/// commit (its first public release, 2026-12-01; its `rmcp` is `=3.6.0`).
const MCPFS_REPOSITORY: &str = "https://github.com/openai/mcpfs";
const MCPFS_COMMIT: &str = "48b359f59fb58b7d679594d42dadaa205fd2e62c";

/// The compiler mcpfs is built with: the newest stable on the day of
/// [`MCPFS_COMMIT`]. mcpfs uses `if let` match guards, which the
/// workspace's own toolchain (rust-toolchain.toml) rejects.
const MCPFS_TOOLCHAIN: &str = "1.100.1";

/// Where `cargo xtask mcpfs` checks mcpfs out (`src`) and builds it
/// (`target`).
const MCPFS_DIR: &str = "target/mcpfs";

/// The Docker services the mcpfs test reads: ndc-postgres NDC v0.1 on the
/// Chinook data (per-model mode) and the custom connector (the synthetic
/// preset, compact mode).
const MCPFS_SERVICES: [&str; 3] = ["postgres", "postgres_connector_ndc_v01", "custom_connector"];

/// The mcpfs compatibility test (spec 14, item 5): FUSE first, so a machine
/// without it fails in seconds, then mcpfs, the services and the test.
fn mcpfs() -> Result<(), String> {
    let start = Instant::now();
    check_fuse()?;
    let fusefs = build_mcpfs()?;
    let mut compose = vec!["compose", "-f", "docker-compose.yaml", "up", "--wait"];
    compose.extend(MCPFS_SERVICES);
    run("docker", &compose)?;
    let mut test = Command::new("cargo");
    test.args([
        "nextest",
        "run",
        "--locked",
        "--no-fail-fast",
        "--package",
        "engine",
        "--test",
        "mcpfs",
        "--run-ignored",
        "only",
        "--no-capture",
    ])
    .env("MCPFS_FUSEFS", &fusefs);
    let status = run_to_end(&mut test)?;
    eprintln!(
        "xtask: cargo xtask mcpfs finished in {} (mcpfs {MCPFS_COMMIT})",
        minutes(start.elapsed().as_secs())
    );
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} ({status})", describe(&test)))
    }
}

/// Linux with `/dev/fuse` and `fusermount3`, which mounts without root.
fn check_fuse() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err(
            "mcpfs mounts through Linux FUSE: run `cargo xtask mcpfs` on boat \
             (.github/boat/run bash -c '.github/boat/setup --mcpfs && cargo xtask mcpfs')"
                .to_string(),
        );
    }
    if !Path::new("/dev/fuse").exists() {
        return Err(
            "FUSE is not available on this machine: /dev/fuse is missing \
             (.github/boat/setup --mcpfs loads the fuse module when it can)"
                .to_string(),
        );
    }
    let found = Command::new("fusermount3")
        .arg("-V")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if found {
        Ok(())
    } else {
        Err("fusermount3 is not installed (.github/boat/setup --mcpfs installs fuse3)".to_string())
    }
}

/// Checks mcpfs out at [`MCPFS_COMMIT`] and builds its FUSE binary, which is
/// also the helper its tool scripts run; returns the binary's absolute path.
fn build_mcpfs() -> Result<PathBuf, String> {
    let dir = env::current_dir()
        .map_err(|err| format!("the current directory: {err}"))?
        .join(MCPFS_DIR);
    let source = dir.join("src");
    let source_str = source.to_string_lossy().into_owned();
    if !source.join(".git").exists() {
        let _ = fs::remove_dir_all(&source);
        fs::create_dir_all(&dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
        run(
            "git",
            &[
                "clone",
                "--quiet",
                "--no-checkout",
                MCPFS_REPOSITORY,
                &source_str,
            ],
        )?;
    }
    // A clone made before the pin moved may not have the commit yet.
    let commit = format!("{MCPFS_COMMIT}^{{commit}}");
    if git(&[
        "-C",
        &source_str,
        "rev-parse",
        "--quiet",
        "--verify",
        &commit,
    ])
    .is_err()
    {
        run("git", &["-C", &source_str, "fetch", "--quiet", "origin"])?;
    }
    run(
        "git",
        &[
            "-C",
            &source_str,
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--force",
            "--detach",
            MCPFS_COMMIT,
        ],
    )?;
    let head = git(&["-C", &source_str, "rev-parse", "HEAD"])?;
    if head != MCPFS_COMMIT {
        return Err(format!("mcpfs is at {head}, not {MCPFS_COMMIT}"));
    }
    let manifest = source.join("Cargo.toml").to_string_lossy().into_owned();
    run(
        "rustup",
        &[
            "toolchain",
            "install",
            MCPFS_TOOLCHAIN,
            "--profile",
            "minimal",
        ],
    )?;
    let toolchain = format!("+{MCPFS_TOOLCHAIN}");
    let target = dir.join("target");
    let target_str = target.to_string_lossy().into_owned();
    run(
        "cargo",
        &[
            &toolchain,
            "build",
            "--release",
            "--locked",
            "--package",
            "mcpfs-fusefs",
            "--manifest-path",
            &manifest,
            "--target-dir",
            &target_str,
        ],
    )?;
    Ok(target.join("release").join("mcpfs-fusefs"))
}

fn supergraphs(extra: &[String]) -> Result<(), String> {
    let mut args = vec![
        "run",
        "--quiet",
        "--locked",
        "--package",
        "synthetic-supergraph",
        "--",
    ];
    args.extend(extra.iter().map(String::as_str));
    run("cargo", &args)
}

/// Runs one command, printing it and how long it took.
fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(args);
    let status = run_to_end(&mut command)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} ({status})", describe(&command)))
    }
}

/// Runs a command to its end, printing it, how long it took and how it ended.
fn run_to_end(command: &mut Command) -> Result<ExitStatus, String> {
    let line = describe(command);
    eprintln!("\nxtask: $ {line}");
    let start = Instant::now();
    if env::var_os("CI").is_some() {
        command
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_PROFILE_DEV_DEBUG", "line-tables-only")
            .env("CARGO_PROFILE_TEST_DEBUG", "line-tables-only");
    }
    let status = command
        .status()
        .map_err(|err| format!("{line}: could not start: {err}"))?;
    let took = minutes(start.elapsed().as_secs());
    if status.success() {
        eprintln!("xtask: ok in {took}: {line}");
    } else {
        eprintln!("xtask: {status} after {took}: {line}");
    }
    Ok(status)
}

/// The command as a shell line, with the directory it runs in, if not here.
fn describe(command: &Command) -> String {
    let mut line = command.get_program().to_string_lossy().into_owned();
    for arg in command.get_args() {
        line.push(' ');
        line.push_str(&arg.to_string_lossy());
    }
    match command.get_current_dir() {
        Some(dir) => format!("(in {}) {line}", dir.display()),
        None => line,
    }
}

fn minutes(secs: u64) -> String {
    format!("{}m{:02}s", secs / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn gate_takes_a_base_and_defaults_the_head_to_head() {
        assert_eq!(
            GateRevs::parse(&strings(&["origin/main"])),
            Ok(GateRevs {
                base: "origin/main".to_string(),
                head: "HEAD".to_string(),
            })
        );
        assert_eq!(
            GateRevs::parse(&strings(&["abc123", "def456"])),
            Ok(GateRevs {
                base: "abc123".to_string(),
                head: "def456".to_string(),
            })
        );
    }

    #[test]
    fn the_nightly_defaults_to_chinook_five_rounds_and_five_percent() {
        assert_eq!(
            NightlyArgs::parse(&strings(&["--reference", "abc123"])),
            Ok(NightlyArgs {
                reference: "abc123".to_string(),
                workload: CHINOOK_WORKLOAD.to_string(),
                repeat: "5".to_string(),
                threshold_pct: "5".to_string(),
            })
        );
        assert_eq!(
            NightlyArgs::parse(&strings(&[
                "w.json",
                "--repeat",
                "3",
                "--reference",
                "main",
                "--threshold-pct",
                "2.5"
            ])),
            Ok(NightlyArgs {
                reference: "main".to_string(),
                workload: "w.json".to_string(),
                repeat: "3".to_string(),
                threshold_pct: "2.5".to_string(),
            })
        );
    }

    #[test]
    fn the_nightly_needs_a_reference_and_sane_numbers() {
        assert!(NightlyArgs::parse(&[]).is_err());
        assert!(NightlyArgs::parse(&strings(&["--reference"])).is_err());
        for bad in [
            &["--reference", "a", "--repeat", "0"][..],
            &["--reference", "a", "--repeat", "x"],
            &["--reference", "a", "--threshold-pct", "-1"],
            &["--reference", "a", "--threshold-pct", "NaN"],
            &["--reference", "a", "--bogus"],
            &["--reference", "a", "w1.json", "w2.json"],
        ] {
            assert!(NightlyArgs::parse(&strings(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn gate_needs_one_or_two_revisions() {
        assert!(GateRevs::parse(&[]).is_err());
        assert!(GateRevs::parse(&strings(&["a", "b", "c"])).is_err());
        assert!(GateRevs::parse(&strings(&["--help"])).is_err());
    }

    #[test]
    fn the_merge_base_saves_a_baseline_and_sets_no_limit() {
        let args = Side::MergeBase.bench_args();
        assert!(args.contains(&"--save-baseline=merge_base".to_string()));
        assert!(!args.iter().any(|arg| arg.starts_with("--callgrind-limits")));
    }

    #[test]
    fn the_head_compares_with_the_merge_base_and_fails_over_three_percent() {
        let args = Side::Head.bench_args();
        assert!(args.contains(&"--baseline=merge_base".to_string()));
        assert!(args.contains(&"--callgrind-limits=ir=3%".to_string()));
        assert!(!args.iter().any(|arg| arg.starts_with("--save-baseline")));
    }

    #[test]
    fn both_sides_run_only_the_gated_bench_targets() {
        for side in [Side::MergeBase, Side::Head] {
            let args = side.bench_args();
            let cargo_args = &args[..args.iter().position(|arg| arg == "--").unwrap()];
            assert_eq!(
                cargo_args,
                ["bench", "--locked", "--workspace", "--bench", "iai_*"]
            );
        }
    }

    #[test]
    fn each_side_builds_in_a_target_directory_of_its_own() {
        // A shared one made the head reuse the merge base's binaries.
        let gate = Path::new("/repo/target/bench-gate");
        assert_ne!(
            Side::MergeBase.target_dir(gate),
            Side::Head.target_dir(gate)
        );
        for side in [Side::MergeBase, Side::Head] {
            assert!(side.target_dir(gate).starts_with(gate));
            assert!(!side.target_dir(gate).starts_with(side.worktree(gate)));
        }
    }

    #[test]
    fn both_sides_build_at_paths_of_the_same_length() {
        // Paths of different lengths moved counts in code nobody changed.
        let gate = Path::new("/repo/target/bench-gate");
        let len = |path: PathBuf| path.as_os_str().len();
        assert_eq!(
            len(Side::MergeBase.worktree(gate)),
            len(Side::Head.worktree(gate))
        );
        assert_eq!(
            len(Side::MergeBase.target_dir(gate)),
            len(Side::Head.target_dir(gate))
        );
    }

    #[test]
    fn the_baseline_name_is_one_iai_callgrind_accepts() {
        // iai-callgrind rejects any other character with a usage error (exit 2).
        assert!(
            BASELINE
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        );
    }

    #[test]
    fn exit_code_three_is_a_regression() {
        assert_eq!(BenchOutcome::from_code(Some(0)), BenchOutcome::Passed);
        assert_eq!(BenchOutcome::from_code(Some(3)), BenchOutcome::Regressed);
        assert_eq!(BenchOutcome::from_code(Some(1)), BenchOutcome::Failed);
        assert_eq!(BenchOutcome::from_code(None), BenchOutcome::Failed);
    }

    #[test]
    fn bench_writes_its_report_under_target_bench_by_workload_name() {
        assert_eq!(
            bench_report(SMOKE_WORKLOAD),
            Ok("target/bench/smoke.json".to_string())
        );
        assert_eq!(
            bench_report("crates/latency-harness/workloads/chinook.json"),
            Ok("target/bench/chinook.json".to_string())
        );
    }

    #[test]
    fn perf_full_runs_the_latency_harness_and_gathers_its_report() {
        let steps = perf_full_steps().unwrap();
        let bench = steps
            .iter()
            .find(|step| step.name == "cargo xtask bench")
            .expect("perf-full runs `cargo xtask bench`");
        assert_eq!(bench.report, "target/bench/smoke.json");
    }

    #[test]
    fn perf_full_runs_the_load_test_after_the_bench() {
        let steps = perf_full_steps().unwrap();
        let names: Vec<_> = steps.iter().map(|step| step.name).collect();
        assert_eq!(names, ["cargo xtask bench", "cargo xtask load-test"]);
        assert_eq!(steps[1].report, "target/bench/fleet-load-test.json");
    }

    #[test]
    fn perf_full_reports_keep_distinct_file_names_when_gathered() {
        // They are copied side by side into target/perf-full/.
        let steps = perf_full_steps().unwrap();
        let mut names: Vec<_> = steps
            .iter()
            .map(|step| Path::new(&step.report).file_name().unwrap().to_owned())
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), steps.len());
    }
    #[test]
    fn mcpfs_is_pinned_to_a_full_commit() {
        assert_eq!(MCPFS_COMMIT.len(), 40);
        assert!(MCPFS_COMMIT.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
