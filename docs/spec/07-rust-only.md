# 07 Rust only

Part of [MokeQL spec v0.8](README.md).

## Rust only

| Item | Finding | Action |
|---|---|---|
| Python in `v3/` | None (verified) | None needed |
| Python elsewhere | All v2: `server/tests-py/`, `server/benchmarks/`, `community/boilerplates/`, `contrib/metadata-types/generated/` | Removed with v2 |
| Test connectors in `v3/docker-compose.yaml` | `ndc-postgres` (Rust), `v3-custom-connector` (Rust, `crates/custom-connector`), plus postgis and jaeger images | Keep; postgis and jaeger are infrastructure, not our code |
| `postgres_promptql` | JDBC (JVM) connector | Drop |
| v3 Dockerfiles | `Dockerfile`, `custom-connector`, `dev-auth-webhook` and plugin-example Dockerfiles build crates in this workspace (not read line by line) | Keep, verify |
| Connectors users pick (ndc-python, ndc-nodejs...) | NDC is HTTP, so the engine cannot block them | MokeQL docs, examples and benchmarks use Rust connectors only |
| Tooling | No filter-repo, pre-commit or mkdocs | just, cargo-nextest, cargo-audit (`v3/.cargo/audit.toml`), cargo-deny |

New crates: `crates/mcp` (frontend), `crates/mokeql-metadata` (parse and resolve the new kinds) and `crates/mokeql-context` (context resolution and search index). Versions are from `v3/Cargo.toml` or crates.io on Nov 9:

| Crate | Version | Use | Fit with the engine |
|---|---|---|---|
| axum | 0.7 | `/mcp` routes | Engine pin (`v3/Cargo.toml` line 80) |
| tokio | 1 | Runtime | Same |
| serde, serde_json | 1 | JSON-RPC types; add the `raw_value` feature to splice prebuilt JSON | Same, with `preserve_order` |
| bytes | 1 | Prebuilt response bodies | In workspace |
| reqwest | 0.12 | Connector calls through the shared `HttpContext` client | Reuse |
| mimalloc | 0.1 | Global allocator | Already used |
| arc-swap | 1.9.5 | Lock-free hot reload of engine state | New |
| rmcp | 3.9.0 | Dev-dependency: protocol types and a client for conformance tests | Its axum 0.8, hyper and schemars 1 are dev-only or optional; optional reqwest is 0.13. Whether the `server` feature pulls schemars 1 next to the engine's 0.8 is unverified |
| criterion | 0.8 | Microbenchmarks | Already in workspace (line 92) |
| iai-callgrind | 0.16.1 | Instruction-count CI gates | Dev only |
| oha | 1.16.0 | HTTP load generator (Rust CLI) | Tool |
| goose | 0.19.1 | Scenario and reload-under-load tests | Dev only |
| dhat | 0.3.3 | Allocation profiling | Dev only |
| tantivy | 0.27.0 | Context search, only if an in-memory index is not enough | Later |
| candle-core | 0.11.1 | Pure-Rust embeddings, at build time only | Later |
| sonic-rs, simd-json | 0.5.10, 0.19.0 | Faster request parsing | Adopt only if they beat serde_json in benchmarks |

> **Decision: write the MCP server layer ourselves on axum 0.7**: MCP is a small JSON-RPC protocol. Writing that layer ourselves means tools/list can be served as prebuilt bytes, and the build doesn't pull in a second axum, schemars or reqwest. rmcp's client runs in tests to check that we follow the protocol.
