//! Instruction counts of the writer, for the pull-request gate.
//!
//! `write`: the writer alone (the `RowSet`s are decoded in the setup, which is
//! not counted) on the three inputs of `rowset_write.rs`.
//!
//! `decode_and_write`: decoding the connector's bytes and writing the
//! response, for step 1 and each step 2 prototype of #83
//! (`support::variants`). Instruction counts do not decide between JSON
//! libraries (a SIMD instruction does more work than another); they guard
//! against regressions and show what each variant executes.
//!
//! `value_tree` is left out: the gate guards the writer, and today's path is
//! not ours to keep fast.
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
use support::inputs::Input;
use support::variants::Variant;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn input(name: &str) -> Input {
    support::inputs::inputs()
        .into_iter()
        .find(|input| input.name == name)
        .unwrap_or_else(|| panic!("no input named {name}"))
}

/// Setup: the input's `RowSet`s and its shape, and an output buffer.
fn setup(name: &str) -> (Vec<RowSet>, RootShape, Vec<u8>) {
    let input = input(name);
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

/// Setup: the variant, the input's bytes (`wide_10000` is generated here,
/// not counted) and shape, and an output buffer.
fn setup_bytes((variant, name): (Variant, &str)) -> (Variant, &'static [u8], RootShape, Vec<u8>) {
    let input = input(name);
    (
        variant,
        input.bytes,
        (input.root)(),
        Vec::with_capacity(128),
    )
}

#[library_benchmark]
#[bench::step1_reference_50(args = ((Variant::Step1, "reference_50")), setup = setup_bytes)]
#[bench::step1_track_1000(args = ((Variant::Step1, "track_1000")), setup = setup_bytes)]
#[bench::step1_wide_10000(args = ((Variant::Step1, "wide_10000")), setup = setup_bytes)]
#[bench::step2_reference_50(args = ((Variant::Step2, "reference_50")), setup = setup_bytes)]
#[bench::step2_track_1000(args = ((Variant::Step2, "track_1000")), setup = setup_bytes)]
#[bench::step2_wide_10000(args = ((Variant::Step2, "wide_10000")), setup = setup_bytes)]
#[bench::raw_borrowed_reference_50(args = ((Variant::RawBorrowed, "reference_50")), setup = setup_bytes)]
#[bench::raw_borrowed_track_1000(args = ((Variant::RawBorrowed, "track_1000")), setup = setup_bytes)]
#[bench::raw_borrowed_wide_10000(args = ((Variant::RawBorrowed, "wide_10000")), setup = setup_bytes)]
#[bench::raw_owned_reference_50(args = ((Variant::RawOwned, "reference_50")), setup = setup_bytes)]
#[bench::raw_owned_track_1000(args = ((Variant::RawOwned, "track_1000")), setup = setup_bytes)]
#[bench::raw_owned_wide_10000(args = ((Variant::RawOwned, "wide_10000")), setup = setup_bytes)]
#[bench::sonic_lazy_reference_50(args = ((Variant::SonicLazy, "reference_50")), setup = setup_bytes)]
#[bench::sonic_lazy_track_1000(args = ((Variant::SonicLazy, "track_1000")), setup = setup_bytes)]
#[bench::sonic_lazy_wide_10000(args = ((Variant::SonicLazy, "wide_10000")), setup = setup_bytes)]
#[bench::simd_tape_reference_50(args = ((Variant::SimdTape, "reference_50")), setup = setup_bytes)]
#[bench::simd_tape_track_1000(args = ((Variant::SimdTape, "track_1000")), setup = setup_bytes)]
#[bench::simd_tape_wide_10000(args = ((Variant::SimdTape, "wide_10000")), setup = setup_bytes)]
// Returns the output, so that freeing it is not counted.
fn decode_and_write(
    (variant, bytes, root, mut out): (Variant, &'static [u8], RootShape, Vec<u8>),
) -> (RootShape, Vec<u8>) {
    variant
        .decode_and_write(black_box(bytes), black_box(&root), &mut out)
        .expect("input writes");
    (root, out)
}

library_benchmark_group!(
    name = rowset_write;
    benchmarks = write, decode_and_write
);

main!(library_benchmark_groups = rowset_write);
