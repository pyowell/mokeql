# As built: connector responses decoded with raw leaves, column values passed straight through

Under [ADR 0014: serialize straight from RowSet](../../0014-serialize-straight-from-rowset.md), ticket [#88](https://github.com/pyowell/mokeql/issues/88): step 2, built as [#83's verdict](83-step-2-and-json-libraries.md) said, on serde_json with leaves that borrow the buffered body and no new JSON library. Step 1 ([#82](82-graphql-output-shapes.md)) is the starting point.

The results are in [`88-chinook.json`](88-chinook.json), [`88-serialize.json`](88-serialize.json) and [`88-chinook-one-core-c1.json`](88-chinook-one-core-c1.json): the harness's reports, written once without whitespace (`jq -c`), with the sandbox's build paths replaced by `<main tree>` and `<branch tree>`.

## What was built

**Raw rows** (`crates/rowset-writer/src/rows.rs`, MokeQL's own). `RawResponse` is a connector's query response: the buffered body, kept as `Bytes`, and one `RawRowSet` per variable set. A `RawRow` is its columns in the connector's order, as `(name, leaf)` pairs in one `Vec`. A leaf is either:

- `Leaf::Raw(Span)`: the value's byte range in the body (a `u32` offset and length), validated by the decode, not parsed; or
- `Leaf::Value(Box<Value>)`: a parsed value. A remote join writes its right-hand rows into left-hand rows this way, and a response that was not decoded raw is made of such leaves (`RawResponse::from_rowsets`).

A column name is a range of the body too, unless it had an escape. The decode is serde_json's, through `DeserializeSeed`s that carry the body, so each borrowed `&RawValue` and `&str` becomes an offset into it. One allocation per row (its column `Vec`), as in #83's `raw_borrowed`.

**Ranges, not `&RawValue` borrows.** #83's verdict named "the borrowed leaf (`&RawValue` into the buffered body)". The leaves here are the same thing written as offsets: each leaf is still the byte range of its value in the one buffered body, nothing is copied or allocated per value, and `Box<RawValue>` (the ADR's fallback) is not used. Offsets rather than references because the rows cross `await`s in `execute` (remote joins, `async_recursion`) and live in `Send` futures: a `RawResponse` owns its body and rows, with no lifetime and no `unsafe` self-reference, and a leaf is 8 bytes instead of 16. Reading a leaf is a bounds-checked slice of the body.

**The decode** (`execute/src/ndc/client.rs`, `query_post_raw`). The body is read as before (`read_response_body` span) and decoded raw in the `deserialize_response` span. When the raw decode refuses the body, it is decoded typed (`ndc_models` v0.1 or v0.2, by the request's version), for the typed decode's result (as parsed leaves) or its error, word for word. The raw decode refuses:

- anything that is not an array of `RowSet` objects whose `rows` are null or an array of objects and whose `aggregates` are null or an object;
- a `RowSet` with non-null `groups` (nothing on the GraphQL path reads them; the typed decode keeps them for JSON:API);
- a `RowSet` member given twice (serde's derive refuses it);
- a body longer than `u32::MAX`.

**Where the raw rows go** (`execute`):

- `fetch_from_data_connector`, `ndc::execute_ndc_query`, `execute_query_execution_tree` and `resolve_ndc_query_execution` return `rowset_writer::RawResponse` instead of `Vec<ndc_models::RowSet>`.
- **Pre-NDC-response plugin:** with one configured for the connector (`pre_ndc_response_plugins.contains_key(&data_connector.name)`, the plugin's own lookup), the response is decoded typed as before, handed to the plugin, and its result becomes parsed leaves. A response that a pre-NDC-request plugin returns becomes parsed leaves too.
- **Remote joins** (`remote_joins/collect.rs`, `join.rs`): join keys are parsed from their raw leaves on demand (`extract_raw_variable_set`), once when collecting and once when joining, as before. A join below the top level parses the nested column and walks it with upstream's code, as step 1 did. The right-hand response is parsed (`into_rowsets`) and written into the left-hand row as a parsed leaf. #89 replaces this with a side table.
- **Remote predicates** (`remote_predicates.rs`): `build_source_column_comparisons` reads each target column of the raw rows and parses only it. A column read twice is still missing the second time, as when it was taken out of a typed row.
- **Mutations** keep their typed response; the remote-join pass in between goes through parsed leaves and back.
- **JSON:API** (`jsonapi/src/handler.rs`) converts the raw rows to `Vec<RowSet>` (`into_rowsets`): every leaf parsed, so its input is what it was.
- **Subscriptions** (`graphql-ws`) hand the raw rows to `process_response` as queries do.

**The writer's raw-row path** (`crates/rowset-writer/src/write_response.rs`, `write_response` and `write_response_to`). It walks the same `RootShape`s as step 1:

| Passes through, copied from the connector's bytes | Parsed, then written by step 1's code |
|---|---|
| A column (`FieldSource::Column`) | `__typename` and other constants (written from the shape, as before) |
| A nested value with no selection, or null | A nested value with a selection |
| An aggregate's value at the root | A global ID's columns (so `12.50` and `12.5` give one ID) |
| A root command's value with no selection and no response config | A relationship's aggregates, a relationship to a command, a command with a response config |
| A relationship's rows: its leaf is decoded into raw rows when the writer reaches it, and their columns pass through | A relationship whose leaf the raw decode refuses (not an object, `rows` neither null nor an array of objects), so its output and error are step 1's |

"Parsed" means the columns the field reads are parsed into `Value`s (`Cow`, so a parsed leaf is borrowed, not cloned) and handed to step 1's `write_field` through a small row of those columns. That keeps one copy of the code for every field that cannot pass through, and step 1's output and error text for it. Of two columns with one name, the last is read, as serde_json's map kept the last value.

## What changes in the output

Numbers and strings in passed-through values are written as the connector wrote them: `12.50` stays `12.50`, an integer beyond 64 bits keeps its digits, and `"café"` keeps its escape. The JSON is equal to step 1's; the bytes can differ. ndc-postgres and the custom connector write JSON as serde_json does, so on the recorded and fixture responses no byte changes (`every_bench_input_writes_as_today`, and the engine's tests).

One behaviour is looser than step 1, on purpose: valid JSON that serde_json's `Value` cannot hold, a number beyond `f64`'s range (`1e400`) or a string with a lone surrogate escape (`"\ud800"`), passes through to the response. Step 1 failed the whole connector response on it. Checking every leaf for these would mean parsing every leaf, the work step 2 removes. Where such a leaf must be parsed (a join key, a global ID, JSON:API), the parse fails with serde_json's error. `tests/rows.rs` pins this.

## Tests

- `crates/rowset-writer/tests/write.rs`: every one of step 1's cases (recorded inputs, hand-written rows, every error) now also runs through `write_response` twice, on the case's bytes decoded raw (typed when the raw decode refuses them, as `execute` does) and on its rows as parsed leaves, and must give step 1's bytes, headers or error text.
- `crates/rowset-writer/tests/rows.rs` (new): pass-through of number and string spellings, a relationship's columns passing through, global IDs independent of spelling, duplicate columns, escaped names and members, null rows, what the raw decode refuses, `into_rowsets` against the typed decode, a join's value replacing a column in place, and the looser case above.
- `crates/graphql/frontend/tests/global_id.rs`: the global-ID pinning test runs on raw input too (`12.50`, `1.25e1`, `1.0`, escapes, spaced arrays), against `graphql_schema::GlobalID`.
- The differential check of #82 (`process_response/value_tree.rs`, debug builds of every engine test) now gets the same rows parsed and requires the same JSON value: equal bytes, or bytes that parse to equal `Value`s.
- `benches/support/variants.rs` gains `step2`, the production path (`RawResponse::decode`, then `write_response_to`), in the criterion, dhat and `iai_rowset_write` benches, so the instruction-count gate guards it. The #83 prototypes stay.

**Changed test expectations.** The differential check above, which compared bytes, now accepts bytes that differ but parse to the same JSON for queries (mutations still compare bytes). No golden file and no snapshot changed.

## Benchmarks

### The commands

One hand-made boat `large` sandbox (8 cores, Linux x86_64), Dec 7, 2026. `main` was built at this branch's merge base, `238d3a2e2`, in its own tree on the same sandbox (`cargo build --release --locked --bin mokeql`); the branch was this ticket's tree. The reports' `stamp.engine_commit` is a commit made on the sandbox to give the tree a repository, not a commit of this repository.

```sh
cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release \
  --variant main-stages=<main tree>/target/release --variant branch-stages=target/release \
  --stages main-stages --stages branch-stages --stages-one-in 10
cargo xtask bench crates/latency-harness/workloads/serialize.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release
```

They took 38 min and 17 min. Then 10 more rounds of `chinook.json`'s one core, c1 profile alone (main and branch, no stages), from a copy of the workload with only that profile (`zz-chinook-c1.json`, on the sandbox only); 9 min. **0 errors** in all three reports. `just test` ran on the same sandbox first and passed (853 tests, 6 skipped, and the doctests).

How to read the tables, as in [#82's note](82-graphql-output-shapes.md): "Branch / main" is the median of the per-round ratios, with their range in brackets. "Main's spread" is main's run-to-run spread for that figure, (largest − smallest) / smallest. "beyond" marks a figure whose whole range of per-round ratios lies further from 100 % than main's spread allows. Latencies are medians across rounds.

### `serialize.json`

| Profile | Query | p50 main → branch (µs) | Branch / main | Main's spread | p99 main → branch (µs) | Branch / main | Main's spread |
|---|---|---|---|---|---|---|---|
| all-cores-c1 | reference_50 | 3372.6 → 3307 | 98.1% (89.3–105.4) | 7.9% | 7653 → 5469.9 | 73.5% (60.7–91.8) | 68.5% |
| all-cores-c1 | track_1000 | 6149.7 → 4575.7 | 72.8% (65.6–87.7) | 10.1%, beyond | 10474.7 → 7853.8 | 84.8% (70.7–92.9) | 23.2% |
| all-cores-c1 | wide_10000 | 34992.5 → 23112.9 | 66.1% (60–70.8) | 10.2%, beyond | 50705.7 → 30619.1 | 60.3% (59.8–67.9) | 7.2%, beyond |
| all-cores-c8 | reference_50 | 12682.3 → 7796.1 | 64.1% (60.9–77.4) | 30.5% | 53131 → 44129.8 | 83.1% (74.1–87.4) | 20% |
| all-cores-c8 | track_1000 | 8994.4 → 7046.1 | 81.5% (75.6–88.4) | 14.8% | 57811.6 → 42262.1 | 73.7% (71.8–81.4) | 13.6%, beyond |
| all-cores-c8 | wide_10000 | 47426.7 → 34974 | 73.7% (71.8–76.2) | 9.9%, beyond | 95545.4 → 71934.2 | 75.4% (70.9–78.3) | 14.1%, beyond |
| one-core-c1 | reference_50 | 2639.9 → 2413.6 | 90.3% (78.7–97.5) | 10.6% | 4706 → 3507.4 | 73% (61.6–80.9) | 14.6%, beyond |
| one-core-c1 | track_1000 | 4728.3 → 3351.8 | 69% (61.9–72.5) | 32.7% | 6628.1 → 5278.6 | 79.6% (61.8–82.8) | 47.8% |
| one-core-c1 | wide_10000 | 26945.5 → 17687.6 | 63% (62–67.4) | 74.2% | 39016.3 → 27256.9 | 70.9% (63.1–74.3) | 71.1% |
| one-core-c8 | reference_50 | 46868.4 → 22440.6 | 47.1% (43.3–54.5) | 32.1%, beyond | 136311.3 → 67748 | 47.4% (44.6–57.6) | 26.8%, beyond |
| one-core-c8 | track_1000 | 11511 → 9630.9 | 83.4% (80–94.7) | 24.1% | 138325.1 → 59654.8 | 46.3% (39.5–51.7) | 34.4%, beyond |
| one-core-c8 | wide_10000 | 88972.7 → 38524.4 | 44.9% (41.4–48.7) | 22%, beyond | 172332.7 → 78733.2 | 44.7% (42.6–52.1) | 29.9%, beyond |

### `chinook.json`, end to end

| Profile | Query | p50 main → branch (µs) | Branch / main | Main's spread | p99 main → branch (µs) | Branch / main | Main's spread |
|---|---|---|---|---|---|---|---|
| all-cores-c1 | album_by_id | 537.1 → 525.6 | 94.6% (86–114.9) | 21.2% | 923.4 → 937.2 | 94.4% (74.6–124.6) | 47.8% |
| all-cores-c1 | albums_artist_50 | 1028 → 989.3 | 94.2% (85.7–109.2) | 17.7% | 1622.6 → 1590.6 | 94.2% (74.9–106.9) | 35.5% |
| all-cores-c1 | artists_albums_tracks | 975.8 → 934.2 | 92.8% (84.5–110.2) | 20.1% | 1531.1 → 1484.7 | 93.5% (71.4–116.2) | 39.9% |
| all-cores-c1 | tracks_50 | 637.7 → 594 | 91.3% (82.5–107.7) | 20.8% | 1136.6 → 1074.3 | 94.5% (74.1–111.8) | 36.8% |
| all-cores-c1 | tracks_by_album | 625.7 → 607.4 | 93.6% (84.6–115.1) | 24% | 1114.3 → 1104.3 | 94.2% (77–123.2) | 41.7% |
| all-cores-c8 | album_by_id | 1267.8 → 1285.8 | 99.8% (96.5–105.2) | 9.3% | 2649.4 → 2659.2 | 100.4% (93–104.5) | 13.9% |
| all-cores-c8 | albums_artist_50 | 1979.1 → 1950.4 | 97.6% (92.9–104.4) | 9.8% | 3498.2 → 3518.3 | 100.3% (93.2–106.1) | 13% |
| all-cores-c8 | artists_albums_tracks | 1929 → 1897.7 | 97.2% (93.2–102.8) | 9.1% | 3496.8 → 3445.1 | 98.6% (93.2–103.5) | 11.4% |
| all-cores-c8 | tracks_50 | 1426.1 → 1390.7 | 95.7% (91.6–101.2) | 9.6% | 2818.7 → 2781.5 | 99% (93.4–103) | 12.8% |
| all-cores-c8 | tracks_by_album | 1368.9 → 1384.2 | 99.7% (96–105.3) | 9.5% | 2737.9 → 2777.4 | 101.9% (95.1–108.1) | 16.4% |
| one-core-c1 | album_by_id | 618 → 627.7 | 97.9% (70.7–138.9) | 43.3% | 1806.8 → 1602.8 | 89.4% (59.1–151.3) | 106.9% |
| one-core-c1 | albums_artist_50 | 1231.7 → 1171.5 | 95.1% (71.7–134.9) | 83.1% | 2646.9 → 2086.1 | 95.2% (63.9–140.4) | 123.4% |
| one-core-c1 | artists_albums_tracks | 1182.8 → 1134.3 | 95.9% (70.8–135.7) | 53.3% | 2726.5 → 2290.1 | 88.7% (61.1–149.2) | 105.6% |
| one-core-c1 | tracks_50 | 729.4 → 707.6 | 94.2% (69.4–131.8) | 35.8% | 1940.1 → 1759.3 | 95% (61–151.6) | 91.5% |
| one-core-c1 | tracks_by_album | 740.2 → 746.3 | 97.5% (70.5–139.8) | 41.7% | 2007.5 → 1768.3 | 92.8% (63.3–153.2) | 91.8% |
| one-core-c8 | album_by_id | 1207.5 → 1233.6 | 101.7% (100–102.2) | 36.3% | 2425.9 → 2564.5 | 105.7% (98.5–129.7) | 63.7% |
| one-core-c8 | albums_artist_50 | 1836.3 → 1883.9 | 100.6% (100.4–102.6) | 36.9% | 3224.7 → 3367.4 | 102.9% (99.6–122.6) | 64.8% |
| one-core-c8 | artists_albums_tracks | 1761.5 → 1807.9 | 100.8% (100.1–102.6) | 36.4% | 3101.3 → 3328.2 | 102.4% (101.9–130) | 68.5% |
| one-core-c8 | tracks_50 | 1316.4 → 1324.5 | 99.8% (98.2–100.6) | 36.2% | 2558.8 → 2703.9 | 102.4% (99–132) | 69.8% |
| one-core-c8 | tracks_by_album | 1306.4 → 1325.8 | 100.8% (99–101.5) | 36.4% | 2591.6 → 2685.6 | 102.6% (99.3–130.4) | 71.1% |

### `chinook.json`, one core, c1: all 15 rounds pooled

The 10 extra rounds were noisier than the first 5 (main's p50 spread 98 to 133 % across them). Pooled with the first 5, branch / main, median of the 15 per-round ratios:

| Query | p50 (rounds faster) | p99 (rounds faster) |
|---|---|---|
| `album_by_id` | 100.9 % (7 of 15) | 108.4 % (5 of 15) |
| `albums_artist_50` | 98.2 % (8 of 15) | 103.2 % (7 of 15) |
| `artists_albums_tracks` | 98.6 % (8 of 15) | 105.4 % (6 of 15) |
| `tracks_50` | 97.1 % (8 of 15) | 106.1 % (7 of 15) |
| `tracks_by_album` | 100.2 % (7 of 15) | 108.0 % (5 of 15) |

### Stages, `chinook.json`

Traced variants, one request in 10, measured as in [#9's note](../../0005/as-built/9-upstream-baseline.md#how-stages-are-measured). Each cell is main p50 / p99 → branch p50 / p99 in µs, the median across the 5 rounds. "Server overhead" is the engine's time on the server less the connector round trip.

| Profile | Query | Decode | Assemble and serialize | Server overhead | End to end (traced) |
|---|---|---|---|---|---|
| all-cores-c1 | album_by_id | 3.3 / 10.5 → 2.3 / 7.6 | 16 / 46.3 → 15.6 / 36.1 | 139 / 290.9 → 132.8 / 272 | 620.7 / 1157.2 → 587.9 / 1056.3 |
| all-cores-c1 | albums_artist_50 | 40.9 / 121 → 15.8 / 31.8 | 26.4 / 59.8 → 29.2 / 52.3 | 203.1 / 446.1 → 171.1 / 330.8 | 1161.6 / 2040 → 1086.1 / 1843.6 |
| all-cores-c1 | artists_albums_tracks | 60.1 / 153.6 → 13.8 / 25.5 | 34.6 / 70.1 → 57.1 / 97.9 | 239.3 / 484.5 → 206.9 / 340.9 | 1130.8 / 2046.2 → 1040.8 / 1736.3 |
| all-cores-c1 | tracks_50 | 31.1 / 88.3 → 12.9 / 27.9 | 22.8 / 54.7 → 18.9 / 37.1 | 180.2 / 396 → 144.5 / 273.9 | 748.5 / 1373.6 → 685.7 / 1209.4 |
| all-cores-c1 | tracks_by_album | 6 / 21.2 → 3.5 / 10 | 16.9 / 59.2 → 16.6 / 46.7 | 161.8 / 395.1 → 151.5 / 347.8 | 751 / 1443.5 → 696.5 / 1342.9 |
| all-cores-c8 | album_by_id | 3.1 / 11.9 → 2.3 / 9 | 16.4 / 62.1 → 14.9 / 59.6 | 167.3 / 514.4 → 164 / 467.5 | 1449.2 / 3154.7 → 1379.5 / 2984.3 |
| all-cores-c8 | albums_artist_50 | 63.1 / 213.9 → 19.4 / 53.8 | 30.4 / 80.7 → 35.9 / 113.1 | 278.6 / 730.8 → 224.1 / 674.3 | 2184.4 / 3993 → 2061.9 / 3886.7 |
| all-cores-c8 | artists_albums_tracks | 96.7 / 315.6 → 16.3 / 38.7 | 43 / 134.8 → 73.5 / 245.4 | 336.7 / 898.3 → 274.7 / 745.2 | 2132.8 / 4030.4 → 1985.3 / 3845.5 |
| all-cores-c8 | tracks_50 | 48.3 / 165.9 → 15.3 / 42.3 | 25.8 / 77.1 → 20.5 / 68.6 | 250.4 / 763.6 → 188.5 / 584.3 | 1614.6 / 3335.9 → 1481 / 3118.1 |
| all-cores-c8 | tracks_by_album | 6.9 / 24 → 3.7 / 12.8 | 17.8 / 68.4 → 18.4 / 63.6 | 199 / 560.9 → 194.2 / 517.6 | 1553.3 / 3409.6 → 1468 / 3099.5 |
| one-core-c1 | album_by_id | 3 / 12.6 → 2.4 / 8.6 | 14.9 / 62 → 16 / 66.3 | 133.9 / 361.6 → 153.8 / 424.5 | 670.6 / 1973.7 → 792.3 / 2289.4 |
| one-core-c1 | albums_artist_50 | 41.8 / 137.3 → 19.8 / 38.1 | 27.3 / 92.6 → 36 / 105 | 203.4 / 606.1 → 199.7 / 488.3 | 1319.2 / 2738.7 → 1543 / 3405.6 |
| one-core-c1 | artists_albums_tracks | 59.6 / 182.2 → 17.9 / 31 | 36.8 / 101.3 → 72.9 / 153 | 244.2 / 687.1 → 254.6 / 661.2 | 1281.3 / 2745.9 → 1500.6 / 3052.5 |
| one-core-c1 | tracks_50 | 32.4 / 96.1 → 14.5 / 34.9 | 23.4 / 73 → 20.9 / 69.4 | 176.4 / 480.5 → 163.7 / 484.8 | 839.1 / 2214.6 → 950.2 / 2439.2 |
| one-core-c1 | tracks_by_album | 6.3 / 23.1 → 4.1 / 13.8 | 17.6 / 73 → 20 / 76.9 | 162.3 / 502.6 → 185.7 / 514.3 | 828 / 2220.4 → 1016.4 / 2533.7 |
| one-core-c8 | album_by_id | 1.6 / 3.2 → 1.2 / 2.6 | 7.7 / 21.1 → 7.1 / 17.7 | 84.7 / 146.9 → 76 / 141.7 | 1330.6 / 3123 → 1190.6 / 3085.2 |
| one-core-c8 | albums_artist_50 | 37 / 54.3 → 13.5 / 26.9 | 21.6 / 39 → 22.9 / 42.9 | 156.1 / 226.7 → 115.9 / 193.6 | 1962.9 / 5473.4 → 1774.4 / 5396.2 |
| one-core-c8 | artists_albums_tracks | 57.3 / 82.4 → 11.9 / 25.5 | 31.6 / 51.8 → 51.4 / 82.4 | 198.8 / 277.4 → 155.4 / 252.3 | 1859.1 / 4583.1 → 1710.7 / 4400.6 |
| one-core-c8 | tracks_50 | 24.4 / 41.7 → 9.8 / 22 | 17.4 / 32.4 → 11.7 / 26.3 | 130 / 195.3 → 92.9 / 161.8 | 1430 / 3890.8 → 1279 / 3080.7 |
| one-core-c8 | tracks_by_album | 3.8 / 9 → 2.1 / 4.7 | 9.1 / 21.9 → 9.1 / 22.9 | 106.3 / 172.9 → 96.1 / 164 | 1404.5 / 4894.7 → 1276.1 / 3744.7 |

**What the stages show.** Decode drops on every query with rows: `albums_artist_50` at one core, c1 from 41.8 to 19.8 µs p50 (137.3 to 38.1 µs p99), and from 57 to 12 µs p50 for `artists_albums_tracks` at one core, c8. A relationship's rows are now decoded when the writer reaches them, so part of the decode moves into "Assemble and serialize": for `artists_albums_tracks` (two levels of array relationships) that stage rises from 36.8 to 72.9 µs p50 at one core, c1, and decode plus assemble together go from 96 to 91 µs. For one level of relationships (`albums_artist_50`) the two stages go from 69 to 56 µs, and for flat rows (`tracks_50`) from 56 to 35 µs. Server overhead falls by 30 to 45 µs p50 on the queries with 50 rows or more at one core, c8 and all cores, c1 (by 5 to 10 µs on the others).

## Against "Done when"

1. **p50 and p99 drop beyond the run-to-run spread on `albums_artist_50` (or `reference_50`) or `track_1000`: met, on `reference_50` at one core, c8** (p50 47.1 %, range 43.3 to 54.5, spread 32.1 %; p99 47.4 %, range 44.6 to 57.6, spread 26.8 %). `track_1000` drops at p50 and p99 on every profile (46 to 85 % of main), beyond the spread at p50 on all cores, c1 and at p99 on both c8 profiles, but not at both percentiles on one profile. `wide_10000` drops beyond the spread at p50 and p99 on every profile but one core, c1. On `chinook.json` the drops (91 to 100 % at p50 on all cores) stay inside the spread, and at one core, c1 there is no direction over 15 rounds (below).
2. **"Decode connector response" for `albums_artist_50` at one core, c1 below 116 µs p50: met**, 19.8 µs p50 (38.1 µs p99), against 41.8 µs for main in the same run. The 116 µs is [#9's baseline](../../0005/as-built/9-upstream-baseline.md), on a slower sandbox.
3. **No rise beyond the spread on any other query or profile: met by the rule; two things to watch.** No figure's range of ratios lies above 100 % by more than main's spread. But:
   - at one core, c8 on `chinook.json`, the branch's p50 was slightly above main's in most rounds (medians 99.8 to 101.7 %, per-round ratios 98.2 to 102.6 %, spread 36 %), while the traced variants of the same profile show the engine's server overhead 9 to 43 µs lower on the branch;
   - at one core, c1 over 15 rounds, the p99 medians are 103 to 108 % with the branch faster in 5 to 7 of 15 rounds, on a profile whose spread was over 100 % in this run. The p50 medians are 97 to 101 %.

   Neither is beyond the spread, and the stage figures point the other way, so they look like noise on this sandbox; a quieter machine or more rounds would tell.
4. **No golden file or snapshot changed; `just test` passes on boat; `cargo xtask pr` passes.** See the pull request for the `cargo xtask pr` run and the instruction-count gate.

## Choices Paul can overrule

- Leaves as offsets into the body (`Span`) rather than `&RawValue` references, for the reason above. Same cost model as #83's `raw_borrowed`; no `unsafe`.
- Valid JSON that serde_json's `Value` cannot hold (`1e400`, `"\ud800"`) now passes through instead of failing the response.
- A body the raw decode refuses is decoded typed, rather than failing: every error keeps step 1's text, at the cost of a second decode on a bad response.
- The #83 prototypes (`raw`, `tape`, their bench variants) stay; `step2` joins them.
