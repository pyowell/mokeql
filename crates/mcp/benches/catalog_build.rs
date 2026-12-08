//! Catalog build time at metadata load, beside the engine's own state build,
//! on the 500-model, 10-role synthetic supergraphs in both permission shapes
//! (ADR 0017, "Other system targets": catalog build at 500 models and 10 roles
//! within 50 ms, and no longer than `engine::build_state` on the same preset).
//!
//! ```text
//! .github/boat/run cargo bench --locked -p mcp --bench catalog_build
//! ```
//!
//! The supergraphs are `cargo xtask supergraphs`' presets, generated in
//! process with the same generator (the same bytes). Each preset is resolved
//! once, outside the measurement. Then:
//!
//! - `catalog/default`: `mcp::Catalog::new` with the default settings, what
//!   `build_state` runs. Every role of these presets sees 500 models, past the
//!   compact threshold, so it is in compact mode: its compact tools and
//!   their prebuilt `list_models` and `describe_model` results.
//! - `catalog/per_model`: `mcp::Catalog::new` with `ToolMode::PerModel`: every
//!   role's per-model tools compiled and their `tools/list` written, the
//!   largest catalog this metadata can give.
//! - `build_state`: `engine::build_state` (GraphQL schema, JSON:API catalog and
//!   the default MCP catalog), on a clone of the resolved metadata.

use core::time::Duration;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use mcp::{Catalog, McpSettings, ToolMode};
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Permissions, Shape, to_bytes};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const MB: usize = 1_000_000;

fn bench_catalog_build(c: &mut Criterion) {
    let mut group = c.benchmark_group("mcp_catalog_build");
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(10));

    let auth_config = serde_json::json!({
        "version": "v3",
        "definition": { "mode": { "noAuth": { "role": "admin", "sessionVariables": {} } } },
    })
    .to_string();
    let per_model = McpSettings {
        tool_mode: ToolMode::PerModel,
        ..McpSettings::default()
    };

    for permissions in Permissions::ALL {
        let shape = Shape::new(500, 10)
            .expect("a preset shape")
            .with_permissions(permissions);
        let id = shape.id();
        let json = String::from_utf8(to_bytes(&shape, DEFAULT_CONNECTOR_URL))
            .expect("the generator writes UTF-8");
        let (metadata, auth) = engine::resolve_metadata(
            &json,
            &auth_config,
            &metadata_resolve::configuration::Configuration::default(),
        )
        .expect("the preset resolves");

        group.bench_with_input(
            BenchmarkId::new("catalog/default", &id),
            &metadata,
            |b, metadata| b.iter(|| Catalog::new(metadata, &McpSettings::default())),
        );
        group.bench_with_input(
            BenchmarkId::new("catalog/per_model", &id),
            &metadata,
            |b, metadata| b.iter(|| Catalog::new(metadata, &per_model)),
        );
        group.bench_with_input(
            BenchmarkId::new("build_state", &id),
            &metadata,
            |b, metadata| {
                b.iter_batched(
                    || (metadata.clone(), auth.clone()),
                    |(metadata, auth)| {
                        engine::build_state(
                            engine_types::ExposeInternalErrors::Censor,
                            auth,
                            metadata,
                            "x-mokeql-auth-mode".to_owned(),
                            30 * MB,
                        )
                        .expect("the state builds")
                    },
                    BatchSize::LargeInput,
                );
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_catalog_build);
criterion_main!(benches);
