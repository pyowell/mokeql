# custom-connector-ndc-v01

The test connector of [`crates/custom-connector`](../custom-connector) as it was just before it moved to NDC v0.2, so it still speaks NDC v0.1. The engine's tests run each custom connector case against both versions (`test_execution_expectation_for_multiple_ndc_versions` in `crates/engine/tests/common.rs`), through `crates/engine/tests/execute/common_metadata/custom_connector_v01_schema.json`, which points at port 8101.

- **Source**: `src/` and `data/` are `crates/custom-connector` at commit `df08d8f80`, unchanged. That commit is the parent of `c78833335` ("Upgrade ndc_models to v0.2.0-rc0"), both in this repository's history. `Cargo.lock` is that commit's lockfile cut down to this crate. `Cargo.toml` is new: the same dependencies, with the versions the workspace declared then.
- **Frozen**: nothing here is meant to change. A fix to the test connector goes into `crates/custom-connector`.
- **Outside the workspace**: its own `[workspace]` table keeps it out of the main workspace, so `cargo xtask pr` (fmt, check, clippy, tests) never builds it and the main `Cargo.lock` never lists its old dependencies.
- **Built only by Docker**: `Dockerfile`, with Rust 1.79 (the toolchain of that commit), for the docker-compose service `custom_connector_ndc_v01`. `just test` builds it on its first start.

Port 8101 is fixed in `src/main.rs`.
