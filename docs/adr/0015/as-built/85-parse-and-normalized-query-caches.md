# As built: the normalized-query cache, and the parse cache dropped (#85)

Under [ADR 0015: tier 1 caches](../../0015-tier-1-caches.md). Ticket: [#85](https://github.com/pyowell/mokeql/issues/85).

**Verdict.** The normalized-query cache is built and kept. The parse cache is not built: it failed the ADR's keep rule (its miss cost 13 % of parsing, over the 10 % allowed), so it is dropped with its seam, as the ticket says.

## What was built

| Where | What |
|---|---|
| `crates/tier1-cache` (new) | `Tier1Caches`, the normalized-query cache on moka 0.12.16 (`sync` only), and `key`, the exact key encoding. The `off` feature makes `Tier1Caches::for_schema` return `None`, so the engine takes the uncached path. |
| `crates/graphql/frontend/src/tier1.rs` (new) | `parse_and_normalize`: the cached path, with the uncached one (upstream's `parse_query` and `normalize_request`) when there are no caches. |
| `graphql-frontend` `query.rs`, `lib.rs` | `execute_query_with_caches`. `execute_query` and `execute_query_internal` call it with no caches, so every other caller is unchanged. |
| `engine` `state.rs`, `types.rs`, `routes/graphql.rs` | `build_state` builds the caches beside the schema, into `EngineState.tier1`. `/graphql` runs through them. |

**The key** is the role, the operation name (or its absence), the query text and the variable values. `key::KeyWriter` writes them as a tagged, length-prefixed (LEB128) byte string. The variables go through a `serde::Serializer` that writes a tag for every call kind and every enum variant. So `{"a":1}` and `{"a":1.0}`, a string and a number with the same digits, and two operators that print the same JSON all give different keys. No variables and `{}` give the same key, since normalization sees an empty map either way. Keys hold the bytes themselves, so a hash collision costs a lookup, never a wrong entry.

**The hasher** is foldhash's `fast::RandomState`, seeded at random per cache. It replaces moka's default SipHash, which took about a quarter of a miss's instructions in the first `iai_tier1` run. The ADR says "moka hashes the key bytes with its default hasher". This note records the change. Keys hold client-controlled text, and foldhash resists flooding less than SipHash does. But the seed is random per process and lookups compare the full key, so a collision can only slow a lookup.

**Bounds.** The cache holds at most 32 MiB by its weigher: the key's bytes plus the text's length × 49. 49 is dhat's aggregate of 48.48 heap bytes of normalized operation per byte of text, rounded up (below). The initial capacity is 1,024 entries. Texts longer than 256 KiB are never cached. There is no TTL, and the cache is used with a plain `get` and then `insert`.

**Errors are never cached.** A parse error, a validation error or a key that cannot be encoded inserts nothing.

**Spans.** `parse` and `normalize` exist on every request, as the latency harness requires. On a hit, `parse` holds building the key and the lookup, and `normalize` is empty apart from its attributes. On a miss, `parse` holds the key, the failed lookup and the parse, and `normalize` holds normalization. The insert runs after `normalize` closes, inside the request's root span.

**One cache per metadata version.** The caches hang off `EngineState`, so new metadata comes with new, empty caches, and no key holds a version. moka needs `'static` values, so `for_schema` leaks one clone of the schema's `Arc` per `build_state` call. Today the engine builds one state per process. A reload (phase 4) has to free it.

**Not built.** The parse cache, and with it the ADR's seams for it: `RequestRef`, `normalize_request_ref` (which would also have saved the normalized cache's miss a clone of the variables map) and the `validation.rs` change. Those three upstream files are back to upstream.

## Instruction counts (`iai_tier1`)

`cargo bench -p tier1-cache --bench iai_tier1`, on a boat `large` sandbox (Linux x86_64), Dec 7, 2026. The inputs are the six queries of `crates/engine/benches/execute.rs` and a variant of each with its arguments as variables (12 in all). 63 other entries are in the cache first, so lookups are not on an empty map.

- **Stage**: `normalize_request` on an already parsed document.
- **Hit**: building the key and a successful lookup.
- **Miss overhead**: building the key, a failed lookup, `Arc::new`, and the insert. That is the ADR's definition, "building the key, a failed lookup, and the insert, on top of the stage".

| Input | Stage | Hit | Miss overhead |
|---|---:|---:|---:|
| `simple_select` | 26,690 | 964 | 2,227 |
| `simple_select_variables` | 29,105 | 1,204 | 2,661 |
| `select_many` | 25,463 | 946 | 2,191 |
| `select_many_variables` | 29,521 | 1,206 | 2,469 |
| `select_many_where` | 146,479 | 1,530 | 3,039 |
| `select_many_where_variables` | 163,897 | 3,680 | 4,839 |
| `object_relationship` | 29,046 | 946 | 2,191 |
| `object_relationship_variables` | 31,386 | 1,170 | 2,433 |
| `array_relationship` | 30,239 | 964 | 2,227 |
| `array_relationship_variables` | 32,606 | 1,222 | 2,661 |
| `relay_node_field` | 21,796 | 946 | 2,191 |
| `relay_node_field_variables` | 25,673 | 1,206 | 2,469 |
| **Median** | **29,313** | **1,187 (4.0 %)** | **2,451 (8.4 %)** |

Both rules hold: a hit costs 4.0 % of the stage (at most half allowed), and the miss overhead is 8.4 % (at most 10 % allowed). On every input the hit is under 5 % and the miss under 10 %.

**Housekeeping.** moka buffers writes and applies them in `run_pending_tasks`, which it runs on its own once enough are pending. A `housekeeping` bench measures that drain apart from the miss: 1,045 instructions with one pending insert, 12,842 with 32 (about 401 per insert). Counted per insert, as moka amortizes it, a miss costs 2,451 + 401 = 2,852, or **9.7 %** of the stage. A drain of a single insert would make it 3,496, or 11.9 %. Under load moka drains in batches, so the first figure is the realistic one, but it sits close to the 10 % line.

**Why the parse cache was dropped.** Against `parse_query` (median 14,965 instructions on the same inputs), its hit cost 648 (4.3 %), but its miss overhead cost 1,985 (13.3 %), already with foldhash and without housekeeping. That fails the 10 % rule, so it and its seam are gone. A parse-cache hit would also have served only the requests the normalized cache misses with text it has already seen.

## Memory (dhat, `tier1_memory`)

`cargo bench -p tier1-cache --bench tier1_memory` measures heap bytes kept per byte of query text over every `request.gql` of the engine's execution tests that resolves, and over the bench inputs:

| Value | Queries | Text bytes | Heap bytes | Aggregate | Min | Median | p90 | Max |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Parsed document | 250 | 83,765 | 2,722,075 | 32.50 | 14.93 | 34.31 | 52.29 | 126.12 |
| Normalized operation | 123 | 28,982 | 1,404,939 | 48.48 | 16.25 | 46.30 | 56.48 | 99.68 |

The parsed-document row is kept for the record. **Resident size at the bound**, filling the cache with the variables inputs and distinct values until it evicts:

| Cache | Bound | Entries | Weighed bytes | Heap bytes | Heap / bound |
|---|---:|---:|---:|---:|---:|
| Normalized query | 32 MiB | 2,730 | 33,550,790 | 26,981,071 | 0.80 |

The weigher overestimates, so the heap stays under the bound.

## End to end

### The command

On one hand-made boat `large` sandbox (8 cores, Linux x86_64), Dec 7, 2026, 11:12 to 13:08 UTC. `main` at `3b03c5fb6`, the branch's base then, was built in its own tree (`/home/user/main`). The branch was built in `/home/user/work`, and the `off` variant from the same tree with `cargo build --release --locked -p engine --bin mokeql --features tier1-cache/off --target-dir /home/user/offt`. Then:

```sh
cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 10 -- \
  --variant main=/home/user/main/target/release --variant branch=target/release \
  --variant off=/home/user/offt/release
cargo xtask bench crates/latency-harness/workloads/variables.json --repeat 10 -- (the same variants)
cargo xtask bench <each workload> --repeat 2 -- --variant branch-stages=target/release \
  --variant off-stages=/home/user/offt/release --stages branch-stages --stages off-stages --stages-one-in 10
```

Each run is 5 s of warm-up and 20 s measured, on a freshly started engine. A round runs the three variants back to back, in an order that rotates. The stage runs come apart, so tracing does not touch the end-to-end figures. The reports' `stamp.engine_commit` (`282d7c5`, dirty) is the sandbox's copy of this branch before the rebase onto #116 and #117 and before the review fixes (an export and a `debug_assert`). Those change nothing on the measured path. One boat start in all, and the sandbox was deleted afterwards.

The reports, written once without whitespace (`jq -c`):

- [`85-e2e-chinook.json`](85-e2e-chinook.json): 120 runs, 9,754,254 requests, **0 errors**.
- [`85-e2e-variables.json`](85-e2e-variables.json): 120 runs, 8,518,080 requests, **0 errors**.
- [`85-stages-chinook.json`](85-stages-chinook.json) and [`85-stages-variables.json`](85-stages-variables.json): every sampled trace arrived complete.

### Results

Latencies in µs, each the median of 10 runs. "Branch − off" is the median of the within-round differences, then the median within-round ratio, then the smallest and largest of the ten ratios, then how many of the 10 rounds the branch was lower.

**`chinook.json`** (five fixed requests, so every request after the first sending hits):

| Profile | main p50 | main p99 | off p50 | off p99 | branch p50 | branch p99 | Branch − off, p50 | Branch − off, p99 |
|---|---:|---:|---:|---:|---:|---:|---|---|
| one core, c1 | 460 | 934 | 466 | 942 | 451 | 929 | −17 (−3.7 %; −10 % to +5 %; 8/10) | −22 (−2.3 %; −19 % to +4 %; 7/10) |
| one core, c8 | 1,101 | 2,089 | 1,118 | 2,096 | 1,042 | 1,988 | −78 (−7.0 %; −9 % to +11 %; 9/10) | −126 (−6.1 %; −15 % to +23 %; 8/10) |
| all cores, c1 | 612 | 1,224 | 577 | 1,139 | 584 | 1,157 | −9 (−1.5 %; −15 % to +12 %; 6/10) | +0 (+0.1 %; −15 % to +16 %; 5/10) |
| all cores, c8 | 1,262 | 2,623 | 1,238 | 2,591 | 1,188 | 2,495 | −44 (−3.5 %; −15 % to +10 %; 7/10) | −51 (−2.0 %; −14 % to +10 %; 6/10) |

**`variables.json`** (drawn values and two roles; 90 to 100 % of requests hit, per the #79 note):

| Profile | main p50 | main p99 | off p50 | off p99 | branch p50 | branch p99 | Branch − off, p50 | Branch − off, p99 |
|---|---:|---:|---:|---:|---:|---:|---|---|
| one core, c1 | 763 | 1,475 | 762 | 1,484 | 769 | 1,588 | +21 (+3.1 %; −24 % to +26 %; 4/10) | +65 (+3.9 %; −36 % to +32 %; 4/10) |
| one core, c8 | 1,259 | 2,414 | 1,275 | 2,466 | 1,283 | 2,413 | −5 (+0.0 %; −12 % to +10 %; 5/10) | +5 (+0.2 %; −11 % to +9 %; 5/10) |
| all cores, c1 | 711 | 1,225 | 751 | 1,258 | 704 | 1,201 | −40 (−5.7 %; −20 % to +1 %; 9/10) | −60 (−4.9 %; −30 % to +1 %; 8/10) |
| all cores, c8 | 1,359 | 2,571 | 1,336 | 2,559 | 1,331 | 2,528 | −11 (−0.8 %; −12 % to +5 %; 5/10) | −23 (−0.9 %; −11 % to +8 %; 5/10) |

`off` and `main` are the same code path and differ only by noise (within-round ratios from −25 % to +53 %).

**Stages.** The median, over queries and the 2 runs, of each query's p50 for the `parse` and `normalize` spans, in µs:

| Workload | Profile | off: parse | off: normalize | branch: parse | branch: normalize |
|---|---|---:|---:|---:|---:|
| chinook | one core, c1 | 4.3 | 10.6 | 2.0 | 0.6 |
| chinook | one core, c8 | 4.2 | 9.4 | 1.8 | 0.7 |
| chinook | all cores, c1 | 4.3 | 10.4 | 1.9 | 0.6 |
| chinook | all cores, c8 | 4.5 | 10.4 | 2.0 | 0.8 |
| variables | one core, c1 | 4.0 | 9.6 | 2.1 | 0.6 |
| variables | one core, c8 | 3.1 | 7.4 | 1.8 | 0.6 |
| variables | all cores, c1 | 4.4 | 10.9 | 3.0 | 0.9 |
| variables | all cores, c8 | 5.8 | 14.0 | 3.0 | 1.0 |

On hits `normalize` is under 1 µs and `parse` (now the key and the lookup) about 2 µs.

### Reading it

- **Parse and normalize together cost about 14 µs per request in these workloads, not the 25 to 45 µs the ticket expected.** The cache brings them to about 3 µs. So the best end-to-end gain is about 11 µs at p50.
- **`chinook.json`.** The branch beats `off` at p50 in all four profiles, in 6 to 9 rounds of 10. At one core c1 it gains 17 µs, about what the stage figures predict. At c8, where the engine's CPU is the bottleneck, it gains more (78 µs at one core).
- **`variables.json`.** At one core c1 the median round has the branch 21 µs slower (4 rounds of 10 lower). That is well within the profile's spread, whose within-round ratios run from −24 % to +26 %: an 11 µs gain cannot be seen in that noise. The other three profiles are lower or equal. No profile rises beyond its spread on either workload.
- **Keep.** The cache passes both instruction-count rules, and the stage spans show it removes nearly all of parse and normalize on hits. End to end it is a small gain where the noise allows one to be seen, and no loss beyond the spread anywhere. So it is kept.

## Tests

- `crates/tier1-cache/tests/normalized_property.rs`: seed 85, 10,000 cases over the variables workload's metadata and its five queries, with drawn values, a fresh value on 1 sending in 10, and the operation name sent 80 % of the time. In every case, the cached operation equals the uncached one. Two roles never share an entry, and in more than half the cases the role changes the operation. Two sessions of one role with different session variables share one entry. Repeating the first request is a hit. Also: changing a variable value changes the operation, and errors (a parse error, an unknown field, a variable of the wrong type) leave the cache empty.
- `crates/tier1-cache` unit tests: the key encoding (operators, numeric types, length prefixes, `None` against empty, LEB128) and the weigher.
- `crates/engine/tests/server_timing.rs`: `a_repeated_query_reports_every_stage` sends a query twice. The second request, a hit, still reports every stage in `Server-Timing`.
