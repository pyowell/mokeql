//! `latency-harness overload-table`: engine builds compared past capacity
//! (#173). It reads the overload runs (H4) of `fleet --overload-at` reports,
//! several per build when each round ran on its own, and gives per step and
//! build the goodput, the admitted p99 against that run's single-user p99 +
//! W, the longest admitted wait and the `503`s by reason. Then, per build,
//! the three readings #173's "Done when" asks for at 150 % and 200 %:
//!
//! - **wait:** every admitted wait at most W, at every step;
//! - **p99:** in every run, the admitted p99 at most the same run's
//!   single-user p99 + W (spec 02 H4 (d));
//! - **goodput:** against the baseline build's, at each of those steps:
//!   at least its median, its median at least the baseline's worst run
//!   ("within noise"), or below that.

#![allow(
    clippy::cast_precision_loss,
    reason = "counts of rounds, far below the limits of the cast"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::fleet::{FleetReport, Point, RunKind, RunRecord};
use crate::stats::median;

/// The steps of H4's (d) and (e), in percent of the base: 1.5× and 2×.
pub const PAST_CAPACITY: [u32; 2] = [150, 200];

/// The smallest, median and largest of a reading over the runs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub min: f64,
    pub median: f64,
    pub max: f64,
}

impl Range {
    fn of(values: &[f64]) -> Option<Self> {
        Some(Self {
            min: values.iter().copied().reduce(f64::min)?,
            median: median(values)?,
            max: values.iter().copied().reduce(f64::max)?,
        })
    }
}

/// One step of one build, over its runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub build: String,
    pub percent: u32,
    pub offered_rps: f64,
    pub runs: usize,
    pub goodput_rps: Option<Range>,
    /// Successful (admitted) requests only, timed from their scheduled start.
    pub admitted_p99_us: Option<Range>,
    /// Each run's single-user p99 + W: the bound of spec 02 H4 (d).
    pub p99_bound_us: Option<Range>,
    /// Runs whose admitted p99 is within their own bound.
    pub p99_within: usize,
    pub admitted_after_wait: u64,
    /// The longest `admission_wait` of an admitted request, over the runs.
    pub admission_wait_max_us: Option<f64>,
    /// The `503`s by their reason header, summed over the runs.
    pub shed: BTreeMap<String, u64>,
    /// Timed out, reset or any status but `200` and `503`.
    pub failed: u64,
    pub connector_p99_us: Option<Range>,
}

/// How a build's goodput compares with the baseline's at one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Goodput {
    /// Its median at least the baseline's.
    AtLeast,
    /// Below the baseline's median, but within the baseline's own range:
    /// at least its worst run.
    WithinNoise,
    /// Its median below the baseline's worst run.
    Lower,
}

/// A build's readings at 150 % and 200 %.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub build: String,
    /// Every admitted wait at most W, at every step.
    pub wait_held: bool,
    /// Every run's admitted p99 within its single-user p99 + W, at 150 %
    /// and 200 %.
    pub p99_held: bool,
    /// At 150 % and 200 %.
    pub goodput_vs_baseline: Vec<GoodputAt>,
    /// The three held, goodput at least within noise.
    pub all_met: bool,
}

/// A build's goodput at one step against the baseline's; `None` where
/// either was not measured.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GoodputAt {
    pub percent: u32,
    /// The median over the baseline's median, in percent.
    pub pct_of_baseline: Option<f64>,
    pub compared: Option<Goodput>,
}

impl GoodputAt {
    const fn new(percent: u32, pct_of_baseline: Option<f64>, compared: Option<Goodput>) -> Self {
        Self {
            percent,
            pct_of_baseline,
            compared,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub wait_ms: f64,
    pub baseline: String,
    pub rows: Vec<Row>,
    pub verdicts: Vec<Verdict>,
}

/// Reads `LABEL=PATH` arguments: each path a `fleet` report, whose overload
/// runs go to its label's build. A label may be given more than once, one
/// report per round; the builds keep the order of their first label.
pub fn read(reports: &[String]) -> anyhow::Result<Vec<(String, Vec<RunRecord>)>> {
    let mut builds: Vec<(String, Vec<RunRecord>)> = Vec::new();
    for arg in reports {
        let Some((label, path)) = arg.split_once('=') else {
            bail!("`{arg}` is not LABEL=PATH");
        };
        let path = Path::new(path);
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let report: FleetReport = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a fleet report", path.display()))?;
        let runs = report
            .runs
            .into_iter()
            .filter(|run| run.kind == RunKind::Overload);
        match builds.iter_mut().find(|(l, _)| l == label) {
            Some((_, kept)) => kept.extend(runs),
            None => builds.push((label.to_owned(), runs.collect())),
        }
    }
    Ok(builds)
}

/// The table of `builds`, judged with W = `wait_ms` against the build
/// labelled `baseline` (the first if `None`).
pub fn table(
    builds: &[(String, Vec<RunRecord>)],
    baseline: Option<&str>,
    wait_ms: f64,
) -> anyhow::Result<Table> {
    let baseline = match baseline {
        Some(label) => label.to_owned(),
        None => builds.first().context("no build to compare")?.0.clone(),
    };
    if !builds.iter().any(|(label, _)| *label == baseline) {
        bail!("no build is labelled {baseline}");
    }
    let wait_us = wait_ms * 1_000.0;
    let mut percents: Vec<u32> = builds
        .iter()
        .flat_map(|(_, runs)| runs.iter().flat_map(|run| &run.steps))
        .map(|step| step.percent)
        .collect();
    // In the order the overload steps run: 100, 150, 200, then back to 50.
    percents.sort_by_key(|&p| (p < 100, p));
    percents.dedup();
    let mut rows = Vec::new();
    for &percent in &percents {
        for (label, runs) in builds {
            if let Some(row) = row(label, runs, percent, wait_us) {
                rows.push(row);
            }
        }
    }
    let base_rows: Vec<&Row> = rows.iter().filter(|r| r.build == baseline).collect();
    let verdicts = builds
        .iter()
        .map(|(label, _)| {
            let mine: Vec<&Row> = rows.iter().filter(|r| r.build == *label).collect();
            verdict(label, &mine, &base_rows, wait_us)
        })
        .collect();
    Ok(Table {
        wait_ms,
        baseline,
        rows,
        verdicts,
    })
}

fn row(label: &str, runs: &[RunRecord], percent: u32, wait_us: f64) -> Option<Row> {
    let steps: Vec<(&RunRecord, &Point)> = runs
        .iter()
        .filter_map(|run| Some((run, run.steps.iter().find(|s| s.percent == percent)?)))
        .collect();
    if steps.is_empty() {
        return None;
    }
    let pick = |f: fn(&Point) -> Option<f64>| -> Vec<f64> {
        steps.iter().filter_map(|(_, step)| f(step)).collect()
    };
    let bounds: Vec<(f64, Option<f64>)> = steps
        .iter()
        .filter_map(|(run, step)| {
            let single = run.single_user.as_ref()?.p99_us?;
            Some((single + wait_us, step.p99_us))
        })
        .collect();
    let mut shed = BTreeMap::new();
    for (_, step) in &steps {
        for (reason, n) in &step.shed_reasons {
            *shed.entry(reason.clone()).or_insert(0) += n;
        }
    }
    Some(Row {
        build: label.to_owned(),
        percent,
        offered_rps: median(&pick(|s| Some(s.offered_rps))).unwrap_or(0.0),
        runs: steps.len(),
        goodput_rps: Range::of(&pick(|s| Some(s.goodput_rps))),
        admitted_p99_us: Range::of(&pick(|s| s.p99_us)),
        p99_bound_us: Range::of(&bounds.iter().map(|(b, _)| *b).collect::<Vec<_>>()),
        p99_within: bounds
            .iter()
            .filter(|(bound, p99)| p99.is_some_and(|p| p <= *bound))
            .count(),
        admitted_after_wait: steps.iter().map(|(_, s)| s.admitted_after_wait).sum(),
        admission_wait_max_us: pick(|s| s.admission_wait_max_us)
            .into_iter()
            .reduce(f64::max),
        shed,
        failed: steps.iter().map(|(_, s)| s.errors).sum(),
        connector_p99_us: Range::of(&pick(|s| s.connector_p99_us)),
    })
}

fn verdict(label: &str, mine: &[&Row], base: &[&Row], wait_us: f64) -> Verdict {
    let wait_held = mine
        .iter()
        .all(|r| r.admission_wait_max_us.is_none_or(|w| w <= wait_us));
    let past: Vec<&&Row> = mine
        .iter()
        .filter(|r| PAST_CAPACITY.contains(&r.percent))
        .collect();
    let p99_held = !past.is_empty() && past.iter().all(|r| r.runs > 0 && r.p99_within == r.runs);
    let goodput_vs_baseline: Vec<GoodputAt> = PAST_CAPACITY
        .iter()
        .map(|&percent| {
            let at = |rows: &[&Row]| {
                rows.iter()
                    .find(|r| r.percent == percent)
                    .and_then(|r| r.goodput_rps)
            };
            match (at(mine), at(base)) {
                (Some(g), Some(b)) if b.median > 0.0 => {
                    let pct = (g.median / b.median * 1_000.0).round() / 10.0;
                    let compared = if g.median >= b.median {
                        Goodput::AtLeast
                    } else if g.median >= b.min {
                        Goodput::WithinNoise
                    } else {
                        Goodput::Lower
                    };
                    GoodputAt::new(percent, Some(pct), Some(compared))
                }
                _ => GoodputAt::new(percent, None, None),
            }
        })
        .collect();
    let goodput_kept = goodput_vs_baseline
        .iter()
        .all(|g| matches!(g.compared, Some(Goodput::AtLeast | Goodput::WithinNoise)));
    Verdict {
        build: label.to_owned(),
        wait_held,
        p99_held,
        all_met: wait_held && p99_held && goodput_kept,
        goodput_vs_baseline,
    }
}

/// The table and the verdicts as Markdown, durations in milliseconds.
pub fn markdown(table: &Table) -> String {
    let ms = |us: f64| format!("{:.1}", us / 1_000.0);
    let range_ms =
        |r: Option<Range>| r.map_or_else(|| "–".into(), |r| format!("{}–{}", ms(r.min), ms(r.max)));
    let range_rps = |r: Option<Range>| {
        r.map_or_else(
            || "–".into(),
            |r| format!("{:.0}–{:.0}", r.min.round(), r.max.round()),
        )
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "| Offered | Build | Goodput (req/s) | Admitted p99 (ms) | Single-user p99 + W (ms) | \
         Runs within | Longest admitted wait (ms) | Admitted after a wait | Shed by reason | \
         Failed | Connector p99 (ms) |"
    );
    let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|---|---|");
    for r in &table.rows {
        let shed = if r.shed.is_empty() {
            "0".to_owned()
        } else {
            r.shed
                .iter()
                .map(|(reason, n)| format!("{reason} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            out,
            "| {:.0} req/s ({} %) | {} | {} | {} | {} | {}/{} | {} | {} | {} | {} | {} |",
            r.offered_rps,
            r.percent,
            r.build,
            range_rps(r.goodput_rps),
            range_ms(r.admitted_p99_us),
            range_ms(r.p99_bound_us),
            r.p99_within,
            r.runs,
            r.admission_wait_max_us.map_or_else(|| "–".into(), ms),
            r.admitted_after_wait,
            shed,
            r.failed,
            range_ms(r.connector_p99_us),
        );
    }
    let _ = writeln!(
        out,
        "\n| Build | Every admitted wait ≤ {} ms | Admitted p99 ≤ single-user p99 + W at 150 % and \
         200 % | Goodput at 150 % / 200 % against {} | All three |",
        table.wait_ms, table.baseline
    );
    let _ = writeln!(out, "|---|---|---|---|---|");
    let yes = |b: bool| if b { "yes" } else { "no" };
    for v in &table.verdicts {
        let goodput = v
            .goodput_vs_baseline
            .iter()
            .map(|g| match (g.pct_of_baseline, g.compared) {
                (Some(pct), Some(compared)) => format!(
                    "{pct} % ({})",
                    match compared {
                        Goodput::AtLeast => "at least",
                        Goodput::WithinNoise => "within noise",
                        Goodput::Lower => "lower",
                    }
                ),
                _ => "–".into(),
            })
            .collect::<Vec<_>>()
            .join(" / ");
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            v.build,
            yes(v.wait_held),
            yes(v.p99_held),
            goodput,
            yes(v.all_met)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload::Http;

    fn step(percent: u32, goodput: f64, p99: f64, wait_max: Option<f64>) -> Point {
        Point {
            percent,
            offered_rps: f64::from(percent) * 10.0,
            goodput_rps: goodput,
            p99_us: Some(p99),
            admission_wait_max_us: wait_max,
            admitted_after_wait: u64::from(wait_max.is_some()),
            shed_reasons: [("wait_timeout".to_owned(), 3), ("queue_full".to_owned(), 1)]
                .into_iter()
                .collect(),
            ..Point::default()
        }
    }

    fn run(single_p99: f64, steps: Vec<Point>) -> RunRecord {
        RunRecord {
            kind: RunKind::Overload,
            round: 1,
            http: Http::Http1,
            nodes: 1,
            sessions: 1_000,
            stated_rps: 1_000.0,
            single_user: Some(Point {
                p99_us: Some(single_p99),
                ..Point::default()
            }),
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

    /// A baseline whose p99 is far past single-user + W, and a build that
    /// holds every bound with a little less goodput, within noise.
    fn builds() -> Vec<(String, Vec<RunRecord>)> {
        let base = |goodput: f64| {
            run(
                5_000.0,
                vec![
                    step(50, 500.0, 6_000.0, None),
                    step(150, goodput, 400_000.0, Some(200_000.0)),
                    step(200, goodput - 100.0, 500_000.0, Some(250_000.0)),
                    step(100, 900.0, 300_000.0, Some(150_000.0)),
                ],
            )
        };
        let tuned = |goodput: f64, single: f64| {
            run(
                single,
                vec![
                    step(100, 900.0, 12_000.0, Some(9_000.0)),
                    step(150, goodput, 14_000.0, Some(10_000.0)),
                    step(200, goodput - 100.0, 14_500.0, Some(8_000.0)),
                ],
            )
        };
        vec![
            ("L=256".into(), vec![base(1_000.0), base(1_200.0)]),
            (
                "L=64".into(),
                vec![tuned(1_050.0, 5_000.0), tuned(1_090.0, 4_600.0)],
            ),
        ]
    }

    #[test]
    fn each_step_of_each_build_reads_across_its_runs() {
        let table = table(&builds(), None, 10.0).unwrap();
        assert_eq!(table.baseline, "L=256");
        let order: Vec<(u32, &str)> = table
            .rows
            .iter()
            .map(|r| (r.percent, r.build.as_str()))
            .collect();
        assert_eq!(
            order,
            [
                (100, "L=256"),
                (100, "L=64"),
                (150, "L=256"),
                (150, "L=64"),
                (200, "L=256"),
                (200, "L=64"),
                (50, "L=256"),
            ]
        );
        let r = &table.rows[3];
        assert_eq!(r.runs, 2);
        assert_eq!(
            r.goodput_rps,
            Some(Range {
                min: 1_050.0,
                median: 1_070.0,
                max: 1_090.0
            })
        );
        // 14 ms against 15 ms and 14.6 ms.
        assert_eq!(r.p99_within, 2);
        assert_eq!(r.admission_wait_max_us, Some(10_000.0));
        assert_eq!(r.admitted_after_wait, 2);
        assert_eq!(r.shed["wait_timeout"], 6);
        assert_eq!(r.shed["queue_full"], 2);
    }

    #[test]
    fn the_verdicts_read_wait_p99_and_goodput_against_the_baseline() {
        let table = table(&builds(), None, 10.0).unwrap();
        let base = &table.verdicts[0];
        assert!(!base.wait_held && !base.p99_held && !base.all_met);
        assert_eq!(
            base.goodput_vs_baseline[0],
            GoodputAt::new(150, Some(100.0), Some(Goodput::AtLeast))
        );
        let tuned = &table.verdicts[1];
        assert!(tuned.wait_held && tuned.p99_held, "{tuned:?}");
        // 1,070 against 1,100: below the median, above the worst run.
        assert_eq!(
            tuned.goodput_vs_baseline,
            [
                GoodputAt::new(150, Some(97.3), Some(Goodput::WithinNoise)),
                GoodputAt::new(200, Some(97.0), Some(Goodput::WithinNoise)),
            ]
        );
        assert!(tuned.all_met);
        let text = markdown(&table);
        assert!(text.contains("| 1500 req/s (150 %) | L=64 | 1050–1090 | 14.0–14.0 | 14.6–15.0 | 2/2 | 10.0 | 2 | queue_full 2, wait_timeout 6 | 0 | – |"), "{text}");
        assert!(
            text.contains(
                "| L=64 | yes | yes | 97.3 % (within noise) / 97 % (within noise) | yes |"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_wait_past_w_a_p99_past_its_bound_or_lower_goodput_fails() {
        let mut builds = builds();
        builds[1].1[0].steps[2].admission_wait_max_us = Some(10_001.0);
        builds[1].1[1].steps[1].p99_us = Some(14_700.0);
        for run in &mut builds[1].1 {
            run.steps[1].goodput_rps = 500.0;
        }
        let tuned = &table(&builds, Some("L=256"), 10.0).unwrap().verdicts[1];
        assert!(!tuned.wait_held && !tuned.p99_held && !tuned.all_met);
        assert_eq!(tuned.goodput_vs_baseline[0].compared, Some(Goodput::Lower));
        assert!(table(&builds, Some("L=32"), 10.0).is_err());
        // One run reaching the baseline's worst is not enough: the median
        // must (975 against a worst of 1,000).
        builds[1].1[0].steps[1].goodput_rps = 900.0;
        builds[1].1[1].steps[1].goodput_rps = 1_050.0;
        let tuned = &table(&builds, None, 10.0).unwrap().verdicts[1];
        assert_eq!(tuned.goodput_vs_baseline[0].compared, Some(Goodput::Lower));
    }
}
