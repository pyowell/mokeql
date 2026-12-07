//! The harness's percentile maths: nearest-rank percentiles over every
//! recorded latency sample, and the spread between repeated runs.
//!
//! Percentiles are given in hundred-thousandths (p99.9 is 99 900), so that no
//! floating-point rounding can move a rank: `0.999 * 1000` is not exactly 999
//! in `f64`, and the nearest rank would jump to the 1000th sample.

/// A percentile, in hundred-thousandths of the samples (p50 is 50 000).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Percentile(u32);

impl Percentile {
    pub const P50: Self = Self(50_000);
    pub const P95: Self = Self(95_000);
    pub const P99: Self = Self(99_000);
    pub const P99_9: Self = Self(99_900);
    const WHOLE: u128 = 100_000;

    /// A percentile from hundred-thousandths, `1..=100_000`.
    pub fn from_hundred_thousandths(value: u32) -> Option<Self> {
        (1..=100_000).contains(&value).then_some(Self(value))
    }
}

/// The nearest-rank percentile of `sorted` (ascending): the smallest sample
/// such that at least that share of the samples is less than or equal to it,
/// i.e. the sample at rank `ceil(n * p)`, counting from 1. `None` when there
/// are no samples.
pub fn percentile(sorted: &[u64], p: Percentile) -> Option<u64> {
    let n = sorted.len() as u128;
    if n == 0 {
        return None;
    }
    let rank = (n * u128::from(p.0)).div_ceil(Percentile::WHOLE).max(1);
    let index = usize::try_from(rank - 1).ok()?;
    sorted.get(index).copied()
}

/// A summary of latency samples, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub count: usize,
    pub min: u64,
    pub max: u64,
    /// The arithmetic mean, not rounded.
    pub mean: f64,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub p99_9: u64,
}

impl Summary {
    /// Summarises `samples` in any order. `None` when there are none.
    pub fn from_samples(mut samples: Vec<u64>) -> Option<Self> {
        samples.sort_unstable();
        let sorted = samples.as_slice();
        let (&min, &max) = (sorted.first()?, sorted.last()?);
        let sum: u128 = sorted.iter().map(|&s| u128::from(s)).sum();
        #[allow(clippy::cast_precision_loss, reason = "a mean is reported as a float")]
        let mean = sum as f64 / sorted.len() as f64;
        Some(Self {
            count: sorted.len(),
            min,
            max,
            mean,
            p50: percentile(sorted, Percentile::P50)?,
            p95: percentile(sorted, Percentile::P95)?,
            p99: percentile(sorted, Percentile::P99)?,
            p99_9: percentile(sorted, Percentile::P99_9)?,
        })
    }
}

/// The spread of one statistic across repeated runs, in percent: the largest
/// value minus the smallest, over the smallest. `None` with no values or when
/// the smallest is not positive.
pub fn spread_pct(values: &[f64]) -> Option<f64> {
    let min = values.iter().copied().reduce(f64::min)?;
    let max = values.iter().copied().reduce(f64::max)?;
    (min > 0.0).then(|| (max - min) / min * 100.0)
}

/// The median of one statistic across repeated runs: the middle value, or
/// the mean of the two middle values when there is an even number. `None`
/// with no values.
pub fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(sorted[n / 2]),
        _ => Some(f64::midpoint(sorted[n / 2 - 1], sorted[n / 2])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::float_cmp, reason = "exact halves")]
    fn the_median_of_runs_is_the_middle_one() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[3.0]), Some(3.0));
        assert_eq!(median(&[5.0, 1.0, 3.0]), Some(3.0));
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), Some(2.5));
    }

    /// 1..=n, in a scrambled order (a fixed permutation, so the test is
    /// deterministic and the input is not already sorted).
    fn one_to(n: u64) -> Vec<u64> {
        let mut values: Vec<u64> = (1..=n).collect();
        let len = values.len();
        for i in 0..len {
            values.swap(i, (i * 7919 + 13) % len);
        }
        values
    }

    #[test]
    fn no_samples_have_no_summary_or_percentile() {
        assert_eq!(Summary::from_samples(Vec::new()), None);
        assert_eq!(percentile(&[], Percentile::P50), None);
    }

    #[test]
    fn one_sample_is_every_percentile() {
        let s = Summary::from_samples(vec![42]).unwrap();
        assert_eq!(
            (s.count, s.min, s.max, s.p50, s.p95, s.p99, s.p99_9),
            (1, 42, 42, 42, 42, 42, 42)
        );
        assert!((s.mean - 42.0).abs() < f64::EPSILON);
    }

    #[test]
    fn one_to_a_hundred() {
        let s = Summary::from_samples(one_to(100)).unwrap();
        assert_eq!((s.min, s.max), (1, 100));
        assert_eq!((s.p50, s.p95, s.p99, s.p99_9), (50, 95, 99, 100));
        assert!((s.mean - 50.5).abs() < f64::EPSILON);
    }

    #[test]
    fn one_to_a_thousand_keeps_p99_9_off_the_maximum() {
        // ceil(1000 * 0.999) is 999; with f64 maths it rounds up to 1000.
        let s = Summary::from_samples(one_to(1000)).unwrap();
        assert_eq!((s.p50, s.p95, s.p99, s.p99_9), (500, 950, 990, 999));
    }

    #[test]
    fn one_to_ten_rounds_ranks_up() {
        // Ranks ceil(5) = 5, ceil(9.5) = 10, ceil(9.9) = 10, ceil(9.99) = 10.
        let s = Summary::from_samples(one_to(10)).unwrap();
        assert_eq!((s.p50, s.p95, s.p99, s.p99_9), (5, 10, 10, 10));
    }

    #[test]
    fn three_samples_take_the_middle_as_median() {
        assert_eq!(percentile(&[10, 20, 30], Percentile::P50), Some(20));
    }

    #[test]
    fn repeated_values_count_once_each() {
        let s = Summary::from_samples(vec![5, 1, 5, 5]).unwrap();
        assert_eq!((s.min, s.p50, s.max), (1, 5, 5));
    }

    #[test]
    fn the_lowest_percentile_is_the_minimum_and_the_highest_the_maximum() {
        let sorted: Vec<u64> = (1..=37).collect();
        let lowest = Percentile::from_hundred_thousandths(1).unwrap();
        let highest = Percentile::from_hundred_thousandths(100_000).unwrap();
        assert_eq!(percentile(&sorted, lowest), Some(1));
        assert_eq!(percentile(&sorted, highest), Some(37));
        assert_eq!(Percentile::from_hundred_thousandths(0), None);
        assert_eq!(Percentile::from_hundred_thousandths(100_001), None);
    }

    #[test]
    fn percentiles_never_decrease_and_stay_within_the_samples() {
        for n in [1, 2, 3, 7, 99, 100, 101, 999, 1000, 1001, 12_345] {
            let sorted: Vec<u64> = (1..=n).map(|i| i * 3).collect();
            let mut last = 0;
            for p in (1..=100_000).step_by(997).chain([100_000]) {
                let value =
                    percentile(&sorted, Percentile::from_hundred_thousandths(p).unwrap()).unwrap();
                assert!(value >= last, "n={n} p={p}: {value} < {last}");
                assert!(sorted.contains(&value));
                last = value;
            }
        }
    }

    #[test]
    fn the_mean_does_not_overflow() {
        let s = Summary::from_samples(vec![u64::MAX, u64::MAX]).unwrap();
        #[allow(clippy::cast_precision_loss)]
        let expected = u64::MAX as f64;
        assert!((s.mean - expected).abs() / expected < 1e-12);
    }

    #[test]
    fn spread_is_relative_to_the_smallest_run() {
        assert!((spread_pct(&[100.0, 110.0]).unwrap() - 10.0).abs() < 1e-9);
        assert!((spread_pct(&[110.0, 100.0]).unwrap() - 10.0).abs() < 1e-9);
        assert!((spread_pct(&[100.0, 150.0, 120.0]).unwrap() - 50.0).abs() < 1e-9);
        assert!(spread_pct(&[250.0]).unwrap().abs() < f64::EPSILON);
        assert_eq!(spread_pct(&[]), None);
        assert_eq!(spread_pct(&[0.0, 5.0]), None);
    }
}
