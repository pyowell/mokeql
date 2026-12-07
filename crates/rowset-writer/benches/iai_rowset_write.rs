//! Instruction counts of the writer, for the pull-request gate.
//!
//! The writer alone (the `RowSet`s are decoded in the setup, which is not
//! counted) on the three inputs of `rowset_write.rs`. `value_tree` is left
//! out: the gate guards the writer, and today's path is not ours to keep fast.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace
//! on a pull request's head and on its merge base, and fails on an
//! instruction-count regression over 3%. Needs Linux, valgrind and
//! `iai-callgrind-runner` (`.github/boat/setup --bench`).

#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use ndc_models::RowSet;
use rowset_writer::RootShape;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Setup: the input's `RowSet`s and its shape, and an output buffer.
fn setup(name: &str) -> (Vec<RowSet>, RootShape, Vec<u8>) {
    let input = support::inputs::inputs()
        .into_iter()
        .find(|input| input.name == name)
        .unwrap_or_else(|| panic!("no input named {name}"));
    let rowsets = serde_json::from_slice(input.bytes).expect("input decodes");
    (rowsets, (input.root)(), Vec::with_capacity(128))
}

#[library_benchmark]
#[bench::reference_50(args = ("reference_50"), setup = setup)]
#[bench::track_1000(args = ("track_1000"), setup = setup)]
#[bench::wide_10000(args = ("wide_10000"), setup = setup)]
// Returns its inputs, so that freeing them is not counted.
fn write(
    (rowsets, root, mut out): (Vec<RowSet>, RootShape, Vec<u8>),
) -> (Vec<RowSet>, RootShape, Vec<u8>) {
    rowset_writer::write(&mut out, black_box(&rowsets), black_box(&root)).expect("input writes");
    (rowsets, root, out)
}

library_benchmark_group!(
    name = rowset_write;
    benchmarks = write
);

main!(library_benchmark_groups = rowset_write);
