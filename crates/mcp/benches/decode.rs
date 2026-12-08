//! Time of one tool-call decode: the MCP twin of the reference query
//! `albums_artist_50` (`query_albums` with `fields`, `order_by`, `limit: 50`
//! and an `include` of `Artist`), from the argument bytes to a `QueryRequest`
//! and its output shape. Part of the "MCP layer, its own time" budget of
//! ADR 0017 (20 µs p50, 60 µs p99).
//!
//! ```text
//! .github/boat/run cargo bench --locked -p mcp --bench decode
//! ```
//!
//! The catalog is built once, outside the measurement; the decoded call is
//! dropped inside it, as a request drops it.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use open_dds::permissions::Role;

mod common;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn bench_decode(c: &mut Criterion) {
    let catalog = common::chinook_catalog();
    let role = Role::new(common::ROLE);
    c.bench_function("mcp_decode/albums_artist_50", |b| {
        b.iter(|| {
            catalog
                .decode_call(
                    black_box(&role),
                    black_box(common::TOOL),
                    black_box(common::ARGUMENTS),
                )
                .expect("the tool exists")
                .expect("the call decodes")
        });
    });
}

criterion_group!(benches, bench_decode);
criterion_main!(benches);
