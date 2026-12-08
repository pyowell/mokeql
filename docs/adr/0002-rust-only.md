---
status: accepted
---

# Rust only: no Python anywhere

Everything MokeQL ships or runs is Rust: the engine, new crates, tests, tooling, scripts, benchmark harnesses and the connectors its docs, examples and benchmarks use. There is no Python anywhere, in code, tests, tooling or shipped connectors; v3 had none, and all of upstream's Python (`server/tests-py/`, `server/benchmarks/`, generated metadata types) left with v2. Tooling is just, cargo-nextest, cargo-audit and cargo-deny; repository tasks that need more than a line of shell become a Rust `xtask` subcommand (`cargo xtask brand-check` is the first). Infrastructure images that are not our code (postgis, jaeger) are fine. Connectors users choose (ndc-python, ndc-nodejs) talk NDC over HTTP, so the engine cannot and does not block them. The JVM `postgres_promptql` connector is dropped from the dev setup. A Node-based compatibility check of Hasura's stock caching plugin may exist only as an optional job outside the default CI ([05](../spec/05-caching.md)).

Spec: [07 Rust only](../spec/07-rust-only.md), [01 Goals and non-goals](../spec/01-product-overview.md).

## Notes as built

- [As built: the December 2026 cargo-audit triage](0002/as-built/127-cargo-audit-triage.md)
