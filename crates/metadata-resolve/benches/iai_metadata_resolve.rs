//! Instruction counts of metadata resolution, for the pull-request gate.
//!
//! The test cases of the `metadata_resolve` group of the criterion bench
//! `metadata_resolve.rs`, counted by callgrind through iai-callgrind instead
//! of timed, except `simple` (empty metadata): its 18,000 or so instructions
//! are fixed overhead, not a hot path, and the few thousand instructions that
//! the memory layout alone can move (see `Side::name` in `xtask/src/main.rs`)
//! are over 3% of them. Each benchmark runs once, in a process of its own under
//! valgrind; reading and deserializing the metadata is its setup and is not
//! counted, only `metadata_resolve::resolve` is.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace
//! on a pull request's head and on its merge base, and fails on an
//! instruction-count regression over 3%. Needs Linux, valgrind and
//! `iai-callgrind-runner` (`.github/boat/setup --bench`).

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use metadata_resolve::configuration::Configuration;
use open_dds::traits::OpenDd;

// The engine binary's allocator: the engine resolves metadata at start-up.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Setup: reads and deserializes `tests/passing/<case>/metadata.json`.
fn metadata(case: &str) -> open_dds::Metadata {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/passing")
        .join(case)
        .join("metadata.json");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()));
    let json = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("could not parse {}: {error}", path.display()));
    open_dds::Metadata::deserialize(json, jsonpath::JSONPath::new())
        .unwrap_or_else(|error| panic!("could not deserialize {}: {error}", path.display()))
}

#[library_benchmark]
#[bench::boolean_expression_basic(args = ("boolean_expression_type/basic"), setup = metadata)]
#[bench::model_with_arguments(
    args = ("models/all_args_are_set_including_connector_link_presets"),
    setup = metadata
)]
#[bench::aggregate_expressions(args = ("aggregate_expressions/relationship"), setup = metadata)]
#[bench::nested_recursive_objects(
    args = ("boolean_expression_type/nested_recursive_object"),
    setup = metadata
)]
#[bench::partial_supergraph(args = ("boolean_expression_type/partial_supergraph"), setup = metadata)]
#[bench::large_regression_case(args = ("boolean_expression_type/regression"), setup = metadata)]
fn resolve_metadata(
    metadata: open_dds::Metadata,
) -> (metadata_resolve::Metadata, Vec<metadata_resolve::Warning>) {
    black_box(
        metadata_resolve::resolve(metadata, &Configuration::default())
            .expect("metadata should resolve"),
    )
}

library_benchmark_group!(
    name = metadata_resolution;
    benchmarks = resolve_metadata
);

main!(library_benchmark_groups = metadata_resolution);
