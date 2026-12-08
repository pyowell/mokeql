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

## Expensive checks run on demand

> **Paul's decision (Dec 7, 2026):** be ruthless about binary size, memory and speed, and keep pull requests cheap. Expensive performance work runs only when asked for, never on every pull request.

**Expensive** means: large load tests (a 500,000-session run, say), size and memory profiling (`cargo bloat`, `cargo llvm-lines`, dhat or heaptrack), heavy benchmarks (criterion suites, the synthetic supergraphs at 500 and 2,000 models) and full runs of the latency harness (`cargo xtask bench`).

**When they run.** Only through one of:

- a pull request label, `perf-full`, put on by whoever wants the numbers (a pull request that claims a speedup puts it on, or attaches numbers from a run on boat, as [ADR 0005](../adr/0005-north-star-is-client-observed-end-to-end-latency.md) asks);
- a manual workflow dispatch, on any ref;
- before a release, on the release tag.

**What every pull request keeps.** The cheap checks of Checks (`cargo xtask pr`: patches, brand check, fmt, check, clippy, offline tests), actionlint and cargo-audit when their files change, and the instruction-count gate (`cargo xtask bench-gate`, item 6 of "Gate CI" above) whenever Rust code, dependencies or the toolchain change. A docs-only pull request runs only the small docs check, as Checks does today (`.github/boat/README.md`, "CI"). **Nothing in this section weakens the speed gate**: the gate stays on every pull request it covers, with the same 3% threshold, and an on-demand run is never a substitute for it.

**Wiring.** No workflow changes with this section. [#131](https://github.com/pyowell/mokeql/issues/131) wires the `perf-full` label, the dispatch and the release tag as one on-demand workflow with one entry point, leaving Checks unchanged. The first on-demand measurement is [#132](https://github.com/pyowell/mokeql/issues/132), which ranks cuts in binary size, peak memory and build time, run once by hand on boat, as input for a later ADR.

**Open, decided later.** Scheduled runs on `main` are not pull-request runs and this rule does not settle them: whether the nightly benchmark ([#12](https://github.com/pyowell/mokeql/issues/12), built in PR [#115](https://github.com/pyowell/mokeql/pull/115)) and item 6's nightly criterion and oha runs stay scheduled or move to dispatch is still open.
