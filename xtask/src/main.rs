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
//! `MOKEQL_PATCHES.md` from the notices; `--check` is step 0 alone.
//!
//! With `CI` set (boat's `run` and every workflow set it), builds use no
//! incremental state and line tables only for debuginfo, which a throwaway
//! machine never reuses and which saves disk and time.

#![allow(
    clippy::print_stderr,
    reason = "a command-line task reports its progress on stderr"
)]

mod patches;

use std::env;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Instant;

const USAGE: &str = "usage: cargo xtask <task>

tasks:
  pr                      the patch-list check, fmt check, cargo check, clippy (warnings
                          reported), offline tests and doctests: what CI runs, and what to
                          run before pushing (.github/boat/run cargo xtask pr)
  offline [nextest args]  the offline tests and doctests only
  patches [--check]       write MOKEQL_PATCHES.md from the MokeQL notices in upstream files;
                          --check writes nothing and fails when it is stale or a file that
                          differs from upstream lacks the notice";

/// The tests that need the Docker services `just start-docker-test-deps`
/// starts (NDC connectors, Postgres, the auth webhook, plugins), as nextest
/// filtersets. `cargo xtask pr` leaves them out; every other test of the
/// workspace runs. Found by running the whole workspace on a boat sandbox
/// with no services (2026-12-05): these, and only these, failed with
/// "connection refused".
const NEEDS_SERVICES: &[&str] = &[
    // crates/engine/tests/{execution,explain,plugins,relationship}.rs call
    // connectors and plugins over HTTP.
    "package(engine) & (binary(=execution) | binary(=explain) | binary(=plugins) | binary(=relationship))",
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
        Some("offline") => offline(&rest),
        Some("patches") if rest.is_empty() => {
            repository_root().and_then(|root| patches::run(&root, patches::Mode::Write))
        }
        Some("patches") if rest == ["--check"] => patches_check(),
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
    patches_check()?;
    eprintln!("xtask: ok: cargo xtask patches --check");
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

fn patches_check() -> Result<(), String> {
    patches::run(&repository_root()?, patches::Mode::Check)
}

/// The top of the git working tree the task runs in.
fn repository_root() -> Result<PathBuf, String> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|err| format!("git rev-parse --show-toplevel: could not start: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "not in a git working tree: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim_end(),
    ))
}

/// Runs one command, printing it and how long it took.
fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let line = format!("{program} {}", args.join(" "));
    eprintln!("\nxtask: $ {line}");
    let start = Instant::now();
    let mut command = Command::new(program);
    command.args(args);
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
        Ok(())
    } else {
        Err(format!("{line} ({status}, after {took})"))
    }
}

fn minutes(secs: u64) -> String {
    format!("{}m{:02}s", secs / 60, secs % 60)
}
