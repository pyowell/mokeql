//! Exercise the nightly report job offline. GitHub Actions turns a nonzero
//! step exit (including boat's infrastructure exit 75) into a failed job.
use std::process::Command;

fn dry_run(plan: &str, wanted: &str, bench: &str, verdict: &str, exit: i32) -> String {
    // Stub the only GitHub read (open issues). Writes go to stdout.
    let output = Command::new("bash")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "-c",
            r#"
            gh() { [[ "$1 $2" = "issue list" ]] && echo '[]'; }
            source ../.github/scripts/nightly-bench-report
        "#,
        ])
        .env("NIGHTLY_DRY_RUN", "1")
        .env("GH_REPO", "pyowell/mokeql")
        .env("SUMMARY_FILE", "/dev/null")
        .env("PLAN_RESULT", plan)
        .env("BENCH_WANTED", wanted)
        .env("BENCH_RESULT", bench)
        .env("VERDICT", verdict)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn infrastructure_failure_never_reports_a_regression_even_with_a_verdict() {
    for (plan, wanted, bench, verdict) in [
        ("failure", "", "skipped", ""),
        ("success", "true", "failure", ""),
        // The runner can fail after writing step outputs.
        ("success", "true", "failure", "regression"),
        ("success", "true", "cancelled", "pass"),
        ("success", "true", "skipped", ""),
        ("success", "true", "success", ""),
        ("success", "true", "success", "unknown"),
    ] {
        let report = dry_run(plan, wanted, bench, verdict, 1);
        assert!(
            report.contains("Opened: Nightly bench could not measure"),
            "{report}"
        );
        assert!(
            !report.contains("Nightly bench: p50 or p99 regression"),
            "{report}"
        );
    }
}

#[test]
fn completed_regression_opens_only_the_regression_issue() {
    let regression = dry_run("success", "true", "success", "regression", 1);
    assert!(
        regression.contains("Opened: Nightly bench: p50 or p99 regression on main"),
        "{regression}"
    );
    assert!(
        !regression.contains("Nightly bench could not measure"),
        "{regression}"
    );
}

#[test]
fn quiet_nights_and_passing_runs_open_no_issues() {
    let quiet = dry_run("success", "false", "skipped", "", 0);
    assert!(quiet.contains("nothing measured"), "{quiet}");
    assert!(!quiet.contains("dry run: gh"), "{quiet}");
    let pass = dry_run("success", "true", "success", "pass", 0);
    assert!(pass.contains("No regression"), "{pass}");
    assert!(!pass.contains("dry run: gh"), "{pass}");
}
