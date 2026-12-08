//! Wall time of JWT verification (#153): RS256 with a 2048-bit key next to
//! RS256 with a 3072-bit key, the same two cases as `iai_jwt_verify.rs`.
//!
//! - `jwt_verify/<case>`: one bearer-token verification as the engine runs it
//!   (`support::Request::verify`), against the "Auth, JWT" row of spec 02
//!   (10 µs p50 / 50 µs p99).
//! - `rsa_pem_parse/<case>`: the decoding key built from the PEM alone, which
//!   the engine pays per request today and ADR 0020 moves to config time.
//!
//! criterion's median and its interval are in
//! `target/criterion/<group>/<case>/new/estimates.json` (`median`).
//!
//! Run on one pinned core, on boat, from this crate's folder:
//! `taskset -c 2 cargo bench --bench jwt_verify`.

#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use jsonwebtoken::DecodingKey;
use support::{CASES, Request};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn bench_verify(c: &mut Criterion) {
    let mut group = c.benchmark_group("jwt_verify");
    for case in CASES {
        let request = Request::new(case);
        group.bench_function(case.name, |b| b.iter(|| black_box(&request).verify()));
    }
    group.finish();
}

fn bench_rsa_pem_parse(c: &mut Criterion) {
    let mut group = c.benchmark_group("rsa_pem_parse");
    for case in CASES {
        let pem = case.public_key_pem.as_bytes();
        group.bench_function(case.name, |b| {
            b.iter(|| DecodingKey::from_rsa_pem(black_box(pem)).expect("the fixture key parses"));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_verify, bench_rsa_pem_parse);
criterion_main!(benches);
