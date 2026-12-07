//! `compare`: the nightly's verdict. Two variants of one `bench` report, a
//! reference build and a candidate build measured side by side on the same
//! machine, are compared round by round.
//!
//! Numbers from different machines, or from different hours on one, are
//! too far apart to judge 5 % by: the upstream baseline (#9) saw end-to-end
//! p50 spread 8 to 31 % between runs of one build. So the nightly measures
//! the last good commit again, beside the new head, and `bench` runs the
//! two in alternating order within each round. Each round gives one ratio,
//! candidate over reference, for the p50 and the p99 over every request of
//! a profile; a profile regresses when the median of its rounds' ratios is
//! more than `threshold_pct` above 100 %.

use std::fmt::Write as _;

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::report::{Latency, ProfileReport, Report};
use crate::stats::median;

/// The nightly's threshold: a p50 or p99 regression over 5 %
/// (`docs/spec/14-benchmarking-plan.md`, "Gate CI").
pub const DEFAULT_THRESHOLD_PCT: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Regression,
}

/// The result of `compare`, written as JSON beside the bench report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub verdict: Verdict,
    pub threshold_pct: f64,
    pub workload: String,
    pub reference: Side,
    pub candidate: Side,
    /// The commits after the reference up to the candidate, oldest first.
    pub commits_since_reference: Vec<String>,
    pub profiles: Vec<ProfileComparison>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Side {
    pub variant: String,
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileComparison {
    pub profile: String,
    pub concurrency: usize,
    pub rounds: usize,
    pub p50: Paired,
    pub p99: Paired,
}

impl ProfileComparison {
    pub fn regressed(&self) -> bool {
        self.p50.regressed || self.p99.regressed
    }
}

/// One statistic of one profile, round by round.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paired {
    /// The median of the reference's runs, in µs.
    pub reference_us: f64,
    /// The median of the candidate's runs, in µs.
    pub candidate_us: f64,
    /// Candidate over reference in each round, in percent.
    pub round_ratios_pct: Vec<f64>,
    /// The median of `round_ratios_pct`.
    pub median_ratio_pct: f64,
    /// `median_ratio_pct` is more than the threshold above 100 %.
    pub regressed: bool,
}

/// What `compare` compares, besides the report.
pub struct CompareArgs<'a> {
    pub reference: &'a str,
    pub candidate: &'a str,
    pub threshold_pct: f64,
    pub reference_commit: Option<String>,
    pub candidate_commit: Option<String>,
    pub commits_since_reference: Vec<String>,
}

/// Compares the `reference` and `candidate` variants of every profile of a
/// `bench --variant` report. Fails, rather than give a verdict, when a run
/// had failed requests or no latency, when the variants ran a different
/// number of rounds, or when no profile has both.
pub fn compare(report: &Report, args: &CompareArgs<'_>) -> anyhow::Result<Comparison> {
    ensure!(
        args.threshold_pct.is_finite() && args.threshold_pct >= 0.0,
        "the threshold must be a percentage of 0 or more"
    );
    let entry = |profile: &str, variant: &str| {
        report
            .profiles
            .iter()
            .find(|p| p.name == profile && p.variant.as_ref().is_some_and(|v| v.name == variant))
    };
    let mut names: Vec<&str> = Vec::new();
    for profile in &report.profiles {
        if !names.contains(&profile.name.as_str()) {
            names.push(&profile.name);
        }
    }
    let mut profiles = Vec::new();
    for name in names {
        let reference = entry(name, args.reference)
            .with_context(|| format!("profile {name} has no variant {}", args.reference))?;
        let candidate = entry(name, args.candidate)
            .with_context(|| format!("profile {name} has no variant {}", args.candidate))?;
        profiles.push(compare_profile(reference, candidate, args.threshold_pct)?);
    }
    ensure!(!profiles.is_empty(), "the report has no profiles");
    let verdict = if profiles.iter().any(ProfileComparison::regressed) {
        Verdict::Regression
    } else {
        Verdict::Pass
    };
    Ok(Comparison {
        verdict,
        threshold_pct: args.threshold_pct,
        workload: report.workload.name.clone(),
        reference: Side {
            variant: args.reference.to_string(),
            commit: args.reference_commit.clone(),
        },
        candidate: Side {
            variant: args.candidate.to_string(),
            commit: args.candidate_commit.clone(),
        },
        commits_since_reference: args.commits_since_reference.clone(),
        profiles,
    })
}

fn compare_profile(
    reference: &ProfileReport,
    candidate: &ProfileReport,
    threshold_pct: f64,
) -> anyhow::Result<ProfileComparison> {
    let name = &reference.name;
    let latencies = |entry: &ProfileReport| -> anyhow::Result<Vec<Latency>> {
        let variant = entry.variant.as_ref().map_or("?", |v| v.name.as_str());
        entry
            .runs
            .iter()
            .enumerate()
            .map(|(n, run)| {
                if run.errors > 0 {
                    bail!(
                        "profile {name}, {variant}, round {}: {} requests failed",
                        n + 1,
                        run.errors
                    );
                }
                run.latency_us.clone().with_context(|| {
                    format!(
                        "profile {name}, {variant}, round {}: no successful requests",
                        n + 1
                    )
                })
            })
            .collect()
    };
    let reference_runs = latencies(reference)?;
    let candidate_runs = latencies(candidate)?;
    ensure!(
        !reference_runs.is_empty() && reference_runs.len() == candidate_runs.len(),
        "profile {name}: {} rounds of the reference against {} of the candidate",
        reference_runs.len(),
        candidate_runs.len()
    );
    let paired = |pick: fn(&Latency) -> f64| -> anyhow::Result<Paired> {
        let refs: Vec<f64> = reference_runs.iter().map(pick).collect();
        let cands: Vec<f64> = candidate_runs.iter().map(pick).collect();
        ensure!(
            refs.iter().all(|v| *v > 0.0),
            "profile {name}: a reference latency is not positive"
        );
        let round_ratios_pct: Vec<f64> = refs
            .iter()
            .zip(&cands)
            .map(|(r, c)| c * 100.0 / r)
            .collect();
        let median_ratio_pct = median(&round_ratios_pct).context("no paired rounds")?;
        Ok(Paired {
            reference_us: round1(median(&refs).unwrap_or(f64::NAN)),
            candidate_us: round1(median(&cands).unwrap_or(f64::NAN)),
            regressed: median_ratio_pct > 100.0 + threshold_pct,
            round_ratios_pct,
            median_ratio_pct,
        })
    };
    Ok(ProfileComparison {
        profile: name.clone(),
        concurrency: reference.concurrency,
        rounds: reference_runs.len(),
        p50: paired(|l| l.p50)?,
        p99: paired(|l| l.p99)?,
    })
}

/// Adds the rounds of `more` reports of the same workload, profiles and
/// variants after the rounds of `first`: the nightly confirms a flagged
/// regression with a second bench, judged on all the rounds together.
pub fn merge_rounds(mut first: Report, more: Vec<Report>) -> anyhow::Result<Report> {
    for report in more {
        ensure!(
            report.workload.name == first.workload.name,
            "the reports are of different workloads ({} and {})",
            first.workload.name,
            report.workload.name
        );
        ensure!(
            report.profiles.len() == first.profiles.len(),
            "the reports have different profiles"
        );
        for entry in report.profiles {
            let variant = entry.variant.as_ref().map(|v| v.name.clone());
            let target = first
                .profiles
                .iter_mut()
                .find(|p| {
                    p.name == entry.name && p.variant.as_ref().map(|v| &v.name) == variant.as_ref()
                })
                .with_context(|| {
                    format!(
                        "profile {} of variant {} is not in the first report",
                        entry.name,
                        variant.as_deref().unwrap_or("none")
                    )
                })?;
            target.runs.extend(entry.runs);
        }
        first.finished_at = report.finished_at;
    }
    for profile in &mut first.profiles {
        profile.compute_spread();
        profile.compute_across_runs();
    }
    Ok(first)
}

/// The comparison as Markdown, for the nightly's issue: numbers and commit
/// hashes only.
pub fn summary(comparison: &Comparison) -> String {
    let mut out = String::new();
    let rounds = comparison.profiles.first().map_or(0, |p| p.rounds);
    let threshold = comparison.threshold_pct;
    let headline = match comparison.verdict {
        Verdict::Regression => format!(
            "**Regression**: a p50 or p99 more than {threshold} % above the last good commit's"
        ),
        Verdict::Pass => format!(
            "**No regression**: no p50 or p99 more than {threshold} % above the last good commit's"
        ),
    };
    let _ = writeln!(
        out,
        "{headline}, by the median of {rounds} rounds that ran both builds side by side on one machine (workload `{}`).\n",
        comparison.workload
    );
    let _ = writeln!(
        out,
        "- Head: {}\n- Last good: {}\n",
        commit(&comparison.candidate),
        commit(&comparison.reference)
    );
    out.push_str(
        "| Profile | p50 last good | p50 head | p50 head / last good | p99 last good | p99 head | p99 head / last good |\n",
    );
    out.push_str("|---|---:|---:|---:|---:|---:|---:|\n");
    for p in &comparison.profiles {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            p.profile,
            micros(p.p50.reference_us),
            micros(p.p50.candidate_us),
            ratio(&p.p50, threshold),
            micros(p.p99.reference_us),
            micros(p.p99.candidate_us),
            ratio(&p.p99, threshold),
        );
    }
    out.push_str("\nHead over last good in each round, in percent:\n\n");
    for p in &comparison.profiles {
        let _ = writeln!(
            out,
            "- {}: p50 {}; p99 {}",
            p.profile,
            list(&p.p50.round_ratios_pct),
            list(&p.p99.round_ratios_pct)
        );
    }
    if comparison.commits_since_reference.is_empty() {
        out.push_str("\nNo commits since the last good commit.\n");
    } else {
        let _ = writeln!(
            out,
            "\nCommits since the last good commit, oldest first ({}):\n",
            comparison.commits_since_reference.len()
        );
        for sha in &comparison.commits_since_reference {
            let _ = writeln!(out, "- {sha}");
        }
    }
    out
}

fn commit(side: &Side) -> String {
    side.commit.as_deref().unwrap_or("unknown").to_string()
}

fn micros(us: f64) -> String {
    format!("{us:.0} µs")
}

fn ratio(paired: &Paired, threshold: f64) -> String {
    if paired.regressed {
        let ratio = paired.median_ratio_pct;
        // Keep enough precision to explain a flag just over the threshold.
        if round1(ratio) <= 100.0 + threshold {
            format!("**{ratio} %**")
        } else {
            format!("**{ratio:.1} %**")
        }
    } else {
        format!("{:.1} %", paired.median_ratio_pct)
    }
}

fn list(values: &[f64]) -> String {
    values
        .iter()
        .map(|v| format!("{v:.1}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    reason = "the values are rounded to 0.1 and compared exactly"
)]
mod tests {
    use super::*;
    use crate::report::{Machine, RunReport, Stamp, Variant, WorkloadInfo};
    use crate::workload::Phase;
    use std::collections::BTreeMap;

    fn run(p50: f64, p99: f64, errors: u64) -> RunReport {
        RunReport {
            requests: 100,
            errors,
            error_samples: vec![],
            elapsed_s: 1.0,
            throughput_rps: 100.0,
            latency_us: Some(Latency {
                min: p50 / 2.0,
                mean: p50,
                p50,
                p95: p99,
                p99,
                p99_9: p99,
                max: p99,
            }),
            per_request: BTreeMap::new(),
            twins: BTreeMap::new(),
            pairs: BTreeMap::new(),
            stages: None,
        }
    }

    fn profile(name: &str, variant: &str, runs: Vec<RunReport>) -> ProfileReport {
        ProfileReport {
            name: name.into(),
            variant: Some(Variant {
                name: variant.into(),
                bin_dir: format!("/{variant}"),
                stages_one_in: None,
            }),
            concurrency: 1,
            engine_cores: None,
            engine_cpus: None,
            others_cpus: None,
            runs,
            spread_pct: None,
            across_runs: None,
        }
    }

    fn report(profiles: Vec<ProfileReport>) -> Report {
        Report {
            harness: "test".into(),
            workload: WorkloadInfo {
                name: "chinook".into(),
                file: "w.json".into(),
                endpoint: "/graphql".into(),
                requests: vec![],
                warmup: Phase::Seconds(1),
                measure: Phase::Seconds(1),
                seed: None,
                users: vec![],
            },
            stamp: Stamp {
                engine_commit: None,
                engine_dirty: None,
                upstream_commit: None,
                upstream_origin_rev_id: None,
            },
            machine: Machine {
                sandbox_type: None,
                cpus: 8,
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            started_at: String::new(),
            finished_at: String::new(),
            profiles,
            open_loop: None,
        }
    }

    fn args() -> CompareArgs<'static> {
        CompareArgs {
            reference: "reference",
            candidate: "head",
            threshold_pct: DEFAULT_THRESHOLD_PCT,
            reference_commit: Some("aaaa".into()),
            candidate_commit: Some("bbbb".into()),
            commits_since_reference: vec!["cccc".into(), "bbbb".into()],
        }
    }

    /// p50 of the reference's rounds, and the candidate's as a factor of it.
    fn rounds(refs: &[f64], factors: &[f64]) -> (Vec<RunReport>, Vec<RunReport>) {
        let reference = refs.iter().map(|r| run(*r, r * 2.0, 0)).collect();
        let candidate = refs
            .iter()
            .zip(factors)
            .map(|(r, f)| run(r * f, r * 2.0, 0))
            .collect();
        (reference, candidate)
    }

    #[test]
    fn the_same_latencies_pass() {
        let (r, c) = rounds(&[1000.0, 1100.0, 900.0], &[1.0, 1.0, 1.0]);
        let report = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        let comparison = compare(&report, &args()).unwrap();
        assert_eq!(comparison.verdict, Verdict::Pass);
        let p = &comparison.profiles[0];
        assert_eq!(p.rounds, 3);
        assert_eq!(p.p50.round_ratios_pct, vec![100.0, 100.0, 100.0]);
        assert_eq!(p.p50.reference_us, 1000.0);
        assert!(!p.regressed());
    }

    #[test]
    fn a_median_ratio_over_the_threshold_is_a_regression() {
        // One fast round cannot hide two slow ones: the median is 110 %.
        let (r, c) = rounds(&[1000.0, 1000.0, 1000.0], &[1.10, 0.90, 1.12]);
        let report = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        let comparison = compare(&report, &args()).unwrap();
        assert_eq!(comparison.verdict, Verdict::Regression);
        assert_eq!(comparison.profiles[0].p50.median_ratio_pct, 110.0);
        assert!(comparison.profiles[0].p50.regressed);
        assert!(!comparison.profiles[0].p99.regressed);
    }

    #[test]
    fn one_slow_round_is_noise_not_a_regression() {
        let (r, c) = rounds(&[1000.0, 1000.0, 1000.0], &[1.30, 1.01, 0.99]);
        let report = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        assert_eq!(compare(&report, &args()).unwrap().verdict, Verdict::Pass);
    }

    #[test]
    fn exactly_the_threshold_passes() {
        let (r, c) = rounds(&[1000.0], &[1.05]);
        let report = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        let comparison = compare(&report, &args()).unwrap();
        assert_eq!(comparison.profiles[0].p50.median_ratio_pct, 105.0);
        assert_eq!(comparison.verdict, Verdict::Pass);
    }

    #[test]
    fn variant_report_is_judged_before_rounding_for_display() {
        let report = report(vec![
            profile("p", "reference", vec![run(10_000.0, 20_000.0, 0)]),
            profile("p", "head", vec![run(10_001.0, 21_002.0, 0)]),
        ]);
        let json = serde_json::to_vec(&report).unwrap();
        let from_bench: Report = serde_json::from_slice(&json).unwrap();
        let comparison = compare(&from_bench, &args()).unwrap();
        assert_eq!(comparison.verdict, Verdict::Regression);
        assert!(comparison.profiles[0].p99.regressed);
        assert!(summary(&comparison).contains("**105.01 %**"));
    }

    #[test]
    fn rounds_are_paired_not_pooled() {
        // The machine drifts between rounds; within each, head is 8 % slower.
        let (r, c) = rounds(&[800.0, 1000.0, 1200.0], &[1.08, 1.08, 1.08]);
        let report = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        let comparison = compare(&report, &args()).unwrap();
        assert_eq!(comparison.profiles[0].p50.median_ratio_pct, 108.0);
        assert_eq!(comparison.verdict, Verdict::Regression);
    }

    #[test]
    fn a_p99_regression_alone_counts() {
        let reference = vec![run(1000.0, 2000.0, 0)];
        let candidate = vec![run(1000.0, 2200.0, 0)];
        let report = report(vec![
            profile("p", "reference", reference),
            profile("p", "head", candidate),
        ]);
        let comparison = compare(&report, &args()).unwrap();
        assert_eq!(comparison.verdict, Verdict::Regression);
        assert!(comparison.profiles[0].p99.regressed);
        assert!(!comparison.profiles[0].p50.regressed);
    }

    #[test]
    fn one_regressed_profile_of_several_is_a_regression() {
        let (r1, c1) = rounds(&[1000.0], &[1.0]);
        let (r2, c2) = rounds(&[1000.0], &[1.2]);
        let report = report(vec![
            profile("a", "reference", r1),
            profile("a", "head", c1),
            profile("b", "reference", r2),
            profile("b", "head", c2),
        ]);
        let comparison = compare(&report, &args()).unwrap();
        assert_eq!(comparison.verdict, Verdict::Regression);
        let names: Vec<&str> = comparison
            .profiles
            .iter()
            .map(|p| p.profile.as_str())
            .collect();
        assert_eq!(names, ["a", "b"]);
        assert!(!comparison.profiles[0].regressed());
        assert!(comparison.profiles[1].regressed());
    }

    #[test]
    fn failed_requests_give_no_verdict() {
        let report = report(vec![
            profile("p", "reference", vec![run(1000.0, 2000.0, 0)]),
            profile("p", "head", vec![run(1000.0, 2000.0, 3)]),
        ]);
        let error = compare(&report, &args()).unwrap_err().to_string();
        assert!(error.contains("3 requests failed"), "{error}");
    }

    #[test]
    fn a_missing_variant_or_unequal_rounds_give_no_verdict() {
        let only_one = report(vec![profile("p", "reference", vec![run(1.0, 2.0, 0)])]);
        assert!(compare(&only_one, &args()).is_err());
        let unequal = report(vec![
            profile("p", "reference", vec![run(1.0, 2.0, 0), run(1.0, 2.0, 0)]),
            profile("p", "head", vec![run(1.0, 2.0, 0)]),
        ]);
        assert!(compare(&unequal, &args()).is_err());
        assert!(compare(&report(vec![]), &args()).is_err());
        let mut bad = args();
        bad.threshold_pct = -1.0;
        let (r, c) = rounds(&[1000.0], &[1.0]);
        let fine = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        assert!(compare(&fine, &bad).is_err());
    }

    #[test]
    fn the_summary_has_the_numbers_and_the_commits() {
        let (r, c) = rounds(&[1000.0, 1000.0, 1000.0], &[1.10, 0.90, 1.12]);
        let report = report(vec![
            profile("one-core-c1", "reference", r),
            profile("one-core-c1", "head", c),
        ]);
        let text = summary(&compare(&report, &args()).unwrap());
        assert!(text.starts_with("**Regression**"), "{text}");
        assert!(text.contains("- Head: bbbb\n- Last good: aaaa"), "{text}");
        assert!(
            text.contains(
                "| one-core-c1 | 1000 µs | 1100 µs | **110.0 %** | 2000 µs | 2000 µs | 100.0 % |"
            ),
            "{text}"
        );
        assert!(
            text.contains("- one-core-c1: p50 110.0, 90.0, 112.0; p99 100.0, 100.0, 100.0"),
            "{text}"
        );
        assert!(
            text.contains("oldest first (2):\n\n- cccc\n- bbbb\n"),
            "{text}"
        );
    }

    #[test]
    fn more_rounds_from_a_second_report_join_the_median() {
        // Five rounds flag 110 %; five more at 100 % bring the median of
        // ten to 100 %: the flag was not confirmed.
        let (r, c) = rounds(&[1000.0; 5], &[1.10, 1.10, 1.10, 0.95, 1.0]);
        let first = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        assert_eq!(
            compare(&first, &args()).unwrap().verdict,
            Verdict::Regression
        );
        let (r, c) = rounds(&[1000.0; 5], &[1.0; 5]);
        let more = report(vec![profile("p", "head", c), profile("p", "reference", r)]);
        let merged = merge_rounds(first, vec![more]).unwrap();
        let comparison = compare(&merged, &args()).unwrap();
        assert_eq!(comparison.profiles[0].rounds, 10);
        assert_eq!(comparison.profiles[0].p50.median_ratio_pct, 100.0);
        assert_eq!(comparison.verdict, Verdict::Pass);
    }

    #[test]
    fn merging_needs_the_same_profiles_and_variants() {
        let one = |variant: &str| report(vec![profile("p", variant, vec![run(1.0, 2.0, 0)])]);
        assert!(merge_rounds(one("head"), vec![one("other")]).is_err());
        let a = merge_rounds(one("head"), vec![one("head"), one("head")]).unwrap();
        assert_eq!(a.profiles[0].runs.len(), 3);
    }

    #[test]
    fn the_comparison_round_trips_as_json() {
        let (r, c) = rounds(&[1000.0], &[1.0]);
        let report = report(vec![profile("p", "reference", r), profile("p", "head", c)]);
        let comparison = compare(&report, &args()).unwrap();
        let json = serde_json::to_value(&comparison).unwrap();
        assert_eq!(json["verdict"], "pass");
        let back: Comparison = serde_json::from_value(json).unwrap();
        assert_eq!(back, comparison);
    }
}
