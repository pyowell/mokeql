//! Instruction counts of one tool-call decode, for the pull-request gate.
//!
//! The MCP twin of the reference query `albums_artist_50`: `query_albums` with
//! `fields`, `order_by`, `limit: 50` and an `include` of `Artist`, decoded from
//! its argument bytes into a `QueryRequest` and its output shape (ADR 0016,
//! "Instruction-count gate"). The catalog is built in the setup, which is not
//! counted; the decoded call is returned, so freeing it is not counted either.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace on a
//! pull request's head and on its merge base, and fails on an instruction-count
//! regression over 3%. Needs Linux, valgrind and `iai-callgrind-runner`
//! (`.github/boat/setup --bench`).

use std::hint::black_box;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use mcp::{Catalog, DecodedCall};
use open_dds::permissions::Role;

mod common;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn setup() -> (Catalog, Role) {
    (common::chinook_catalog(), Role::new(common::ROLE))
}

#[library_benchmark]
#[bench::albums_artist_50(setup())]
fn decode(input: (Catalog, Role)) -> ((Catalog, Role), DecodedCall) {
    let (catalog, role) = &input;
    let call = catalog
        .decode_call(
            black_box(role),
            black_box(common::TOOL),
            black_box(common::ARGUMENTS),
        )
        .expect("the tool exists")
        .expect("the call decodes");
    (input, call)
}

library_benchmark_group!(
    name = mcp_decode;
    benchmarks = decode
);

main!(library_benchmark_groups = mcp_decode);
