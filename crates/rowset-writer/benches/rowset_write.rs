//! Time per response: the writer against the `value_tree` variant (today's
//! path), on the three inputs of ADR 0014's benchmark.
//!
//! Two measures, in one run:
//!
//! 1. criterion's median, for decoding the connector's bytes with serde_json
//!    and writing the response (`decode_and_write`), and for the write alone
//!    (`write`; `value_tree` gets a fresh copy of the rows outside the timing,
//!    since it takes them by value);
//! 2. p50 and p99 of single decode-and-writes, each timed on its own in a
//!    loop, printed as a table after criterion's output.
//!
//! Run on one pinned core, on boat:
//! `taskset -c 2 cargo bench -p rowset-writer --bench rowset_write`.

#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{BatchSize, Criterion};
use ndc_models::RowSet;
use rowset_writer::RootShape;
use support::inputs::{Input, inputs};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The ways a response is made. #83 adds the step 2 variants here.
#[derive(Clone, Copy)]
enum Variant {
    Writer,
    ValueTree,
}

const VARIANTS: [Variant; 2] = [Variant::Writer, Variant::ValueTree];

impl Variant {
    fn name(self) -> &'static str {
        match self {
            Variant::Writer => "writer",
            Variant::ValueTree => "value_tree",
        }
    }

    /// Decodes the connector's bytes and writes the response; returns its
    /// length.
    fn decode_and_write(self, bytes: &[u8], root: &RootShape) -> usize {
        let rowsets: Vec<RowSet> = serde_json::from_slice(bytes).expect("input decodes");
        self.write(rowsets, root)
    }

    fn write(self, rowsets: Vec<RowSet>, root: &RootShape) -> usize {
        match self {
            Variant::Writer => {
                // `serde_json::to_vec`'s starting size, as `value_tree` gets.
                let mut out = Vec::with_capacity(128);
                rowset_writer::write(&mut out, &rowsets, root).expect("input writes");
                out.len()
            }
            Variant::ValueTree => support::value_tree::write(rowsets, root)
                .expect("input writes")
                .0
                .len(),
        }
    }
}

fn bench_decode_and_write(c: &mut Criterion, input: &Input) {
    let root = (input.root)();
    let mut group = c.benchmark_group(format!("decode_and_write/{}", input.name));
    for variant in VARIANTS {
        group.bench_function(variant.name(), |b| {
            b.iter(|| black_box(variant.decode_and_write(black_box(input.bytes), &root)));
        });
    }
    group.finish();
}

fn bench_write(c: &mut Criterion, input: &Input) {
    let root = (input.root)();
    let rowsets: Vec<RowSet> = serde_json::from_slice(input.bytes).expect("input decodes");
    let mut group = c.benchmark_group(format!("write/{}", input.name));
    group.bench_function("writer", |b| {
        let mut out = Vec::with_capacity(128);
        b.iter(|| {
            out.clear();
            rowset_writer::write(&mut out, black_box(&rowsets), &root).expect("input writes");
            black_box(out.len())
        });
    });
    group.bench_function("value_tree", |b| {
        b.iter_batched(
            || rowsets.clone(),
            |rowsets| black_box(Variant::ValueTree.write(rowsets, &root)),
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

/// How many single responses to time per input: about two seconds each.
fn samples(input: &Input) -> usize {
    match input.name {
        "reference_50" => 40_000,
        "track_1000" => 4_000,
        _ => 400,
    }
}

/// p50 and p99 of single decode-and-writes, timed one by one.
fn latency_report() {
    println!();
    println!("Single decode-and-writes, timed one by one (µs per response):");
    println!("| input | variant | samples | p50 | p99 | mean | response bytes |");
    println!("| --- | --- | ---: | ---: | ---: | ---: | ---: |");
    for input in inputs() {
        let root = (input.root)();
        let count = samples(&input);
        for variant in VARIANTS {
            for _ in 0..count / 10 {
                black_box(variant.decode_and_write(input.bytes, &root));
            }
            let mut times: Vec<Duration> = Vec::with_capacity(count);
            let mut length = 0;
            for _ in 0..count {
                let start = Instant::now();
                length = black_box(variant.decode_and_write(black_box(input.bytes), &root));
                times.push(start.elapsed());
            }
            times.sort_unstable();
            let micros = |d: Duration| d.as_secs_f64() * 1e6;
            let percentile = |p: usize| micros(times[(times.len() * p / 100).min(times.len() - 1)]);
            #[allow(clippy::cast_precision_loss)] // a few thousand samples
            let mean = micros(times.iter().sum::<Duration>()) / times.len() as f64;
            println!(
                "| {} | {} | {} | {:.1} | {:.1} | {:.1} | {} |",
                input.name,
                variant.name(),
                count,
                percentile(50),
                percentile(99),
                mean,
                length
            );
        }
    }
}

fn main() {
    let mut c = Criterion::default().configure_from_args();
    for input in inputs() {
        bench_decode_and_write(&mut c, &input);
        bench_write(&mut c, &input);
    }
    c.final_summary();
    // `cargo bench -- --list` and filtered runs only want criterion's part.
    if std::env::args().skip(1).all(|arg| arg == "--bench") {
        latency_report();
    }
}
