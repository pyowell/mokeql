# As built: request coalescing at the connector client

Under [ADR 0018: request coalescing joins identical connector requests in flight](../../0018-request-coalescing-at-the-connector-client.md). Ticket [#84](https://github.com/pyowell/mokeql/issues/84). Spec: [05 Caching](../../../spec/05-caching.md), tier 2. Notices and the patch list follow [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md). The measurements are in [84-request-coalescing.json](84-request-coalescing.json).

**Paul decided to keep request coalescing on Dec 11, 2026** ([#84](https://github.com/pyowell/mokeql/issues/84)). At concurrency 8, all-core p50 and p99 fell 28% and throughput rose 40%. On one core, p50 fell 11% and p99 rose 8%. Paul accepted the one-core tail and the misses above ADR 0018’s instruction bound. The measurements below predate the rebase. [#194](https://github.com/pyowell/mokeql/issues/194) measures the final main branch.

## What changed

| Where | Change |
| --- | --- |
| `crates/coalesce` (new) | `Flights<K, V>`: a `Mutex<HashMap>` of `WeakShared` flights, the write epoch, `WriteGuard`, and `led` and `joined` counts. `ndc.rs`: `NdcKey`, `TRACE_IDENTITY_HEADERS`, `NdcFlightOutput`, `NdcFlightError`, and `NdcFlights`. The `leak-test` feature lets the leak test leave one part out of the key. |
| `crates/engine-types/src/lib.rs` | `HttpContext::ndc_flights: Option<Arc<NdcFlights>>`. `None` turns coalescing off. |
| `crates/engine/src/state.rs`, `bin/engine/main.rs` | `build_state` enables flights by default. The server applies `--coalesce` or `MOKEQL_COALESCE` once at startup, before it shares the state with the routes. |
| `crates/engine/src/routes/metrics.rs` | With coalescing on, `/metrics` reports `mokeql_ndc_flights_led_total` and `mokeql_ndc_flights_joined_total` alongside admission counters. Each join saves one connector call. A request keeps its admission permit while waiting. |
| `crates/execute/src/ndc/client.rs` | `query_post` and `query_post_raw` share `query_body`, which serializes the body once. Then `send_query` builds the key and leads or joins a flight. The flight runs `send_and_read` (the `send_request` and `read_response_body` spans) under the leader's OpenTelemetry context. Each waiter decodes the shared body itself. A joined request opens a `join_ndc_flight` span with `mokeql.leader_trace_id`. Every waiter rebuilds the shared error: `Connector`, `InvalidConnector` and `ResponseTooLarge` keep their kind and status, and anything else becomes the new `Error::Joined`. |
| `crates/execute/src/ndc.rs` | `fetch_from_data_connector` passes the flights. The other six configurations pass `None`. A `write_guard` bumps the epoch at the end of the mutation fetch and of the three relational-write fetches. |
| `crates/utils/tracing-util` | `server_timing::STAGES` gains `join_ndc_flight`, right after `build_ndc_request`. `setup.rs` moves the engine's propagator set into `text_map_propagator()`, so the leak test installs the same set. |
| `crates/latency-harness` | GraphQL and MCP tool calls count `join_ndc_flight` time toward the connector round trip. The harness reports the share of complete traces with a join per request, per run, across runs and at each open-loop step. |
| `crates/latency-harness/workloads/chinook-unique.json` (new) | chinook's five queries, each with `_not: {<key>: {_eq_opendd: $nonce}}` and `$nonce` drawn fresh on every sending (`fresh: {one_in: 1}`, the variables workload's draws from #109), so that no two requests are the same and nothing ever joins. |
| Tests, benches, `jsonapi` and `graphql-ws` test helpers | Set `ndc_flights`: `Some` in the engine's own tests (`tests/common.rs`), `None` elsewhere. |

Each edited upstream file carries its notice, and `MOKEQL_PATCHES.md` is regenerated.

## Where it departs from the ADR

- **`traceresponse` is trace identity too.** The engine binary's propagators include opentelemetry-contrib's `TraceContextResponsePropagator`, which injects a per-request `traceresponse` header. Left in the key, it made every key unique: the first benchmark run joined 0 % of requests. `TRACE_IDENTITY_HEADERS` now lists it. To catch the next header of this kind, the leak test installs `tracing_util::text_map_propagator`, the binary's own set. Without the `traceresponse` entry it fails at once: a pair that differs only in trace context makes two calls.
- **A key is hashed once, with foldhash.** The ADR names no hasher. With std's SipHash, hashing the body three times (lookup, insert, remove) was 8,000 of the miss path's 10,900 instructions. `Flights` now hashes each key once with `foldhash::quality::RandomState` (foldhash 0.1.5 was already in `Cargo.lock` through hashbrown, so no new crate enters the build). The map reuses that hash through a pass-through hasher, and each step looks the key up once (the `entry` API). Keys stay exact: equal hashes are followed by a full comparison.
- **The key stores URL and headers in one buffer.** Each part is a 4-byte length and its bytes. This costs one allocation and one copy per key, instead of a boxed URL plus a boxed slice of cloned headers. `parts_do_not_run_into_each_other` tests the encoding.
- **Leaving a key part out is a cargo feature, `leak-test`, not `#[cfg(test)]`.** The leak test lives in `crates/engine/tests`, which `cfg(test)` of `crates/coalesce` does not reach. With the feature on, each key costs one relaxed atomic load.
- **The leak test leaves the URL out together with `x-mokeql-connector-name`.** The corpus's two connector links have different URLs and different connector names, so without the URL the name alone still keeps their keys apart. Together, the property fails as it must.
- **`chinook-unique.json` was measured with a `nonce_variable` of this branch's own.** That setting gave every request a fresh negative `$nonce`. After the rebase it uses #109's fresh draws instead, which give every sending a fresh positive value from 1,000,000. That is above every key of the fixture, so the rows and the uniqueness are the same. A one-round run after the rebase had 0 errors on all four profiles.
- **In `chinook-unique.json`, `album_by_id` is `Album(where: {AlbumId: {_eq_opendd: 1}, _not: ...})`.** The by-key field `AlbumByID` takes no `where`. The rows are the same as chinook's.
## Startup and terminology

Paul answered ADR 0018’s first question on Dec 11, 2026. Request coalescing has its own switch. Set `MOKEQL_COALESCE=off` or pass `--coalesce off` to set `HttpContext::ndc_flights` to `None`. The flag takes precedence. Only lowercase `off` disables coalescing. An unset or empty value and every other value enable it. The plan cache was dropped in [#87](../../0015/as-built/87-plan-cache.md), so there is no `MOKEQL_CACHE` setting. This change leaves the future per-model CachePolicy field undecided.

Paul also approved the [glossary](../../../../CONTEXT.md) entries “request coalescing”, “flight” and “joined request”.

## Tests

- The binary tests build engine state with the default, `off`, and other values. They check that only `off` removes flights and that the flag binds to `MOKEQL_COALESCE`.
- The leak test also checks that two identical overlapping queries produce one connector call, one lead and one join in the node counters. The harness tests cover joined GraphQL and MCP traces, mixed calls and incomplete traces.

- `crates/coalesce` unit tests (13):
  - `Flights`: the same key joins and a different key never does; followers still get the output when the leader is dropped; dropping every waiter cancels the call and removes the entry; a finished flight is not joinable; an epoch bump keeps later keys apart; every waiter sees the error; a cancelled flight does not remove a newer one.
  - `NdcKey`: trace identity, `traceresponse` included, is left out; every other part tells keys apart; parts do not run into each other; an unknown header is in the key.
- `crates/engine/tests/coalesce_leak.rs`, the ADR's property test:
  - 2,000 cases from seed 84, on two engines per worker, one coalescing and one not, both against a gate connector.
  - Each pair must make exactly the connector calls its requests would make alone, and every response must equal its reference.
  - Probes confirm that the argument preset, the remote join, baggage and the forwarded cookie reach the connector.
  - Each weakened key must fail with a leak-type error: body, baggage, URL with connector name, and the epoch (by a mutation between the two requests of a pair).
  - The gate holds the first response until the pair has made two flight decisions or a request finishes without contacting the connector. The epoch test waits for the first read to capture its rows before sending the mutation. With the epoch removed, the write must succeed and the later read must return the exact pre-write response.
  - The offline run after the rebase passed all 2,000 pairs. In 1,200 pairs a join saved a connector call.

## Measured on boat

The original paired run used a boat large sandbox on 2026-12-07. The JSON records the two binary directories relative to the sandbox workspace. Variant `main` is the merge base `98b0aa648`, built in its own tree; `branch` is this branch. Both variants predate the main commits this branch was later rebased onto (#109 to #119, among them the normalized-query cache and the rowset writer); they change the engine's own work, not the connector round trip that coalescing joins. Ratios are branch ÷ main within each round: their median, then their range. Spreads are the harness's run-to-run spread of each variant.

### chinook (8 rounds)

| Profile | p50 main → branch (µs) | p50 ratio | p99 main → branch (µs) | p99 ratio | Throughput (req/s) |
| --- | --- | --- | --- | --- | --- |
| one-core-c1 | 951 → 959 (spread 196 %, 115 %) | 1.07 (0.72 to 1.47) | 3,694 → 4,530 (spread 408 %, 203 %) | 1.07 (0.55 to 3.48) | 863 → 791 |
| one-core-c8 | 1,509 → 1,349 (spread 14 %, 16 %) | **0.89 (0.84 to 0.93)** | 3,403 → 3,613 (spread 23 %, 31 %) | **1.08 (0.98 to 1.25)** | 4,908 → 5,280 |
| all-cores-c1 | 902 → 861 | 0.97 (0.89 to 1.13) | 2,058 → 1,920 | 0.93 (0.87 to 1.11) | 1,003 → 1,044 |
| all-cores-c8 | 1,575 → 1,097 (spread 42 %, 25 %) | **0.72 (0.56 to 0.77)** | 3,353 → 2,299 (spread 78 %, 52 %) | **0.72 (0.44 to 0.84)** | 4,719 → 6,608 |

- **one-core-c8 p50** is lower in all 8 rounds.
- **one-core-c8 p99** is higher in 7 of 8, which the 2-round stage run repeats (1.32 and 1.18). A likely cause: when a flight lands, every waiter wakes at once and decodes, assembles and serializes on the engine's one core in turn, so the last of them waits behind the rest. This was not profiled further.
- **all-cores-c8** is lower in every round at both percentiles, with 40 % more throughput.
- **The c1 profiles** show no rise beyond their spread. one-core-c1's rounds ranged from 0.72 to 1.47 on this sandbox.

### Fewer connector calls (stage run, chinook, 2 rounds, 1 request in 10 traced)

| Profile | Traced requests that joined a flight | Connector calls per request |
| --- | --- | --- |
| one-core-c8 | 78.7 to 81.2 % by query | about 0.2 (main: 1) |
| all-cores-c8 | 78.7 to 84.0 % by query | about 0.2 (main: 1) |
| one-core-c1, all-cores-c1 | 0 | 1 |

### chinook-unique (5 rounds): nothing joins, so this is the miss path's cost

| Profile | p50 ratio | p99 ratio |
| --- | --- | --- |
| one-core-c1 | 0.95 (0.65 to 1.07) | 0.94 (0.58 to 1.58) |
| one-core-c8 | 1.02 (0.93 to 1.10) | 0.99 (0.73 to 1.18) |
| all-cores-c1 | 1.02 (0.70 to 1.19) | 0.92 (0.48 to 1.57) |
| all-cores-c8 | 0.84 (0.65 to 1.23) | 0.79 (0.62 to 1.29) |

No rise beyond the spread. Each variant's spread was 10 to 180 % on this sandbox.

### Instruction counts (`iai_coalesce`, in the gate)

| Query | `build_ndc_request` | `miss` | miss ÷ build (bound: 0.25) | `join` |
| --- | --- | --- | --- | --- |
| album_by_id | 5,917 | 2,681 | 0.45 | 1,537 |
| tracks_50 | 8,837 | 2,717 | 0.31 | 1,590 |
| albums_artist_50 | 11,073 | 2,826 | 0.26 (0.25 on a run where build counted 11,371) | 1,729 |
| artists_albums_tracks | 16,338 | 3,000 | 0.18 | 1,954 |
| tracks_by_album | 9,985 | 2,804 | 0.28 | 1,699 |

- `miss` measures what coalescing adds to a request that joins nothing, on a map that has held a flight before (as in a running engine):
  - building the key and hashing it;
  - the failed lookup and the insert;
  - the `Shared` flight, polled to its end;
  - removing the entry.
- `miss` started at 10,900 to 16,000 instructions with SipHash. Hashing once with foldhash, then the one-buffer key, brought it to 2,700 to 3,000.
- About 1,200 of what is left is `futures::Shared` itself: its inner `Arc`, the boxed future, and the waker slab it allocates on first poll. That is the mechanism the ADR chose.
