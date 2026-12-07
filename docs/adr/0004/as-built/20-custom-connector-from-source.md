# As built: every custom connector image is built from this repository

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md), phase A ("images we build"): the row `ghcr.io/hasura/v3-custom-connector` → "our own image, built from `crates/custom-connector`" in [08 Rebranding](../../../spec/08-rebranding.md). Ticket [#20](https://github.com/pyowell/mokeql/issues/20).

## What the image was

`docker-compose.yaml` already built `custom_connector` (8102) and `custom_connector_no_relationships` (8103) from `crates/custom-connector` and `custom-connector.Dockerfile`. The one service that pulled `ghcr.io/hasura/v3-custom-connector` was `custom_connector_ndc_v01` (8101), at a tag its comment described as "the commit version before the custom connector got upgraded to ndc_models v0.2.0". It is not today's connector: it is the last one that spoke NDC v0.1. Since upstream's #879 the engine's tests run every custom connector case against both versions (`test_execution_expectation_for_multiple_ndc_versions`, through `crates/engine/tests/execute/common_metadata/custom_connector_v01_schema.json`), 34 uncommented call sites in `crates/engine/tests/execution.rs` (26) and `relationship.rs` (8). Today's crate speaks only NDC v0.2, so building it on 8101 would have changed what those tests test.

The image tag (`bef8a750…`) is a commit of a repository that is not public, so it cannot be checked out. The connector it names is, in this repository's own history: `df08d8f80`, the parent of `c78833335` "Upgrade ndc_models to v0.2.0-rc0 (#835)".

## What was built

- `crates/custom-connector-ndc-v01/`: `src/` and `data/` of `crates/custom-connector` at `df08d8f80`, byte for byte; a new `Cargo.toml` (the same dependencies at the versions the workspace declared then, package `custom-connector-ndc-v01`, library still `custom_connector` so the sources stay unchanged); that commit's `Cargo.lock` cut down to this crate by cargo; a `README.md` saying where it comes from and that it is frozen. Its own `[workspace]` table keeps it out of the main workspace: `cargo xtask pr` never builds it and the main `Cargo.lock` is unchanged.
- `crates/custom-connector-ndc-v01/Dockerfile`: Rust 1.79 (that commit's toolchain; its locked dependencies predate newer compilers), dependencies built against a stub first so a source change reuses that layer, debug build like `custom-connector.Dockerfile`, then a `debian:bookworm-slim` runtime with curl. The build context is the crate's directory, so a few hundred kilobytes go to the builder instead of the repository.
- `docker-compose.yaml`: `custom_connector_ndc_v01` builds from that directory and has no `image`, so compose builds it and never pulls; it gained the same `/schema` health check as the other two custom connector services, so `just start-docker-test-deps` (`up --wait`) waits for it. The file got its MokeQL notice.
- `justfile`: `docker-refresh` builds `custom_connector_ndc_v01` with the other images (notice reason extended).
- `CLAUDE.md`: the services table row no longer says "prebuilt image".
- `brand-allowlist.toml`: the crate's `Cargo.toml` and `Cargo.lock` (1 each, the third-party `ndc-spec` git dependency) and `xtask/tests/compose.rs` (1, the image it keeps out). `docker-compose.yaml` goes from 4 matches to 3, under its entry.

`ghcr.io/hasura/ndc-postgres` stays, as a third-party image. Nothing is published to a registry.

## Tests

`xtask/tests/compose.rs`, offline, run by `cargo xtask pr`:

- `no_compose_file_pulls_the_upstream_custom_connector_image`: no `*.yaml`/`*.yml` at the repository root names `ghcr.io/hasura/v3-custom-connector`.
- `every_custom_connector_service_is_built_here`: the three `custom_connector*` services of `docker-compose.yaml` each have `build`, and any `image` next to it is a local `build.internal/` tag.
- `services_reads_names_and_direct_keys`: the small indentation reader the second test uses.

On a fresh `large` boat sandbox (Dec 6, 2026):

- `docker compose -f docker-compose.yaml build custom_connector_ndc_v01`: 27 s from nothing (dependencies included); the binary answers `/capabilities` with NDC version `0.1.3`.
- `just test` (every service of `just start-docker-test-deps` built or pulled, then `cargo nextest run` and the doctests over the workspace): exit 0 in 518 s, 557 tests run, 557 passed, none skipped. That includes the engine's `execution` (98) and `relationship` (49) binaries, whose NDC v0.1 cases call port 8101; every custom connector service was healthy at the end.

## Open

- The copy is frozen at July 2024 and builds with Rust 1.79. If the NDC v0.1 code path is ever removed from the engine, this crate and the service go with it.
- `cargo-audit` (the Checks step and the nightly) reads the root `Cargo.lock` only, so this crate's lockfile (axum 0.6, hyper 0.14) is never audited. It is a test connector that never ships; auditing it is a ticket of its own if that changes.
- Spec [08](../../../spec/08-rebranding.md) (the phase A row, "built from `crates/custom-connector`") and [07](../../../spec/07-rust-only.md) (test connectors) name only `crates/custom-connector`; the NDC v0.1 service is built from `crates/custom-connector-ndc-v01`. The spec is Paul's to update.
