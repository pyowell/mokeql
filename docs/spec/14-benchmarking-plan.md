# 14 Benchmarking plan

Part of [MokeQL spec v0.8](README.md).

## Benchmarking plan

> **Paul's decision (Dec 5, 2026, [#37](https://github.com/pyowell/mokeql/issues/37)):** the benchmark workload is Postgres with a small sample schema. Benchmarks run on boat, like every build and test; each result records the sandbox type it ran on.

| Layer | Tool | Measures |
|---|---|---|
| Micro | criterion 0.8 in `crates/mcp/benches` | Decode, args to QueryRequest, RowSet encode, tools/list splice, catalog build |
| Deterministic | iai-callgrind | Instruction counts for the same benches; stable enough to gate on shared CI runners |
| HTTP | oha | `/mcp` tools/call vs the same query on `/graphql`, fixed concurrency, one core and all cores |
| Scenarios | goose | Mixed tools/list and tools/call, many roles, reload under load |
| Memory | dhat plus RSS sampling | Allocations per request, catalog size |

1. **Start from upstream's harness.** `v3/crates/engine/benches/execute.rs` already benchmarks the GraphQL pipeline with the engine's allocator, and `metadata-resolve/benches/metadata_resolve.rs` covers metadata builds.
2. **Baseline against upstream.** Run stock v3 GraphQL at the pinned upstream commit on the same machine, metadata and connector (ndc-postgres on the Chinook data in `v3/docker-compose.yaml`, plus the in-process custom connector).
3. **Pair every tool with a GraphQL twin.** Each benchmarked tool call has a hand-written GraphQL query returning the same rows, so the comparison is fair.
4. **Generate large metadata.** A Rust generator for synthetic supergraphs (50, 500 and 2,000 models; 1 to 20 roles).
5. **mcpfs compatibility test.** Mount MokeQL with mcpfs over streamable HTTP with a bearer JWT in `MCPFS_BEARER_TOKEN`. Check that `tools/` matches the role's catalog in compact and per-model modes, that `--help` and named options work, and that `mokeql://` resources read as files.
6. **Gate CI.** On a pull request that touches Rust code, dependencies or the toolchain: iai-callgrind fails on a regression over 3%. A pull request that changes none of these (docs only, say) does not run the gate: nothing in it can move an instruction count, so the gate would pass anyway. Paul's decision (Dec 6, 2026, [#63](https://github.com/pyowell/mokeql/issues/63)): the gate stays scoped this way, as built in [#11](https://github.com/pyowell/mokeql/issues/11) ([as-built note](../adr/0005/as-built/11-instruction-count-gate.md)). Nightly on a dedicated runner: criterion and oha, alert on p50 or p99 regressions over 5%. Results stored as JSON artifacts and charted.
