# As built: a generator of synthetic supergraphs (#8)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#8](https://github.com/pyowell/mokeql/issues/8). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Generate large metadata".

## What was built

- **`crates/utils/synthetic-supergraph`**, a library and a binary that write OpenDD supergraphs of any size against the custom connector (`crates/custom-connector`, in the dev stack). The presets are 50, 500 and 2,000 models, each with 1, 10 and 20 roles. Models alternate between actor models over `actors` and movie models over `movies`. Each model has an object type, a boolean expression type, an order-by type, select-many and select-unique root fields, and descriptions on the model, its type, every field and every relationship. Actor models have two object relationships to movie models and movie models have an array relationship back. Every role has type and model permissions: `admin` sees everything, odd-numbered roles lose one field, and every role but `admin` has a row filter. An actor model's row filter crosses its `movie` relationship. The metadata uses the flags and `GraphqlConfig` of the engine's own `static/metadata.json`.
- **Deterministic.** The same shape and connector URL give the same bytes: nothing reads the clock, the environment or a random source, and JSON keeps insertion order. `tests/two_runs.rs` runs the binary twice as separate processes, for all nine presets and for a custom shape, and compares the files byte for byte.
- **`cargo xtask supergraphs`** writes every preset to `target/synthetic-supergraphs`; `--models`, `--roles` and `--connector-url` pick another shape. It runs on boat like every task, in the same `.github/boat/run` as whatever reads the files.
- **The engine loads each preset and serves a query** (`tests/engine_serves.rs`). Each test writes the file, starts the custom connector in-process, starts the engine on the file over HTTP as the graph's last role, and runs a GraphQL query on the first and last actor models with their `movie` relationship. It checks the exact actor ids the role's row filter allows, worked out from the connector's own data. `tests/connector_schema.rs` checks that the schema and capabilities in the generated data connector link are a subset of what the connector reports.
- **`benches/metadata_resolve.rs`**: criterion, with the engine's allocator (mimalloc). It measures parse (JSON to `open_dds::Metadata`) and `metadata_resolve::resolve` per preset.

## Numbers on boat

Every number below is from a boat `large` sandbox (8 vCPU), in a release build with mimalloc.

**Metadata resolve, criterion median of 10 samples** (`cargo bench -p synthetic-supergraph --bench metadata_resolve`):

| Preset | File | Parse | Resolve |
|---|---|---|---|
| 50 models, 1 role | 0.14 MB | 1.10 ms | 0.70 ms |
| 50 models, 10 roles | 0.27 MB | 2.51 ms | 18.2 ms |
| 50 models, 20 roles | 0.41 MB | 4.06 ms | 59.2 ms |
| 500 models, 1 role | 1.35 MB | 13.1 ms | 12.0 ms |
| 500 models, 10 roles | 2.65 MB | 41.4 ms | 2.00 s |
| 500 models, 20 roles | 4.10 MB | 72.3 ms | 6.37 s |
| 2,000 models, 1 role | 5.39 MB | 72.8 ms | 119 ms |
| 2,000 models, 10 roles | 10.6 MB | not benched | 45.4 s, one run (below) |
| 2,000 models, 20 roles | 16.4 MB | not benched | 244 s, one run (below) |

The bench skips the last two unless `SYNTHETIC_SUPERGRAPH_BENCH_ALL=1`, because criterion's ten samples would take most of an hour.

**Engine startup, one run each, tests one at a time** (`cargo nextest run --release -p synthetic-supergraph --run-ignored all --no-capture -E 'binary(engine_serves)'`):

| Preset | Parse and resolve | Schema and state | First query |
|---|---|---|---|
| 50 models, 1 role | 2 ms | 0 ms | 1 ms |
| 50 models, 10 roles | 18 ms | 2 ms | 1 ms |
| 50 models, 20 roles | 60 ms | 6 ms | 1 ms |
| 500 models, 1 role | 29 ms | 14 ms | 2 ms |
| 500 models, 10 roles | 1.88 s | 41 ms | 2 ms |
| 500 models, 20 roles | 6.02 s | 118 ms | 3 ms |
| 2,000 models, 1 role | 175 ms | 53 ms | 1 ms |
| 2,000 models, 10 roles | 45.4 s | 273 ms | 2 ms |
| 2,000 models, 20 roles | 244 s | 603 ms | 2 ms |

"Parse and resolve" is `engine::resolve_metadata` (JSON parse, auth config and metadata resolve); "schema and state" is `engine::build_state` (GraphQL schema and JSON:API catalog). Without mimalloc the same runs took 3 to 15 times as long (on another sandbox), so measure startup with the engine's allocator.

## What the numbers say

Metadata resolve, not schema build, dominates startup, and it grows much faster than the metadata does. Going from 10 to 20 roles multiplies it by about 3 to 5, and going from 500 to 2,000 models by 24 to 40. With one role it stays linear: 0.7 ms, 12 ms and 119 ms for 50, 500 and 2,000 models.

**Hypothesis, not yet profiled:** `resolve_relationship` in `crates/metadata-resolve/src/stages/model_permissions/predicate.rs` calls `remove_object_relationships(object_types)` for every relationship predicate in a row filter. That call clones every object type together with its per-role permissions. These graphs have one such predicate per actor model per role, so the cost grows like (models × roles)². A fix belongs in a ticket of its own, with a profile first.

So the proposed targets of [02](../../../spec/02-north-star-and-latency-budget.md) look different against this shape. "Cold start to first `/mcp` 200 (500 models) ≤ 500 ms" is already missed by the stock engine at 10 and 20 roles (1.9 s and 6.0 s before any MCP work). "Catalog build ≤ 10% of metadata resolve time (500 models, 10 roles)" measures against a 2 s resolve. Both should be revisited with the baseline. Whether every role of a large graph should filter across a relationship, as here, is a choice about the benchmark workload.

## Deviations

- **The bench lives in the new crate**, not in upstream's `crates/metadata-resolve/benches`. That keeps upstream files unedited ([06](../../../spec/06-repository-and-upstream-sync.md): new code in new crates). It uses the same parse and resolve calls as upstream's bench.
- **The four slowest presets are ignored in the default (debug) test run**: 500 models with 10 and 20 roles, and 2,000 models with 10 and 20 roles. In a debug build they took from 30 s to over 18 minutes. They run in release with the command above; `cargo xtask pr` runs the other five.
- **The tests serve files they write themselves**, pointed at the in-process connector's port. The files `cargo xtask supergraphs` writes point at `http://localhost:8102`, the custom connector of `docker-compose.yaml`. The bytes differ only in that URL.
- **The custom connector, not Postgres.** The ticket asks for "a schema a connector in the dev stack can serve". The custom connector runs in-process, so the tests need no Docker. The Postgres benchmark workload ([#37](https://github.com/pyowell/mokeql/issues/37)) is for the request benchmarks, not this metadata-size generator.
