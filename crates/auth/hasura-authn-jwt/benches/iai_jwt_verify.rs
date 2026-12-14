//! Instruction counts of JWT verification (#153), for the pull-request gate:
//! RS256 with a 2048-bit key next to RS256 with a 3072-bit key, the size some
//! identity providers now sign with.
//!
//! `verify`: one bearer-token verification as the engine runs it with the
//! verified-token cache off (`support::Request::verify`: header parse,
//! signature check, claim validation, claims decode, identity; the decoding
//! key is built at config load since #156). The config, the request's headers
//! and the HTTP client are built in the setup, which is not counted, and
//! leaked, so nothing is dropped inside the measured function but what the
//! call itself drops.
//!
//! `verify_miss`: the same with the cache on and the token not in it: `verify`
//! plus the token's digest, the lookup and the insert (#156).
//!
//! `verify_hit`: the same with the token already in the cache (verified once
//! in the setup): digest, lookup, `exp` and `nbf` re-check, identity (#156).
//!
//! `rsa_pem_parse`: building the decoding key from the PEM, which the engine
//! paid on every request until #156 and now pays once, at config load
//! (ADR 0020, section 3). The key it returns is dropped outside the count.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace
//! on a pull request's head and on its merge base, and fails on an
//! instruction-count regression over 3%. Needs Linux, valgrind and
//! `iai-callgrind-runner` (`.github/boat/setup --bench`).

#[path = "../../maintenance_clock.rs"]
mod maintenance_clock;
#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use jsonwebtoken::DecodingKey;
use support::{Cache, Request, case};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn uncached(name: &str) -> &'static Request {
    Box::leak(Box::new(Request::new(case(name), Cache::Off)))
}

// Keep Moka's timed housekeeping outside both verification paths, including
// the marker cases. iai_entitlements measures the pending insert separately.
fn cached(name: &str, warm: bool) -> &'static Request {
    maintenance_clock::freeze();
    let request = Box::leak(Box::new(Request::new(case(name), Cache::On)));
    if warm {
        request.verify();
    }
    request.config.run_verified_token_cache_maintenance();
    request
}

fn empty_cache(name: &str) -> &'static Request {
    cached(name, false)
}

fn warm_cache(name: &str) -> &'static Request {
    cached(name, true)
}

#[library_benchmark]
#[bench::miss(args = ("rs256_2048"), setup = empty_cache)]
#[bench::hit(args = ("rs256_2048"), setup = warm_cache)]
fn verify_with_marker(request: &'static Request) {
    black_box(request).verify_with_marker();
}

fn pem(name: &str) -> &'static [u8] {
    case(name).public_key_pem.as_bytes()
}

#[library_benchmark]
#[bench::rs256_2048(args = ("rs256_2048"), setup = uncached)]
#[bench::rs256_3072(args = ("rs256_3072"), setup = uncached)]
fn verify(request: &'static Request) {
    black_box(request).verify();
}

#[library_benchmark]
#[bench::rs256_2048(args = ("rs256_2048"), setup = empty_cache)]
#[bench::rs256_3072(args = ("rs256_3072"), setup = empty_cache)]
fn verify_miss(request: &'static Request) {
    black_box(request).verify();
}

#[library_benchmark]
#[bench::rs256_2048(args = ("rs256_2048"), setup = warm_cache)]
#[bench::rs256_3072(args = ("rs256_3072"), setup = warm_cache)]
fn verify_hit(request: &'static Request) {
    black_box(request).verify();
}

#[library_benchmark]
#[bench::rs256_2048(args = ("rs256_2048"), setup = pem)]
#[bench::rs256_3072(args = ("rs256_3072"), setup = pem)]
fn rsa_pem_parse(pem: &'static [u8]) -> DecodingKey {
    DecodingKey::from_rsa_pem(black_box(pem)).expect("the fixture key parses")
}

library_benchmark_group!(
    name = jwt_verify;
    benchmarks = verify, verify_miss, verify_hit, rsa_pem_parse, verify_with_marker
);

main!(library_benchmark_groups = jwt_verify);
