//! Table arithmetic works on paired, unrounded nanoseconds.
#[test]
fn pairs_before_taking_the_median() {
    // The ratio of medians would be 1.0. Per-round ratios are 2, 1, 2.
    assert_eq!(
        change(&[100., 200., 300.], &[200., 200., 600.]),
        "+100.0% [+0.0,+100.0]"
    );
}

use latency_harness::stats::median;

fn change(base: &[f64], loaded: &[f64]) -> String {
    assert_eq!(base.len(), loaded.len());
    let ratios: Vec<_> = base
        .iter()
        .zip(loaded)
        .map(|(a, b)| {
            assert!(*a > 0. && *b > 0.);
            (b / a - 1.) * 100.
        })
        .collect();
    let min = ratios.iter().copied().reduce(f64::min).unwrap();
    let max = ratios.iter().copied().reduce(f64::max).unwrap();
    format!("{:+.1}% [{min:+.1},{max:+.1}]", median(&ratios).unwrap())
}

use super::{MIB, Summary};
use std::fmt::Write as _;

#[derive(Default)]
pub(super) struct Runs(Vec<Run>);

struct Run {
    count: usize,
    arm: String,
    op: &'static str,
    times: [f64; 2],
    peak: u64,
    cap: usize,
}
impl Runs {
    pub fn add(&mut self, arm: &str, op: &'static str, v: Vec<u64>, peak: u64, cap: usize) {
        let s = Summary::from_samples(v).unwrap();
        if op == "graphql" {
            print!("E {arm} {peak}");
        }
        print!(" {}:{}/{}", s.count, s.p50, s.p99);
        self.0.push(Run {
            count: s.count,
            arm: arm.to_owned(),
            op,
            times: [s.p50 as f64, s.p99 as f64],
            peak,
            cap,
        });
    }

    fn series(&self, arm: &str, op: &str, i: usize) -> Vec<f64> {
        self.0
            .iter()
            .filter(|r| r.arm == arm && r.op == op)
            .map(|r| r.times[i])
            .collect()
    }

    pub fn ordinary(&self, pairs: &[(&str, &str)]) {
        println!(
            "\n| Control → trial | Path | Control µs | Trial µs | Paired Δ p50 % [range] | Paired Δ p99 % [range] | Free MiB* |"
        );
        println!("|---|---|---:|---:|---:|---:|---:|");
        for &(base, trial) in pairs {
            for op in ["graphql", "mcp"] {
                let mut cells = String::new();
                for arm in [base, trial] {
                    let [a, b] = [0, 1].map(|i| median(&self.series(arm, op, i)).unwrap() / 1000.);
                    write!(cells, " {a:.0}/{b:.0} |").unwrap();
                }
                for i in [0, 1] {
                    write!(
                        cells,
                        " {} |",
                        change(&self.series(base, op, i), &self.series(trial, op, i))
                    )
                    .unwrap();
                }
                let used = self
                    .0
                    .iter()
                    .filter(|r| r.arm == trial)
                    .map(|r| r.peak + r.cap as u64)
                    .max()
                    .unwrap();
                let spare = 16_384. - used as f64 / MIB as f64;
                println!("| {base} → {trial} | {op} |{cells} {spare:.1} |");
            }
        }
    }
    pub fn tables(&self, pairs: &[(&str, &str)]) {
        self.ordinary(pairs);
        println!("\n| Arm | Operation | n/round | p50 µs [range] | p99 µs [range] |");
        println!("|---|---|---:|---:|---:|");
        let mut seen = std::collections::BTreeSet::new();
        for &arm in pairs.iter().flat_map(|(a, b)| [a, b]) {
            if !seen.insert(arm) {
                continue;
            }
            for op in ["save", "first", "next", "retry", "max", "drop", "lag"] {
                let mut line = String::new();
                for i in [0, 1] {
                    let values = self.series(arm, op, i);
                    if values.is_empty() {
                        break;
                    }
                    let low = values.iter().copied().reduce(f64::min).unwrap() / 1000.;
                    let high = values.iter().copied().reduce(f64::max).unwrap() / 1000.;
                    let mid = median(&values).unwrap() / 1000.;
                    write!(line, " {mid:.0} [{low:.0},{high:.0}] |").unwrap();
                }
                if !line.is_empty() {
                    let count = self
                        .0
                        .iter()
                        .find(|r| r.arm == arm && r.op == op)
                        .unwrap()
                        .count;
                    println!("| {arm} | {op} | {count} |{line}");
                }
            }
        }
    }
}
