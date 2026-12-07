# As built: GraphQL responses written through rowset-writer from compiled output shapes

Under [ADR 0014: serialize straight from RowSet](../../0014-serialize-straight-from-rowset.md), ticket [#82](https://github.com/pyowell/mokeql/issues/82): step 1, second half, the cut-over. GraphQL queries no longer build a `serde_json::Value` tree per response: `process_response` compiles the IR's selection into an output shape and hands the `RowSet`s to `rowset_writer`, which writes the response bytes. The writer itself is [#77's](77-rowset-writer.md).

The results are in [`82-chinook.json`](82-chinook.json), [`82-serialize.json`](82-serialize.json) and [`82-chinook-one-core-c1.json`](82-chinook-one-core-c1.json): the harness's reports, written once without whitespace (`jq -c`), with the sandbox's build paths replaced by `<main tree>` and `<branch tree>`.

## What was built

**The compiler.** `crates/graphql/frontend/src/process_response.rs` is now the GraphQL compiler of output shapes, plus the calls to the writer. It walks the IR's `ResultSelectionSet` once per response:

| IR field | Output shape |
|---|---|
| `__typename` | `FieldSource::Constant`, the type name |
| `Field` with no selection set | `Column` |
| `Field` with a selection set | `Nested`, with the field's shape and cardinality |
| `GlobalIDField`, `RelayNodeInterfaceID` | `GlobalId`, the type name and its `(id key, column)` pairs |
| `RelationshipToModel` | `Relationship` |
| `RelationshipToModelAggregate` | `Aggregates`, keyed by `mk_alias_from_graphql_field_path` as today |
| `RelationshipToCommand` | `Command` |

Keys are the aliases. `ProcessResponseAs` becomes `RootShape`, and the root command's response config becomes `ResponseConfig`. Shapes are built per request, not cached: building one costs a few allocations per field, small next to the `Value` tree it replaces, and caching it is ADR 0015's business.

**The type changes.**

- `ProcessedResponse.response` is `Box<RawValue>`, and `RootFieldResult.result` is `Result<Box<RawValue>, FieldError>`. A nullable field's error becomes `null` as before.
- `lang-graphql`'s `Response.data` is an `IndexMap<Alias, Box<RawValue>>`. `IntoResponse` writes the body with `serde_json::to_writer` into a `Vec` sized from the raw values' lengths, not through `axum::Json`. A serialization error gives the same 500 and text that `axum::Json` gave.
- `_entities` is written as one raw array. Introspection, `_service` and `__typename` at the root still build a `Value` (or a string) and convert it once (`serde_json::value::to_raw_value`): they are off the hot path.
- `subscribe.rs` needed no change: it goes through the same `RootFieldResult` and `Response`.
- The workspace's serde_json gains the `raw_value` feature.

**In the writer** (`crates/rowset-writer`, MokeQL's own):

- `write_raw` writes into a buffer of its own (256 bytes plus 128 per top-level row to start with) and returns it as a `Box<RawValue>`.
- `write_procedure_result` and `write_procedure_result_raw` write a mutation's procedure result, which has no `RowSet`. This was left open by #77; mutations are off the hot path, but keeping both trees would mean keeping the old code.
- `raw_value::into_raw_value` turns the bytes into a `Box<RawValue>` without parsing them again (below).

**Errors keep today's text.** `WriteError::BadNdcResponse` maps to `NDCUnexpectedError::BadNDCResponse` and `WriteError::Json` to `FieldError`'s JSON variant, as #77 planned. The differential check below compares the error text too.

## How the old code is kept, and the differential test

The old `Value`-tree code is kept as a test-only copy, `process_response/value_tree.rs`: the code as it was, with the tracer replaced by a no-op and `pub(super)` visibility. It is compiled only with the frontend's `process-response-differential` feature, in debug builds. The engine turns that feature on through its dev-dependency on the frontend, so every engine test (`just test` and the offline tests) runs both paths: each `process_response` and `process_mutation_response` call also runs the old code and asserts that the bytes, the forwarded headers and the error text are equal. A release build, and the engine binary, never contain it.

On top of that, `crates/engine/tests/serialize_differential.rs` runs without services, so `cargo xtask pr` and CI run it. It sends nine of the custom connector's execution fixtures (nested selects, relationships, functions and procedures with output permissions and forwarded headers, relationships to commands, aggregates) to an engine with an in-process custom connector, compares each response with the fixture's `expected.json` and checks its forwarded headers. The differential check is live in that test too.

`crates/graphql/frontend/tests/global_id.rs` pins `FieldSource::GlobalId`'s bytes to `graphql_schema::GlobalID`'s encoding: one key column, several given out of order (`GlobalID` sorts them), values of every JSON kind, and the version constant the two share.

`crates/rowset-writer/tests/raw_value.rs` checks that `write_raw` gives `write`'s bytes and errors on every bench input and returns a root command's forwarded headers, and that a procedure result is written through its shape, with its configured headers forwarded. The differential check covers the procedure path against the old code.

**Changed test expectations** (no golden file or snapshot changed):

- `crates/engine/tests/common.rs`, `compare_graphql_responses`: compares the response's serialized string with the golden one. It used to compare `serde_json::Value`s, which `Box<RawValue>` is not. The golden file is still written as before (pretty, through a `Value`), and the comparison is no weaker: equal strings imply equal values.
- `common.rs` gains `read_sessions`, the session-reading code that each execution test had inline, so the new test can use it.

## The `Box<RawValue>` without a second parse

`serde_json` builds a `Box<RawValue>` either by parsing the text (`RawValue::from_string`) or by serializing into it. Both cost about as much as writing the response, which would give back much of what step 1 saves on large responses. The writer's output is valid JSON by construction: every value goes through `serde_json`, every key and constant was serialized by `serde_json` when the shape was built, and the rest is ASCII punctuation and base64. So `into_raw_value` converts a `Box<str>` to a `Box<RawValue>` with `transmute`. `RawValue` is `#[repr(transparent)]` over `str`, and serde_json does the same cast inside. Debug builds (every test) still parse the bytes and panic if they are not JSON. A unit test checks the size, a round trip, and the reverse cast (address, length, alignment), so a serde_json release that changes the layout fails it. This is the ticket's one `unsafe` block.

## Compile errors come first

Today's code reads rows and finds a broken IR (for example a global ID with no key columns) only when it reaches it. Now the shape is compiled before any row is read, so such an error is returned even for a response with no rows. Only malformed IR can hit this, which `generate_ir` never makes, and the error text is the same.

## The serialize workload

`crates/latency-harness/workloads/serialize.json` runs on chinook's stack and profiles (ndc-postgres v0.1, noAuth, role admin, one core or all cores at c1 and c8, 5 s warm-up, 20 s measured), with one extra metadata file:

- `serialize/track_wide.json` adds `TrackWide`, every one of Track's nine columns (the chinook fixture's `Track` type has four), its model `TracksWide` (root field `TrackWide`, ordered by `TrackId`), and the relationship `Album.TracksWide`. `UnitPrice` is a `Float`.

| Query | Response | Rows |
|---|---|---|
| `reference_50` | 50 albums with their artist, about 4.7 kB | 50 + 50 |
| `track_1000` | 1,000 tracks with all nine columns, about 170 kB | 1,000 |
| `wide_10000` | The first 662 tracks, each with its album's tracks (all nine columns), about 1.8 MB | 662 + 10,012 |

`wide_10000` is nested because Track has only 3,503 rows: 10,000 rows come only through a relationship fan-out, without changing the seed data. 662 tracks is the smallest prefix whose albums' tracks add up to at least 10,000 (10,012), computed from the seed. An album's tracks repeat under each of its tracks, as a fan-out does.

## Benchmarks

### The commands

One hand-made boat `large` sandbox (8 cores, Linux x86_64), Dec 7, 2026. `main` was built at the merge base, `f6f642d`, in its own tree on the same sandbox; the branch was this ticket's tree (the report's `stamp` says `branch-82`, dirty). Main has since gained three commits (#111, #112, #114); none touches the GraphQL response path (#112's prototypes are behind a feature the engine does not turn on).

```sh
cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release \
  --variant main-stages=<main tree>/target/release --variant branch-stages=target/release \
  --stages main-stages --stages branch-stages --stages-one-in 10
cargo xtask bench crates/latency-harness/workloads/serialize.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release
```

They took 35 min and 17 min. The traced variants are separate, so the `main` and `branch` end-to-end figures carry no tracing cost. Then, as the ticket advises for few-percent effects, 10 more rounds of `chinook.json`'s one core, c1 profile alone (main and branch, no stages), from a copy of the workload with only that profile (`zz-chinook-c1.json`, on the sandbox only); 9 min. **0 errors** in all three reports.

How to read the tables: each round runs every variant once, in turn, on the same engine build and stack, so the ratio branch / main within a round cancels most of the drift between rounds. "Branch / main" is the median of the per-round ratios, with their range in brackets. "Spread" is main's run-to-run spread for that figure, (largest − smallest) / smallest. Latencies are in µs, medians across rounds.

### `serialize.json`

| Query | Profile | p50 main → branch | Branch / main, p50 | Spread | p99 main → branch | Branch / main, p99 | Spread |
|---|---|---|---|---|---|---|---|
| `reference_50` | one core, c1 | 2,240 → 2,112 | 95.1 % (91.6–97.4) | 19.9 % | 4,208 → 3,867 | 89.7 % (84.1–100.1) | 33.6 % |
| `track_1000` | one core, c1 | 6,623 → 4,621 | **73.2 %** (68.0–74.0) | 9.8 % | 9,247 → 6,523 | **70.5 %** (66.2–76.1) | 24.3 % |
| `wide_10000` | one core, c1 | 54,369 → 28,698 | **55.1 %** (50.5–64.1) | 30.1 % | 72,710 → 38,629 | **57.6 %** (48.2–65.8) | 36.9 % |
| `reference_50` | one core, c8 | 103,098 → 40,645 | **39.4 %** (37.7–41.1) | 5.0 % | 254,864 → 116,281 | **45.7 %** (42.9–47.5) | 5.2 % |
| `track_1000` | one core, c8 | 21,166 → 10,099 | **47.9 %** (22.1–52.8) | 152 % | 238,941 → 117,859 | **49.4 %** (44.1–49.9) | 5.4 % |
| `wide_10000` | one core, c8 | 174,903 → 83,588 | **47.8 %** (47.6–48.5) | 3.7 % | 320,423 → 150,186 | **46.2 %** (44.3–49.7) | 2.8 % |
| `reference_50` | all cores, c1 | 2,263 → 2,095 | 95.7 % (86.0–96.6) | 13.4 % | 4,996 → 4,726 | 99.0 % (56.2–158.1) | 169 % |
| `track_1000` | all cores, c1 | 6,261 → 4,549 | **73.6 %** (64.9–75.4) | 13.9 % | 9,653 → 7,879 | 82.5 % (63.3–104.4) | 36.2 % |
| `wide_10000` | all cores, c1 | 51,664 → 28,367 | **55.0 %** (49.7–58.1) | 17.1 % | 67,557 → 37,901 | **56.8 %** (50.7–63.4) | 31.7 % |
| `reference_50` | all cores, c8 | 19,824 → 12,259 | 62.4 % (26.6–72.3) | 97 % | 111,542 → 59,904 | 66.0 % (34.9–93.2) | 77.7 % |
| `track_1000` | all cores, c8 | 10,791 → 7,837 | 77.1 % (48.5–85.1) | 52.8 % | 110,258 → 61,418 | 70.3 % (37.4–97.6) | 68.6 % |
| `wide_10000` | all cores, c8 | 89,298 → 50,700 | 62.9 % (36.9–69.1) | 65.2 % | 226,043 → 110,530 | 62.2 % (33.7–93.3) | 77.7 % |

Bold: the whole range of per-round ratios lies further from 100 % than main's spread allows, i.e. beyond the run-to-run spread. At one core, c8 the engine's single core is saturated by the large responses, so the queue in front of it shrinks with the work and every query, `reference_50` included, gains far more than its own serialize time.

### `chinook.json`, end to end

| Query | Profile | p50 main → branch | Branch / main, p50 | Spread | p99 main → branch | Branch / main, p99 | Spread |
|---|---|---|---|---|---|---|---|
| `album_by_id` | one core, c1 | 517.9 → 526.2 | 102.6 % (95.9–108.3) | 23.3 % | 784.1 → 830.1 | 98.6 % (87.6–128.2) | 50.8 % |
| `albums_artist_50` | one core, c1 | 1,091 → 1,050 | 97.7 % (90.7–101.2) | 26.6 % | 1,628 → 1,643 | 93.9 % (88.4–137.1) | 17.9 % |
| `artists_albums_tracks` | one core, c1 | 1,074 → 1,010 | 93.6 % (86.4–98.5) | 16.4 % | 1,654 → 1,603 | 90.3 % (85.1–119.3) | 29.7 % |
| `tracks_50` | one core, c1 | 657.1 → 632.7 | 96.1 % (90.0–102.1) | 25.3 % | 961.9 → 982.6 | 95.9 % (89.5–130.4) | 47.0 % |
| `tracks_by_album` | one core, c1 | 594.0 → 606.6 | 101.9 % (94.5–107.2) | 28.0 % | 965.7 → 1,012 | 98.0 % (94.2–134.5) | 51.2 % |
| `album_by_id` | one core, c8 | 1,559 → 1,336 | **85.7 %** (81.5–88.3) | 6.7 % | 2,840 → 2,396 | **85.2 %** (77.6–90.6) | 14.0 % |
| `albums_artist_50` | one core, c8 | 2,249 → 1,912 | **85.3 %** (81.9–86.9) | 5.4 % | 3,726 → 3,125 | **83.9 %** (78.3–88.5) | 11.4 % |
| `artists_albums_tracks` | one core, c8 | 2,218 → 1,806 | **81.8 %** (78.6–83.6) | 5.2 % | 3,707 → 3,005 | **81.3 %** (77.3–84.8) | 13.8 % |
| `tracks_50` | one core, c8 | 1,703 → 1,439 | **84.6 %** (80.9–86.2) | 6.1 % | 3,057 → 2,542 | **83.1 %** (78.2–89.6) | 14.6 % |
| `tracks_by_album` | one core, c8 | 1,723 → 1,417 | **82.8 %** (78.7–85.1) | 6.0 % | 3,102 → 2,472 | **80.6 %** (73.5–86.7) | 14.1 % |
| `album_by_id` | all cores, c1 | 571.4 → 576.0 | 99.4 % (96.1–104.7) | 8.5 % | 910.6 → 920.1 | 105.9 % (100.5–107.5) | 28.5 % |
| `albums_artist_50` | all cores, c1 | 1,212 → 1,148 | 95.0 % (91.9–98.6) | 5.6 % | 1,770 → 1,674 | 99.3 % (94.6–101.0) | 22.9 % |
| `artists_albums_tracks` | all cores, c1 | 1,191 → 1,070 | 90.7 % (86.9–96.0) | 5.2 % | 1,784 → 1,597 | 97.7 % (88.4–100.5) | 23.3 % |
| `tracks_50` | all cores, c1 | 750.1 → 694.5 | 93.3 % (89.9–98.8) | 6.6 % | 1,162 → 1,077 | 100.1 % (92.3–102.8) | 21.1 % |
| `tracks_by_album` | all cores, c1 | 689.5 → 663.3 | 97.2 % (92.8–106.4) | 8.4 % | 1,140 → 1,118 | 104.6 % (97.8–111.9) | 34.7 % |
| `album_by_id` | all cores, c8 | 1,265 → 1,260 | 100.0 % (85.4–102.8) | 20.5 % | 2,750 → 2,681 | 96.2 % (80.0–102.5) | 35.3 % |
| `albums_artist_50` | all cores, c8 | 2,054 → 1,979 | 97.9 % (83.1–100.7) | 17.7 % | 3,761 → 3,583 | 95.8 % (82.5–102.1) | 24.3 % |
| `artists_albums_tracks` | all cores, c8 | 2,046 → 1,893 | 95.1 % (79.9–97.1) | 19.0 % | 3,720 → 3,518 | 93.9 % (78.0–102.2) | 28.2 % |
| `tracks_50` | all cores, c8 | 1,472 → 1,420 | 96.8 % (82.8–99.4) | 18.5 % | 2,995 → 2,840 | 93.8 % (78.5–102.6) | 33.8 % |
| `tracks_by_album` | all cores, c8 | 1,352 → 1,357 | 100.1 % (85.5–104.3) | 19.5 % | 2,900 → 2,747 | 95.2 % (80.8–104.4) | 32.3 % |

### `chinook.json`, one core, c1: 10 more rounds, and all 15 pooled

| Query | 10 rounds: p50 branch / main | p99 branch / main | Main's p50 spread | 15 rounds: p50 branch / main (rounds faster) | p99 (rounds faster) |
|---|---|---|---|---|---|
| `album_by_id` | 97.9 % (81.3–112.0) | 97.6 % (71.9–127.8) | 36.4 % | 98.0 % (10 of 15) | 98.6 % (9 of 15) |
| `albums_artist_50` | 92.1 % (75.6–106.5) | 93.1 % (74.5–116.3) | 81.1 % | 93.6 % (12 of 15) | 93.5 % (12 of 15) |
| `artists_albums_tracks` | 88.3 % (71.8–102.8) | 91.0 % (64.0–116.3) | 47.6 % | 89.2 % (14 of 15) | 90.7 % (10 of 15) |
| `tracks_50` | 92.4 % (77.1–105.6) | 93.0 % (67.9–128.3) | 34.8 % | 92.7 % (13 of 15) | 94.5 % (10 of 15) |
| `tracks_by_album` | 95.9 % (80.3–113.0) | 95.3 % (62.3–134.6) | 39.8 % | 96.8 % (10 of 15) | 96.5 % (10 of 15) |

### Stages, `chinook.json`

Traced variants, one request in 10, measured as in [#9's note](../../0005/as-built/9-upstream-baseline.md#how-stages-are-measured). Each cell is main p50 / p99 → branch p50 / p99 in µs, the median across the 5 rounds. "Server overhead" is the engine's time on the server less the connector round trip; "Overhead" adds the client side.

| Query | Profile | Decode | Assemble and serialize | Server overhead | Overhead | End to end (traced) |
|---|---|---|---|---|---|---|
| `album_by_id` | one core, c1 | 2.2 / 3.5 → 2.2 / 3.8 | 10.9 / 23.6 → 10.9 / 23.7 | 105.0 / 200.8 → 106.5 / 185.3 | 202.7 / 326.7 → 206.0 / 348.8 | 548.2 / 864.6 → 556.1 / 882.7 |
| `albums_artist_50` | one core, c1 | 34.0 / 77.7 → 34.4 / 75.0 | **74.6 / 138.5 → 21.0 / 41.0** | 216.7 / 409.6 → 170.2 / 316.7 | 324.8 / 660.5 → 280.1 / 546.3 | 1,187 / 1,961 → 1,142 / 1,792 |
| `artists_albums_tracks` | one core, c1 | 49.7 / 105.1 → 49.9 / 103.0 | **123.3 / 247.3 → 29.2 / 55.9** | 290.0 / 600.1 → 205.1 / 381.4 | 410.1 / 826.6 → 323.8 / 672.9 | 1,145 / 1,975 → 1,071 / 1,703 |
| `tracks_50` | one core, c1 | 23.6 / 56.7 → 25.1 / 72.4 | **55.1 / 92.5 → 17.8 / 31.2** | 181.0 / 324.5 → 149.7 / 250.9 | 280.4 / 465.6 → 249.7 / 407.4 | 708.5 / 1,194 → 685.9 / 1,092 |
| `tracks_by_album` | one core, c1 | 4.3 / 13.9 → 4.3 / 12.3 | 15.0 / 29.8 → 12.1 / 26.8 | 128.9 / 274.1 → 127.6 / 236.0 | 239.6 / 449.3 → 240.4 / 412.0 | 645.8 / 1,262 → 663.8 / 1,134 |
| `album_by_id` | one core, c8 | 1.9 / 3.0 → 1.9 / 2.8 | 9.5 / 20.6 → 9.6 / 17.7 | 90.6 / 141.7 → 90.3 / 137.1 | 692.1 / 1,540 → 571.7 / 1,437 | 1,602 / 3,664 → 1,388 / 3,002 |
| `albums_artist_50` | one core, c8 | 32.7 / 52.8 → 32.4 / 52.4 | 69.3 / 110.2 → 19.8 / 33.5 | 204.2 / 312.2 → 153.9 / 238.2 | 847.5 / 1,959 → 637.6 / 1,617 | 2,277 / 5,396 → 1,929 / 4,492 |
| `artists_albums_tracks` | one core, c8 | 48.1 / 79.2 → 48.2 / 79.7 | 120.2 / 190.8 → 27.6 / 44.6 | 279.5 / 429.6 → 186.8 / 291.6 | 946.6 / 2,064 → 669.5 / 1,691 | 2,267 / 4,811 → 1,848 / 4,891 |
| `tracks_50` | one core, c8 | 22.1 / 39.5 → 22.0 / 37.5 | 54.2 / 82.7 → 16.6 / 29.7 | 170.2 / 253.1 → 131.4 / 203.6 | 772.0 / 1,810 → 617.2 / 1,557 | 1,742 / 4,423 → 1,476 / 3,530 |
| `tracks_by_album` | one core, c8 | 3.9 / 7.4 → 3.9 / 9.3 | 13.5 / 25.9 → 10.7 / 18.5 | 115.7 / 180.2 → 111.9 / 171.9 | 809.8 / 1,750 → 606.7 / 1,436 | 1,781 / 4,091 → 1,464 / 3,572 |
| `album_by_id` | all cores, c1 | 2.6 / 8.7 → 2.5 / 7.9 | 12.7 / 35.1 → 12.5 / 33.0 | 128.4 / 256.1 → 128.4 / 246.3 | 241.3 / 404.6 → 237.0 / 381.8 | 629.1 / 938.0 → 633.8 / 903.9 |
| `albums_artist_50` | all cores, c1 | 47.2 / 123.9 → 52.4 / 120.0 | 83.8 / 156.9 → 23.1 / 54.8 | 268.4 / 463.3 → 215.1 / 370.9 | 391.7 / 606.8 → 332.7 / 547.1 | 1,313 / 1,746 → 1,260 / 1,745 |
| `artists_albums_tracks` | all cores, c1 | 63.6 / 173.8 → 67.3 / 160.7 | 136.6 / 270.4 → 32.4 / 66.1 | 344.6 / 620.4 → 251.6 / 435.2 | 482.3 / 791.8 → 379.7 / 599.8 | 1,319 / 1,796 → 1,194 / 1,837 |
| `tracks_50` | all cores, c1 | 33.4 / 85.3 → 36.2 / 80.8 | 65.1 / 119.1 → 20.0 / 52.6 | 229.4 / 419.0 → 191.3 / 367.5 | 348.2 / 562.0 → 303.3 / 505.4 | 836.9 / 1,149 → 789.9 / 1,130 |
| `tracks_by_album` | all cores, c1 | 5.3 / 16.6 → 5.3 / 17.7 | 17.9 / 42.7 → 13.7 / 43.3 | 166.1 / 369.6 → 171.5 / 347.1 | 303.6 / 554.2 → 293.0 / 596.0 | 781.1 / 1,151 → 770.3 / 1,206 |
| `album_by_id` | all cores, c8 | 2.7 / 10.8 → 2.6 / 11.8 | 14.0 / 45.7 → 13.3 / 38.0 | 152.2 / 470.3 → 144.8 / 431.2 | 424.8 / 1,576 → 411.9 / 1,413 | 1,393 / 3,273 → 1,375 / 3,106 |
| `albums_artist_50` | all cores, c8 | 54.3 / 235.7 → 53.4 / 252.6 | 103.0 / 266.8 → 26.1 / 77.7 | 339.0 / 899.7 → 250.8 / 751.1 | 636.2 / 1,840 → 533.3 / 1,590 | 2,255 / 4,171 → 2,075 / 4,135 |
| `artists_albums_tracks` | all cores, c8 | 79.0 / 325.8 → 80.4 / 381.8 | 179.1 / 535.1 → 38.1 / 115.1 | 451.9 / 1,106 → 306.6 / 876.9 | 780.6 / 1,948 → 617.5 / 1,625 | 2,240 / 4,123 → 2,000 / 3,927 |
| `tracks_50` | all cores, c8 | 40.4 / 181.7 → 41.4 / 138.9 | 81.1 / 327.7 → 22.7 / 56.2 | 290.6 / 854.7 → 223.0 / 696.1 | 573.6 / 1,654 → 493.7 / 1,447 | 1,623 / 3,492 → 1,517 / 3,280 |
| `tracks_by_album` | all cores, c8 | 5.8 / 23.4 → 5.7 / 20.7 | 20.4 / 70.3 → 14.9 / 50.2 | 194.0 / 635.2 → 178.1 / 569.8 | 481.4 / 1,640 → 447.3 / 1,393 | 1,511 / 3,360 → 1,450 / 3,235 |

## Against "Done when"

1. **Assemble and serialize of `albums_artist_50` at one core, c1 below 193 µs p50: met.** 21.0 µs p50 (41.0 µs p99), against 74.6 µs on main in the same run. The 193 µs is [#9's baseline](../../0005/as-built/9-upstream-baseline.md), on a slower sandbox. The stage drops to a quarter to a third for every query with more than a few rows, and decode is unchanged, as it should be until step 2.
2. **p50 and p99 drop beyond the spread for `albums_artist_50`, `artists_albums_tracks` and `track_1000` on the one-core profiles: met for `track_1000` (both one-core profiles) and for all three at one core, c8; not shown beyond the spread at one core, c1 for `albums_artist_50` and `artists_albums_tracks`.** At one core, c1 those two drop in the median, 92 to 94 % and 88 to 94 % over 15 rounds, and the branch was faster in 12 and 14 of 15 rounds at p50. But the engine's saving there is about 45 to 90 µs at p50 (server overhead, stages table) out of about 1.1 ms end to end, and main's run-to-run spread at that profile on this sandbox is 16 to 81 %, so no number of rounds affordable here puts the whole range of ratios below 100 %. This is the same limit #83 foresaw for step 2 and #79 for the c1 profiles.
3. **No rise beyond the spread for any other query or profile: met.** The largest median ratios above 100 % are `album_by_id` p99 at all cores, c1 (105.9 %, spread 28.5 %), `tracks_by_album` p99 at all cores, c1 (104.6 %, spread 34.7 %) and `album_by_id` p50 at one core, c1 (102.6 %, spread 23.3 %; 98.0 % pooled over 15 rounds). Their stages show no change.
4. **No golden or snapshot changes; `just test` passes on boat; `cargo xtask pr` passes.** See the pull request for the runs; the instruction-count gate's result is reported there.

## Choices Paul can overrule

- The `transmute` to `Box<RawValue>` above, instead of `RawValue::from_string`'s second parse. Without it, large responses would give back much of the saving.
- The old code kept as a feature-gated, debug-only copy that every engine test runs, rather than a fixed corpus of recorded responses. It can be deleted with the feature at any time; nothing in a release build depends on it.
- `wide_10000` is nested (662 tracks, 10,012 tracks under their albums) rather than 10,000 top-level rows, which the seed data does not have.
- Shapes are compiled per request and not cached.
