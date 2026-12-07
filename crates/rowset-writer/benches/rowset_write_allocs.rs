//! Allocations per response (dhat): the writer against the `value_tree`
//! variant (today's path), on the three inputs of ADR 0014's benchmark, for
//! the write alone and for decoding plus writing.
//!
//! `cargo bench -p rowset-writer --bench rowset_write_allocs` prints a table.
//! dhat replaces the allocator, so this target times nothing.

#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

use ndc_models::RowSet;
use support::inputs::inputs;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

/// Allocations (blocks) and bytes allocated while `f` runs.
fn count(f: impl FnOnce()) -> (u64, u64) {
    let before = dhat::HeapStats::get();
    f();
    let after = dhat::HeapStats::get();
    (
        after.total_blocks - before.total_blocks,
        after.total_bytes - before.total_bytes,
    )
}

fn main() {
    let _profiler = dhat::Profiler::builder().testing().build();
    println!("Allocations per response (dhat):");
    println!(
        "| input | variant | write: blocks | write: bytes | decode and write: blocks | decode and write: bytes |"
    );
    println!("| --- | --- | ---: | ---: | ---: | ---: |");
    for input in inputs() {
        let root = (input.root)();
        let decode = || serde_json::from_slice::<Vec<RowSet>>(input.bytes).expect("input decodes");

        let rowsets = decode();
        let write = count(|| {
            let mut out = Vec::with_capacity(128);
            rowset_writer::write(&mut out, &rowsets, &root).expect("input writes");
        });
        let both = count(|| {
            let rowsets = decode();
            let mut out = Vec::with_capacity(128);
            rowset_writer::write(&mut out, &rowsets, &root).expect("input writes");
        });
        println!(
            "| {} | writer | {} | {} | {} | {} |",
            input.name, write.0, write.1, both.0, both.1
        );

        let rowsets = decode();
        let write = count(|| {
            support::value_tree::write(rowsets, &root).expect("input writes");
        });
        let both = count(|| {
            support::value_tree::write(decode(), &root).expect("input writes");
        });
        println!(
            "| {} | value_tree | {} | {} | {} | {} |",
            input.name, write.0, write.1, both.0, both.1
        );
    }
}
