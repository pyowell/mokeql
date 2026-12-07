# As built: crates/rowset-writer, the writer and its micro bench

Under [ADR 0014: serialize straight from RowSet](../../0014-serialize-straight-from-rowset.md), ticket [#77](https://github.com/pyowell/mokeql/issues/77): step 1, first half. The writer exists and is measured; nothing on the request path calls it yet (the GraphQL cut-over is [#82](https://github.com/pyowell/mokeql/issues/82)). No upstream file changed except the workspace `Cargo.toml`'s member list (and `Cargo.lock`).

## What was built

`crates/rowset-writer` (MokeQL's own) exports one function, `write(out, rowsets, root) -> Result<Written, WriteError>`, and the shape types it walks:

- `OutputShape::object(Vec<(String, FieldSource)>)`: keys in output order. Each key is escaped once, when the shape is built, into a ready prefix (`{"key":` or `,"key":`). An empty shape stands for a field with no selection set: a nested value or command value read through it is copied as it is.
- `FieldSource`: `Column`, `Constant` (`__typename`), `GlobalId { typename, columns: Vec<GlobalIdColumn> }`, `Nested { column, shape, cardinality }`, `Relationship { column, shape, cardinality }`, `Aggregates { column, shape: AggregateShape }`, `Command { column, command: CommandShape }`.
- `AggregateShape::object(Vec<(String, AggregateField)>)` with `AggregateField::{Value, Constant, Object}`: the aggregate regrouping, `ProcessResponseAs::Aggregates` and relationship aggregates.
- `RootShape` (today's `ProcessResponseAs`): `Rows { shape, cardinality }`, `Aggregates(AggregateShape)`, `Command { command, response_config }`. `Written.response_headers` carries a root command's forwarded headers.
- `WriteError::{BadNdcResponse { summary }, Json(serde_json::Error)}`, which the cut-over maps to `NDCUnexpectedError::BadNDCResponse` and `FieldInternalError::JsonSerialization`, so error responses keep today's text.

How it meets the ADR's promises:

- **Nothing allocated per row beyond `out`'s growth.** Rows are read where they are: top-level rows as `ndc_models` gives them, nested relationship rows and nested objects through `Value::as_object`, nested aggregates and command rows the same. A global ID is encoded with base64's `EncoderWriter` straight into `out` (its buffer is on the stack). dhat counts 7 allocations for writing the reference query and 15 for 10,000 wide rows, all of them `out` growing (table below).
- **Same bytes as today.** Values are written with `serde_json::to_writer`, the serializer today's `serde_json::to_vec` of the `Value` tree uses, in the shape's key order.
- **Same errors, word for word.** Each error summary is today's text. Where today's code parses with `serde_json::from_value` (a nested array or object with a selection, a command's array, a nested `RowSet`), the writer checks the value's shape without parsing, and only when the check fails parses a clone of it the old way, for serde_json's own message. A nested `RowSet` with a `groups` member, or written as an array, takes the same parse and is then walked typed, so the writer accepts exactly what today's code accepts. Today's code also takes each column out of its row as it reads it, so a column read twice in one object (or an aggregate twice in one tree) is "missing" the second time; the shape marks such reads when it is built, and the writer gives the same error.

Choices against the ADR's outline (all technical; Paul can overrule):

- `FieldSource::Constant` takes a `serde_json::Value`, serialized once when the shape is built, not a `Box<RawValue>`: the workspace's serde_json has no `raw_value` feature yet (the cut-over adds it, ADR 0014 step 1), and this ticket changes no upstream file for it.
- `GlobalId` takes `(id_key, column)` pairs, not columns alone: the `id` object's keys are OpenDD field names and the columns are names GraphQL makes up from the alias and the field, and the writer should know neither naming rule.
- A command's response config sits on `RootShape::Command`, not on each command: today the root's config is handed down to every relationship to a command below it (whose forwarded headers are then dropped), and the writer does the same.
- A "missing field" error names the column read. In GraphQL the column is the alias, so the text is today's.
- Two dependencies beyond the four the ADR names: `indexmap` (ndc-models' rows are `indexmap::IndexMap`s, and ndc-models does not re-export the crate) and `serde`, unused in the code, only so that the crate builds on its own (`-p rowset-writer`): ndc-models' `arc-relation` feature needs serde's `rc` feature but does not turn it on, and the workspace's serde does. Neither adds a crate to the build. `dhat` is new as a dev-dependency.

Not built here: no entry point for a mutation's command value (`process_command_mutation_response` takes a procedure's `result`, with no `RowSet` and no `__value` row; the writer's command-value walk is private, and the cut-over can expose it, since v1 is read-only and mutations are off the hot path), no GraphQL shape compiler and no test pinning `GlobalId` to `graphql_schema::GlobalID` (both [#82](https://github.com/pyowell/mokeql/issues/82)), no raw-leaf decode (step 2), no groups root case for MCP ([ADR 0016](../../0016-crates-mcp-shape.md)), and "Output shape" is not yet in `CONTEXT.md`: the ADR asks the build ticket to add it, and this ticket keeps to new files, so it is left to the cut-over, which finishes step 1.

## Tests

`tests/write.rs`, 22 offline tests plus the crate's doctest. Every case runs through the writer and through `value_tree` (below), and requires the same bytes, the same forwarded headers or the same error text from both. They cover every `FieldSource`, every `RootShape` case (rows many and one, aggregates, command with and without a selection, with forwarded headers, null, no rows, too many rows) and every error summary.

The inputs:

- Recorded once from ndc-postgres (the `postgres_connector_ndc_v01` service, as the chinook workload uses it) on the Chinook data, on a boat sandbox, for hand-written NDC requests in `fixtures/requests/`: `reference_50` (the reference query), `track_1000`, `artists_albums_tracks` (two levels of array relationships), `institutions_nested` (nested objects and arrays, nulls), `track_aggregates` and `artist_albums_aggregate`. `fixtures/README.md` says how to record them again.
- Hand-written, modelled on the custom connector's responses: global IDs, commands, forwarded headers and bad responses, which the Chinook data has no example of. These were not recorded from the engine's fixtures, as the ticket asked: the custom connector would have needed its image built and each NDC request written for it, for responses as small as these. The hand-written cases pin their exact expected JSON; the recorded ones pin prefixes and lengths, and agree byte for byte with `value_tree`. A mistake made in both the writer and the port would pass, so the cut-over's differential test against the real `process_response` (#82) remains the check of record.

`value_tree` (`benches/support/value_tree.rs`) is `process_response.rs` ported line by line onto the output shapes: an `IndexMap` per row with values moved out of the connector's rows, `from_value` / `to_value` for nested rows and `RowSet`s, and `serde_json::to_vec` at the end. It is the bench's baseline and the tests' oracle until the cut-over's differential test runs the real `process_response`.

## Benchmark

`benches/rowset_write.rs` (criterion, then p50 and p99 of single decode-and-writes timed one by one), `benches/rowset_write_allocs.rs` (dhat) and `benches/iai_rowset_write.rs` (callgrind, in the gate). Inputs: `reference_50` (50 albums with their artist, 5.3 kB from the connector), `track_1000` (1,000 `Track` rows, all 9 columns, 171 kB) and `wide_10000` (10,000 rows as wide as `Track`, generated from `track_1000` with their own `TrackId` and `Name`, about 1.8 MB). Each variant decodes the connector's bytes with serde_json into `Vec<RowSet>` and writes the response. Step 2's variants (#83) join as more entries of `Variant` on the same inputs.

Run on a boat `large` sandbox (8 vCPU), `taskset -c 2` (one pinned core), release profile, mimalloc (the engine's allocator), Rust 1.94, on 2026-12-07.

Single decode-and-writes, timed one by one (µs per response):

| input | variant | samples | p50 | p99 | mean | response bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| reference_50 | **writer** | 40,000 | **36.2** | **48.3** | 37.0 | 4,667 |
| reference_50 | value_tree | 40,000 | 70.3 | 88.6 | 71.7 | 4,667 |
| track_1000 | **writer** | 4,000 | **1,266** | **1,833** | 1,312 | 169,814 |
| track_1000 | value_tree | 4,000 | 2,557 | 3,627 | 2,652 | 169,814 |
| wide_10000 | **writer** | 400 | **18,100** | **23,656** | 18,560 | 1,748,095 |
| wide_10000 | value_tree | 400 | 37,301 | 48,084 | 37,531 | 1,748,095 |

The writer's p50 is 51 %, 50 % and 49 % of `value_tree`'s, and its p99 55 %, 51 % and 49 %.

criterion medians (µs), decoding and writing, and writing alone (the decoded rows are the input; `value_tree` gets a fresh copy outside the timing):

| input | decode and write: writer | value_tree | write alone: writer | value_tree |
| --- | ---: | ---: | ---: | ---: |
| reference_50 | 35.3 | 70.9 | 7.8 | 43.8 |
| track_1000 | 1,192 | 2,507 | 302 | 1,573 |
| wide_10000 | 16,449 | 39,968 | 3,883 | 25,104 |

Writing alone, the writer takes 18 %, 19 % and 15 % of today's time; decoding is now most of what is left, which is what step 2 (#83) measures next.

Allocations per response (dhat):

| input | variant | write: blocks | write: bytes | decode and write: blocks | decode and write: bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| reference_50 | **writer** | **7** | 16,256 | **613** | 97,102 |
| reference_50 | value_tree | 1,108 | 105,094 | 1,714 | 185,940 |
| track_1000 | **writer** | **12** | 524,160 | **7,707** | 3,501,054 |
| track_1000 | value_tree | 27,696 | 4,661,292 | 35,391 | 7,638,186 |
| wide_10000 | **writer** | **15** | 4,194,176 | **76,861** | 34,885,098 |
| wide_10000 | value_tree | 276,846 | 45,605,496 | 353,692 | 76,296,418 |

Instruction counts of the gate's `iai_rowset_write` (the write alone): 150,432 (`reference_50`), 5,497,833 (`track_1000`) and 53,821,377 (`wide_10000`).

These are micro-bench numbers for one stage, not end to end: nothing on the request path changed, so no `cargo xtask bench` run was made. The end-to-end effect comes with the cut-over (#82), against "Assemble and serialize" in [the baseline](../../0005/as-built/9-upstream-baseline.md) (193 / 371 µs p50 / p99 on the reference query).
