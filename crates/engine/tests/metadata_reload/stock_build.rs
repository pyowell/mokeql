//! Compile against the pinned stock release libraries. See docs/metadata-reload.md.
//! Each invocation measures one cold build, excluding file I/O and teardown.
use std::fs;
use std::time::Instant;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let metadata = fs::read_to_string("metadata.json").unwrap();
    let auth = fs::read_to_string("auth.json").unwrap();
    let config = metadata_resolve::configuration::Configuration {
        unstable_features: engine::internal_flags::resolve_unstable_features(&[]),
    };
    let start = Instant::now();
    let (resolved, provider) = engine::resolve_metadata(&metadata, &auth, &config).unwrap();
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Censor,
        provider,
        resolved,
        "x-mokeql-auth-mode".to_owned(),
        30 * 1_048_576,
    )
    .unwrap();
    let elapsed = start.elapsed();
    std::hint::black_box(&state);
    println!("stock_build_us={}", elapsed.as_micros());
}
