//! Instruction counts of JWT verification (#153), for the pull-request gate:
//! RS256 with a 2048-bit key next to RS256 with a 3072-bit key, the size some
//! identity providers now sign with.
//!
//! `verify`: one bearer-token verification as the engine runs it
//! (`support::Request::verify`: the decoding key built from the PEM, header
//! parse, signature check, claim validation, claims decode, identity). The
//! config, the request's headers and the HTTP client are built in the setup,
//! which is not counted, and leaked, so nothing is dropped inside the
//! measured function but what the call itself drops.
//!
//! `rsa_pem_parse`: the decoding-key part of `verify` alone. The engine pays
//! it on every request today; ADR 0020 (section 3) builds the key once at
//! config time, which takes about this much off `verify`. The key it returns
//! is dropped outside the count; `verify` drops its key inside it.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace
//! on a pull request's head and on its merge base, and fails on an
//! instruction-count regression over 3%. Needs Linux, valgrind and
//! `iai-callgrind-runner` (`.github/boat/setup --bench`).

#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use jsonwebtoken::DecodingKey;
use support::{Request, case};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn request(name: &str) -> &'static Request {
    Box::leak(Box::new(Request::new(case(name))))
}

fn pem(name: &str) -> &'static [u8] {
    case(name).public_key_pem.as_bytes()
}

#[library_benchmark]
#[bench::rs256_2048(args = ("rs256_2048"), setup = request)]
#[bench::rs256_3072(args = ("rs256_3072"), setup = request)]
fn verify(request: &'static Request) {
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
    benchmarks = verify, rsa_pem_parse
);

main!(library_benchmark_groups = jwt_verify);
