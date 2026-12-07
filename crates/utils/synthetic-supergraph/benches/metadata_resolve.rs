//! Metadata parse and resolve time on every synthetic supergraph preset
//! (50, 500 and 2,000 models; 1, 10 and 20 roles), in both permission shapes,
//! beside upstream's `crates/metadata-resolve/benches/metadata_resolve.rs`.
//!
//! ```text
//! .github/boat/run cargo bench --locked -p synthetic-supergraph --bench metadata_resolve
//! ```
//!
//! `parse` is JSON text to `open_dds::Metadata`; `resolve` is
//! `metadata_resolve::resolve` on the parsed metadata, the step the engine
//! runs at startup before building its GraphQL schema. Light presets have
//! ids ending in `-light`.
//!
//! On the heavy shape resolve time grows with (models x roles) squared today
//! (see the As-built note,
//! `docs/adr/0005/as-built/8-synthetic-supergraph-generator.md`): one resolve
//! of the 2,000-model presets with 10 and 20 roles takes minutes, and
//! criterion needs ten. So those two run only with
//! `SYNTHETIC_SUPERGRAPH_BENCH_ALL=1`. The light shape resolves them several
//! times faster (`docs/adr/0005/as-built/62-light-permission-shape.md`), so
//! every light preset runs, the two biggest in a few minutes.

use core::time::Duration;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Permissions, presets, to_bytes};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Set to 1 to bench the two heavy 2,000-model presets with 10 and 20 roles
/// too.
const BENCH_ALL: &str = "SYNTHETIC_SUPERGRAPH_BENCH_ALL";

fn bench_synthetic_supergraphs(c: &mut Criterion) {
    let mut group = c.benchmark_group("synthetic_supergraph");
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(10));

    let configuration = metadata_resolve::configuration::Configuration::default();
    let all = std::env::var_os(BENCH_ALL).is_some_and(|value| value == "1");
    for shape in Permissions::ALL.into_iter().flat_map(presets) {
        let heavy = shape.permissions() == Permissions::Heavy;
        if heavy && !all && shape.models() * shape.roles() > 10_000 {
            continue;
        }
        let json = String::from_utf8(to_bytes(&shape, DEFAULT_CONNECTOR_URL)).unwrap();
        let id = shape.id();
        group.throughput(Throughput::Bytes(json.len() as u64));

        group.bench_with_input(BenchmarkId::new("parse", &id), &json, |b, json| {
            b.iter(|| open_dds::Metadata::from_json_str(json).unwrap());
        });

        let metadata = open_dds::Metadata::from_json_str(&json).unwrap();
        group.bench_with_input(
            BenchmarkId::new("resolve", &id),
            &metadata,
            |b, metadata| {
                b.iter_batched(
                    || metadata.clone(),
                    |metadata| metadata_resolve::resolve(metadata, &configuration).unwrap(),
                    BatchSize::LargeInput,
                );
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_synthetic_supergraphs);
criterion_main!(benches);
