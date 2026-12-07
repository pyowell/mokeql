# As built: a light permission shape for the synthetic supergraphs (#62)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#62](https://github.com/pyowell/mokeql/issues/62), a follow-up to [As built: a generator of synthetic supergraphs (#8)](8-synthetic-supergraph-generator.md). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Generate large metadata".

## The two shapes

The generator (`crates/utils/synthetic-supergraph`) now writes each preset in one of two **permission shapes**. Paul's decision (2026-12-06): the heavy shape stays the stress case and the default; the light shape is chosen by a flag.

| | Heavy (default) | Light |
|---|---|---|
| Row filter of an actor model, roles other than `admin` | `movieId = m` **or** the `movie` relationship's `rating = r` (crosses a relationship) | `movieId = m` (own column only) |
| Row filter of a movie model | `id = m` or `rating = r` | the same |
| `admin` | no filter | no filter |
| Everything else (models, types, relationships, boolean expressions, type permissions, descriptions, flags, the data connector link) | | the same |
| File names | `supergraph-<M>m-<R>r.json`, as before | `supergraph-<M>m-<R>r-light.json` |
| What it is for | the stress case: metadata resolve with a relationship predicate per actor model per role | everyday benchmarks of the larger presets, where resolve time should not dominate |

`m` and `r` are role `N`'s `RowFilter` literals, unchanged from #8. Only the `ModelPermissions` objects differ, so a one-role preset (only `admin`, no row filter) is byte-identical in both shapes; every other light preset differs from its heavy one.

## Selecting it

- **Command line:** `cargo xtask supergraphs --permissions light` (or `heavy`, the default) writes every preset in that shape; with `--models` and `--roles` it writes one shape. Both shapes can share `target/synthetic-supergraphs`, since the file names differ. Any other value is refused (exit 2).
- **Library:** `Shape::new(models, roles)` is heavy; `.with_permissions(Permissions::Light)` gives the light one, and `presets(Permissions::Light)` gives every preset light. `PRESETS` stays heavy. `Permissions` parses from and prints as `heavy` and `light`.

## The default output did not change

`tests/two_runs.rs` records the SHA-256 of each of the nine files `cargo xtask supergraphs` writes with no flag, and of one custom shape (123 models, 7 roles), taken from the generator as #8 merged it (commit e561adec5) on boat. A run with no flag and a run with `--permissions heavy` must both write exactly those bytes. Before recording them, the old and new binaries were built on the same sandbox and their outputs compared with `diff -r`: identical.

## Tests

All offline, in `cargo xtask pr` unless marked:

- **Deterministic:** two runs of the binary write identical files for the light presets and a light custom shape (`tests/two_runs.rs`); the library gives the same bytes twice for all eighteen presets.
- **Light crosses no relationship:** no row filter of any role of any light graph holds a `relationship` predicate, and every role but `admin` still has a filter; on the heavy shape every actor model's filter of every role but `admin` does cross one (unit tests in `src/lib.rs`). The two shapes differ only in `ModelPermissions`.
- **The link schema against the connector:** both shapes write the same data connector link, and it stays a subset of the custom connector's schema and capabilities (`tests/connector_schema.rs`).
- **Resolve:** small and odd shapes resolve in both shapes (`tests/small_shapes_resolve.rs`).
- **The engine serves a role-filtered query on each shape** (`tests/engine_serves.rs`): every preset in both shapes, as the graph's last role, checking the exact actor ids. For the 20-role graphs the last role, `role19`, sees 3 actors on the heavy shape and 1 on the light one, so the test tells the shapes apart. The four biggest heavy presets and the light 2,000-model ones with 10 and 20 roles are ignored in the debug build (48 s and 101 s of resolve there) and run in release with the command below.

## Numbers on boat

Both shapes were measured on one boat `large` sandbox (8 vCPU, 16 GB), release builds with mimalloc, on 2026-12-06.

**Metadata resolve, criterion median of 10 samples** (`.github/boat/run cargo bench --locked -p synthetic-supergraph --bench metadata_resolve`; the heavy 2,000-model presets with 10 and 20 roles are left out by default, see #8, so for them the one-run times of the next table stand in):

| Preset | Heavy file | Heavy resolve | Light file | Light resolve | Heavy ÷ light |
|---|---|---|---|---|---|
| 50 models, 10 roles | 0.27 MB | 15.3 ms | 0.24 MB | 3.69 ms | 4.2 |
| 50 models, 20 roles | 0.41 MB | 48.8 ms | 0.35 MB | 7.39 ms | 6.6 |
| 500 models, 10 roles | 2.65 MB | 1.67 s | 2.35 MB | 454 ms | 3.7 |
| 500 models, 20 roles | 4.10 MB | 5.78 s | 3.47 MB | 952 ms | 6.1 |
| 2,000 models, 10 roles | 10.6 MB | 41.9 s (one run) | 9.40 MB | 8.78 s | 4.8 |
| 2,000 models, 20 roles | 16.4 MB | 213 s (one run) | 13.9 MB | 18.1 s | 11.8 |

The one-role presets are the same file in both shapes: 0.58 ms, 11.3 ms and 101 ms to resolve for 50, 500 and 2,000 models. Parse takes the same time per byte in both (for example 35.1 ms heavy and 31.2 ms light at 500 models and 10 roles; 131 ms and 202 ms for the light 2,000-model files with 10 and 20 roles).

**Engine startup, one run each, tests one at a time** (`.github/boat/run cargo nextest run --release --locked -p synthetic-supergraph --run-ignored all --no-capture -E 'binary(engine_serves)'`):

| Preset | Heavy: parse and resolve | Heavy: schema and state | Light: parse and resolve | Light: schema and state |
|---|---|---|---|---|
| 500 models, 10 roles | 1.76 s | 66 ms | 484 ms | 32 ms |
| 500 models, 20 roles | 5.93 s | 131 ms | 998 ms | 75 ms |
| 2,000 models, 10 roles | 41.9 s | 268 ms | 8.77 s | 171 ms |
| 2,000 models, 20 roles | 213 s | 533 ms | 18.5 s | 387 ms |

The first query took 1 to 4 ms on every preset in both shapes. The heavy times are 1.5 to 13 % below the same runs in #8 on another sandbox (1.88 s, 6.02 s, 45.4 s and 244 s).

## What the numbers say

The light shape cuts resolve by 3.7 to 12 times on the large presets, but does not make it linear:

- **In roles**, light grows about linearly (10 to 20 roles: × 2.0 to 2.1 at 500 and 2,000 models); heavy grows × 3.5 at 500 models and × 5.1 at 2,000. So the relationship predicate is what makes heavy grow with the square of the role count, as #8's note suspected.
- **In models**, both grow faster than linearly: 500 to 2,000 models (× 4) multiplies light resolve by 19 at both role counts and heavy by 25 and 37. Even with one role it is not linear: × 8.9 from 500 to 2,000 models (11.3 ms to 101 ms) and × 19.5 from 50 to 500 (0.58 ms to 11.3 ms). The time each role after `admin` adds on the light shape is the clearest part: about 49 ms per role at 500 models and 0.96 s per role at 2,000 (from both the 10- and the 20-role presets), × 19.6 for × 4 models, about the square of the model count. So a per-role cost that grows with models², and is not tied to relationship predicates, remains in both shapes, on top of a one-role cost that also grows faster than the model count.

**Hypothesis, not profiled:** the per-role cost is a pass over every model or object type for each model's permissions of each role. Finding it needs a profile, in a ticket of its own; this ticket only adds the shape. Until then a light 2,000-model graph with 20 roles still takes 18 s to resolve, so "everyday" means the 500-model presets (under 1 s) more than the 2,000-model ones.

## Deviations

- **The bench now runs every light preset by default**, including the 2,000-model ones with 10 and 20 roles (about 5 minutes of its 13). The heavy ones it already skipped stay skipped unless `SYNTHETIC_SUPERGRAPH_BENCH_ALL=1`.
- **Two light presets are ignored in the debug run of `cargo xtask pr`**, like #8's four heavy ones: 2,000 models with 10 and 20 roles took 48 s and 101 s to resolve in a debug build. The other seven light presets run there (the slowest, 500 models and 20 roles, in about 7 s).
- **A one-role light preset is the same file as the heavy one.** The ticket asks that `--permissions light` write "a different set"; with one role there is no row filter to change, so the set differs in its file names and in the six multi-role files. `tests/two_runs.rs` checks both halves.
- **No new term in `CONTEXT.md`.** "Permission shape" is used only in this generator; it is defined here and in the crate's documentation.
