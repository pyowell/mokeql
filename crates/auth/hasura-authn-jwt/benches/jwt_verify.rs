//! Wall time of JWT verification (#153): RS256 with a 2048-bit key next to
//! RS256 with a 3072-bit key, the same two cases as `iai_jwt_verify.rs`.
//!
//! - `jwt_verify/<case>`: one bearer-token verification as the engine runs it
//!   with the verified-token cache off (`support::Request::verify`), against
//!   the "Auth, JWT" row of spec 02 (10 µs p50 / 50 µs p99).
//! - `jwt_verify_miss/<case>`: the same with the cache on and the token not in
//!   it (the cache is emptied before each iteration, outside the timing;
//!   timing each iteration alone adds criterion's per-iteration overhead).
//! - `jwt_verify_hit/<case>`: the same with the token in the cache.
//! - `rsa_pem_parse/<case>`: the decoding key built from the PEM alone, which
//!   the engine paid per request until #156 and now pays at config load.
//!
//! criterion's median and its interval are in
//! `target/criterion/<group>/<case>/new/estimates.json` (`median`).
//!
//! Run on one pinned core, on boat, from this crate's folder:
//! `taskset -c 2 cargo bench --bench jwt_verify`.

#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use jsonwebtoken::DecodingKey;
use support::{CASES, Cache, Request};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn bench_verify(c: &mut Criterion) {
    let mut group = c.benchmark_group("jwt_verify");
    for case in CASES {
        let request = Request::new(case, Cache::Off);
        group.bench_function(case.name, |b| b.iter(|| black_box(&request).verify()));
    }
    group.finish();
}

fn bench_verify_miss(c: &mut Criterion) {
    let mut group = c.benchmark_group("jwt_verify_miss");
    for case in CASES {
        let request = Request::new(case, Cache::On);
        group.bench_function(case.name, |b| {
            b.iter_batched(
                || request.clear_cache(),
                |()| black_box(&request).verify(),
                // One setup per iteration: a batch of setups would leave
                // all but its first iteration hitting the cache.
                BatchSize::PerIteration,
            );
        });
    }
    group.finish();
}

fn bench_verify_hit(c: &mut Criterion) {
    let mut group = c.benchmark_group("jwt_verify_hit");
    for case in CASES {
        let request = Request::new(case, Cache::On);
        request.verify();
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

criterion_group!(
    benches,
    bench_verify,
    bench_verify_miss,
    bench_verify_hit,
    bench_rsa_pem_parse
);
criterion_main!(benches);
