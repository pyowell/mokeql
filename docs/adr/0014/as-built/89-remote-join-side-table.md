# As built: remote-join results handed to the writer as a side table

Under [ADR 0014: serialize straight from RowSet](../../0014-serialize-straight-from-rowset.md), ticket [#89](https://github.com/pyowell/mokeql/issues/89): the remote-join half of step 2. It builds on [#88's raw rows](88-raw-leaf-passthrough.md) and on [#80's concurrent sibling joins](../../0005/as-built/80-parallel-sibling-remote-joins.md), and is measured on #80's workload, `remote_joins.json`.

The results are in [`89-remote-joins.json`](89-remote-joins.json) and [`89-chinook.json`](89-chinook.json): the harness's reports, written once without whitespace (`jq -c`), with the sandbox's build paths replaced by `<main tree>` and `<branch tree>`.

## What was built

**The side table** (`crates/rowset-writer/src/joins.rs`, MokeQL's own). A `RawResponse` now carries `Joins`, a tree that mirrors the join locations. At a remote relationship's column it holds a `RemoteRows`: the right-hand response, still with raw leaves and with the joins of its own sub-tree in its own `Joins`, and an index from key to `RowSet`. A key is the values of the left-hand join columns, in the variable set's order (`BTreeMap` by variable name). A missing column counts as null. Below a local relationship or a nested field, the tree has a level for that column.

**The join** (`execute/src/execute/remote_joins/join.rs`, `record_remote_rows`). For a left-hand response of rows (`ProcessResponseAs::Array` or `Object`), the join no longer touches the left-hand rows. It records the right-hand response in the left-hand response's `Joins` at the join's location, keyed by variable set. The right-hand rows are not parsed (`into_rowsets` is gone from this path). Nothing is written into the left-hand rows, at the top or below it, so the `to_value` at upstream's line 183 and the `from_value` / `to_value` round trips of lines 228 to 277 no longer run for rows.

- The variable sets now travel as a `Vec` fixed once before the request is built, so the order the keys are paired with the right-hand `RowSet`s does not rest on a `HashSet` being iterated in the same order twice.
- Upstream's join failed with "expected row; encountered null" when it met a local relationship whose rows were null on its way to rows to join into, once it had rows to join. `collect` now notes that case (`null_rows_on_path`), and the join returns the same error at the same point in sibling order.
- **A command's value** (`ProcessResponseAs::CommandResponse`) keeps upstream's path: the right-hand rows are parsed (with their own sub-tree's joins put in) and written into the row's `__value`. That path used to be chosen per row, by finding a `__value` column; it is now chosen by the response type.

**The writer** (`crates/rowset-writer/src/write_response.rs`). `write_object` takes the side table's level for its rows. Where the shape reaches a column that has a join:

| Written from the side table, raw | Put together as upstream's join wrote it, then step 1's code |
|---|---|
| A remote relationship (`FieldSource::Relationship`): the row's join columns are parsed, looked up, and the right-hand rows written from the right-hand body with their own joins; a key with no `RowSet` is null | A remote relationship to a command, and any other source on a remote join's column |
| A local relationship with joins below: its leaf is decoded into raw rows (as #88 does for any relationship), written with the table's level for it | A nested field with joins below, or a local relationship whose leaf the raw decode refuses |

A joined column an earlier field already read is missing, as when the join wrote it into the row. Rows with no joins skip the lookup altogether (`Joins::is_empty`).

**The old form** (`RawResponse::into_rowsets`). JSON:API, a mutation's typed response, a command's value and the GraphQL frontend's differential check need the rows as upstream's join left them. `into_rowsets` puts each right-hand `RowSet` into the left-hand rows as a value, below local relationships and nested fields by parsing the column and writing it back, as upstream did. Each `RemoteRows` builds those values once and copies them per row. `RawResponse::into_parts`, which only remote predicates use, drops the side table; a predicate reads only its comparison columns.

## What changes in the output

A remote relationship's columns now pass through as the connector wrote them, like every other column since #88. Before, the right-hand rows were parsed into `Value`s and written again, so `1.00` became `1.0` and `"AC\/DC"` became `"AC/DC"`. The JSON is the same; the bytes can differ for a connector that does not write JSON as serde_json does. ndc-postgres and the custom connector do, so no golden file or snapshot changed. The same goes for the rows of a local relationship with a remote join below it.

## Tests

- `crates/rowset-writer/tests/joins.rs` (new, offline): `nested` (Track to Album, then Album to Artist), `two_siblings`, `three_siblings` and mixes of them, an array relationship, a join below a local relationship and below a nested object, a remote relationship to a command, a key with no rows, a joined column read twice, and pass-through. Each is written through the side table and through today's path (#88's join: the right-hand rows parsed and each left-hand row given its `RowSet` as a value), and the bytes must be equal; `into_rowsets` must equal today's typed rows, and step 1's writer on them must give the same bytes again.
- `execute`'s remote-join tests: the sibling test of #80 passes unchanged (it compares the typed rows). Two new ones: a join below a local relationship, and the "expected row; encountered null" error.
- The differential check of #82 (`process_response/value_tree.rs`) compares every engine test's response with upstream's `process_response` on `into_rowsets`, so every remote-relationship test of `crates/engine/tests/relationship.rs` checks the side table against upstream's join.

`just test` on boat: 895 passed, 6 skipped, and the doctests. No golden file or snapshot changed.

**Changed test expectations:** none.

## Benchmarks

### The commands

One hand-made boat `large` sandbox (8 cores, Linux x86_64), Dec 8, 2026. `main` was built at this branch's merge base, `72dd44dbf`, in its own tree on the same sandbox (`cargo build --release --locked --bin mokeql`); the branch was this ticket's tree. The reports' `stamp.engine_commit` is a commit made on the sandbox, not a commit of this repository.

```sh
cargo xtask bench crates/latency-harness/workloads/remote_joins.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release \
  --variant main-stages=<main tree>/target/release --variant branch-stages=target/release \
  --stages main-stages --stages branch-stages --stages-one-in 10
cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release
```

`remote_joins.json` ran from 07:55 to 08:30 UTC, `chinook.json` from 08:30 to 08:47 UTC. **0 errors** in both. The branch was measured before three review fixes that touch only the old-form conversion, the fallbacks and the key order (the `Vec` of variable sets above); the path the workload takes is the same.

How to read the tables, as in [#82's note](82-graphql-output-shapes.md): "Branch / main" is the median of the per-round ratios, with their range in brackets. "Main's spread" is main's run-to-run spread for that figure, (largest − smallest) / smallest. "beyond" marks a figure whose whole range of per-round ratios lies further from 100 % than main's spread allows. Latencies are medians across rounds.

### `remote_joins.json`, end to end

| Profile | Query | p50 main → branch (µs) | Branch / main | Main's spread | p99 main → branch (µs) | Branch / main | Main's spread |
|---|---|---|---|---|---|---|---|
| all-cores-c1 | nested | 5264.3 → 5015.6 | 94.8% (92.1–100.8) | 6.5% | 6614.2 → 6515.7 | 98.5% (92.9–107.8) | 4.7% |
| all-cores-c1 | one_remote | 3306 → 3168.3 | 95.2% (91.6–103.9) | 8% | 4251.7 → 4359.6 | 102.9% (91–107.4) | 7.2% |
| all-cores-c1 | three_siblings | 4199.5 → 3922.3 | 93% (89.1–98.6) | 5.6% | 5435.3 → 5280.7 | 97.6% (89.2–101.5) | 8.9% |
| all-cores-c1 | two_siblings | 3786.2 → 3525.9 | 93.7% (90.1–101) | 6.4% | 4995.5 → 4771.4 | 94.2% (92.8–105.7) | 5.6% |
| all-cores-c8 | nested | 7558.8 → 7308.8 | 94.9% (93.9–105.5) | 23.5% | 12041 → 12082.4 | 95.4% (91.6–111.5) | 23.7% |
| all-cores-c8 | one_remote | 4953.5 → 4858.3 | 95.2% (94.7–106.8) | 23.2% | 8529.5 → 8549.8 | 98.6% (93.3–109.1) | 16.2% |
| all-cores-c8 | three_siblings | 6237.7 → 5938.7 | 94.2% (92.3–105) | 24.7% | 10324 → 9966.2 | 93.7% (90–110.2) | 23.6% |
| all-cores-c8 | two_siblings | 5629.4 → 5429 | 95.2% (93–106.1) | 24.6% | 9412 → 9265.2 | 96.8% (90.5–109.1) | 20.9% |
| one-core-c1 | nested | 5367.5 → 5207 | 95.7% (86.7–101.8) | 52.5% | 9424 → 10156.7 | 120.9% (77.4–159) | 78.2% |
| one-core-c1 | one_remote | 3520.3 → 3399.7 | 94.9% (84.5–104.5) | 49.4% | 6224.4 → 6722.8 | 120% (69–164.5) | 90.2% |
| one-core-c1 | three_siblings | 4332 → 4121.2 | 92.9% (83.7–99.1) | 39% | 8194.1 → 7949.1 | 122.2% (76.6–130.1) | 69% |
| one-core-c1 | two_siblings | 3874.3 → 3676.2 | 94.4% (85.7–102) | 38.9% | 7150.3 → 7221.5 | 123.3% (64.9–143.9) | 98.1% |
| one-core-c8 | nested | 8994.1 → 7957.9 | 88.5% (85.4–119.1) | 77.1% | 13474.8 → 12438.5 | 88.1% (84.8–147.2) | 221% |
| one-core-c8 | one_remote | 6048.7 → 5262.1 | 87% (85.5–119) | 77.6% | 9784.1 → 8765.8 | 87.3% (79.3–149.9) | 243.9% |
| one-core-c8 | three_siblings | 7490.3 → 6416.2 | 85.1% (85–117) | 76.1% | 11517.6 → 10526.9 | 86.1% (80.1–148.8) | 232.8% |
| one-core-c8 | two_siblings | 6930.8 → 5967.4 | 86.1% (83.1–117) | 78.1% | 10682.7 → 9614.5 | 86.6% (78.5–147.6) | 231.2% |

### `remote_joins.json`, stages

Traced variants, one request in 10, measured as in [#9's note](../../0005/as-built/9-upstream-baseline.md#how-stages-are-measured). Each cell is main p50 / p99 → branch p50 / p99 in µs, the median across the 5 rounds. "Remote joins" includes the right-hand connector round trips.

| Profile | Query | Remote joins | Assemble and serialize | Server total | End to end (traced) |
|---|---|---|---|---|---|
| all-cores-c1 | nested | 3149.1 / 3908.3 → 3080.4 / 4026.6 | 92.3 / 168.8 → 101.3 / 153.8 | 5278.9 / 6788.1 → 5056 / 6293.6 | 5655.1 / 7205 → 5461.1 / 6773.5 |
| all-cores-c1 | one_remote | 1286.3 / 1727.6 → 1335.6 / 1783.4 | 68.1 / 115.3 → 74.7 / 129.7 | 3177.7 / 4240 → 3244.4 / 4026.8 | 3554.9 / 4657.1 → 3636.8 / 4445.9 |
| all-cores-c1 | three_siblings | 4396.5 / 5875.1 → 4357.5 / 5972.7 | 119.8 / 198.4 → 121 / 205.1 | 4068.8 / 5212.9 → 3791.9 / 4850.9 | 4483.3 / 5853.1 → 4205.4 / 5292.3 |
| all-cores-c1 | two_siblings | 2806.9 / 3867.2 → 2801.6 / 3949.3 | 91.6 / 158.4 → 94.7 / 170.6 | 3666.5 / 4748.1 → 3603.2 / 4925.2 | 4084.1 / 5200.6 → 3979.2 / 5407.3 |
| all-cores-c8 | nested | 4831.8 / 8753.4 → 4408.6 / 7995.8 | 76.3 / 421.3 → 76.2 / 277.3 | 7996.7 / 12913.5 → 6979.1 / 11076.2 | 8562.8 / 14243.1 → 7654.8 / 12248.3 |
| all-cores-c8 | one_remote | 2141.4 / 4936.9 → 1939.5 / 4339.5 | 56.7 / 286.5 → 57.8 / 370.2 | 4958.5 / 8446.7 → 4417.4 / 8034.7 | 5636 / 9741 → 5040.8 / 9245.9 |
| all-cores-c8 | three_siblings | 7396.6 / 13389.1 → 6729.5 / 13002.6 | 103.1 / 618.1 → 90.6 / 400.9 | 6382.3 / 10476 → 5531.4 / 9586.2 | 6992.3 / 11570.2 → 6211.1 / 10555.1 |
| all-cores-c8 | two_siblings | 4674.5 / 8966.8 → 4188.7 / 8042.1 | 78 / 414.8 → 73.7 / 364.7 | 5776.3 / 9851.3 → 4944.7 / 9402.9 | 6433.5 / 10845.8 → 5578 / 10825.4 |
| one-core-c1 | nested | 3155 / 6249.9 → 3326.8 / 5683.3 | 98 / 177.2 → 109.8 / 173.5 | 5400.3 / 10948.3 → 5390.1 / 8237.3 | 5860.8 / 11467.9 → 5806.7 / 8945.7 |
| one-core-c1 | one_remote | 1382.5 / 2826.9 → 1443.8 / 2795.1 | 74.7 / 180.9 → 84.5 / 132.9 | 3512.1 / 6499.9 → 3534.5 / 6389.6 | 3928.6 / 7126.1 → 3975.2 / 6970.9 |
| one-core-c1 | three_siblings | 4660.9 / 8395.1 → 4792.7 / 8361.4 | 117 / 198.6 → 124.2 / 191.7 | 4229.7 / 7554.2 → 4088.6 / 6200.7 | 4674.2 / 8347.3 → 4544 / 6924.3 |
| one-core-c1 | two_siblings | 2980.7 / 5343.1 → 3116.1 / 4903.6 | 93.3 / 181.8 → 99.4 / 162 | 3808.6 / 6673.4 → 3862.7 / 6203.3 | 4251.9 / 7183.3 → 4238.7 / 6605.4 |
| one-core-c8 | nested | 5159.1 / 9332.4 → 4886.4 / 9507 | 59.7 / 123.9 → 71.5 / 117.1 | 8020.2 / 13660.4 → 7514.2 / 12935.9 | 9298.1 / 15928.4 → 8502.4 / 15001.1 |
| one-core-c8 | one_remote | 2323.2 / 5827.4 → 2136.2 / 5387.6 | 44.1 / 88 → 51.9 / 104.6 | 5054.5 / 11294.4 → 4724.3 / 9295.2 | 6211.6 / 13441 → 5677.2 / 11502.8 |
| one-core-c8 | three_siblings | 8524.4 / 17443.7 → 7729.7 / 17369.5 | 78.3 / 141.7 → 84.4 / 142.5 | 6502.2 / 11333.9 → 5874.5 / 10901.4 | 7782.8 / 13975.9 → 6914.4 / 13054.9 |
| one-core-c8 | two_siblings | 5123.2 / 11643.8 → 4919.5 / 10540.5 | 60.7 / 119.2 → 67.9 / 120.4 | 5924.3 / 10767.9 → 5436 / 10470.1 | 7142.5 / 13068.9 → 6438.4 / 13268.8 |

### `chinook.json`, end to end

| Profile | Query | p50 main → branch (µs) | Branch / main | Main's spread | p99 main → branch (µs) | Branch / main | Main's spread |
|---|---|---|---|---|---|---|---|
| all-cores-c1 | album_by_id | 1580.9 → 1651.7 | 103% (97.7–109.1) | 12.8% | 2532.9 → 2705.1 | 110% (61.9–176.6) | 73% |
| all-cores-c1 | albums_artist_50 | 2941.4 → 3122.6 | 101.7% (99–109.2) | 8.4% | 4314.9 → 4357.6 | 101% (64.2–191.5) | 63.4% |
| all-cores-c1 | artists_albums_tracks | 2721.3 → 2886 | 102.1% (99.3–110.5) | 8.2% | 4005.7 → 4211.5 | 107.1% (65.6–207.4) | 55.2% |
| all-cores-c1 | tracks_50 | 1771.1 → 1855.6 | 103.5% (97.8–109.1) | 12.1% | 2879 → 2921 | 106.2% (65.8–179) | 60.8% |
| all-cores-c1 | tracks_by_album | 1856.5 → 1932 | 102.9% (97.4–110.1) | 14.7% | 2910.9 → 3025.8 | 105.6% (63.9–200.1) | 65.3% |
| all-cores-c8 | album_by_id | 2371.9 → 2404.2 | 101.2% (94.4–106.8) | 21.7% | 4919.9 → 5256.5 | 100.5% (96.3–114.1) | 48.2% |
| all-cores-c8 | albums_artist_50 | 3609.9 → 3662.2 | 101.5% (96.1–105.5) | 16.5% | 6582.8 → 7084 | 99.6% (96.8–114) | 47.7% |
| all-cores-c8 | artists_albums_tracks | 3456.8 → 3501.7 | 101.6% (95–106.6) | 18.7% | 6349 → 6969.8 | 99.5% (95.5–115) | 55.3% |
| all-cores-c8 | tracks_50 | 2542.1 → 2567.4 | 101% (95.3–106.4) | 20.4% | 5083.9 → 5724.1 | 99.3% (94.2–120.2) | 48.3% |
| all-cores-c8 | tracks_by_album | 2500.8 → 2539.4 | 101.1% (95.9–107) | 20.1% | 4960.7 → 5411.8 | 102.7% (93.6–115.4) | 55.1% |
| one-core-c1 | album_by_id | 1634.5 → 1535 | 105.9% (83.5–113.7) | 47.8% | 3183 → 2485.7 | 97.5% (71.4–188.6) | 131.2% |
| one-core-c1 | albums_artist_50 | 2964.5 → 2888.1 | 102.3% (88.7–111.1) | 75.1% | 4719.7 → 4094.1 | 100.2% (86.2–193.4) | 112.1% |
| one-core-c1 | artists_albums_tracks | 2834.7 → 2716.3 | 103.9% (86.8–110.8) | 48.5% | 4506 → 4085.1 | 101% (87.8–218.1) | 89.3% |
| one-core-c1 | tracks_50 | 1820 → 1720.1 | 105.3% (85.8–112.1) | 33.9% | 3404.4 → 2755.7 | 98.6% (70.9–155.3) | 99.1% |
| one-core-c1 | tracks_by_album | 1883.3 → 1772.5 | 108.3% (82.5–113.8) | 47.9% | 3364.2 → 2812.8 | 96.8% (74.7–193.2) | 109.3% |
| one-core-c8 | album_by_id | 2891 → 2954.5 | 102.2% (96.6–105.6) | 18.9% | 5607.3 → 5886.5 | 100.4% (78.7–110.2) | 64.3% |
| one-core-c8 | albums_artist_50 | 4097.8 → 4163.5 | 101.4% (97.1–104.2) | 16.5% | 7478.8 → 7487.6 | 96.8% (80.4–114.6) | 52.6% |
| one-core-c8 | artists_albums_tracks | 3905 → 3973.9 | 101.8% (97.1–104.4) | 17.1% | 7115.1 → 7271.6 | 97.9% (77.6–113.4) | 61.4% |
| one-core-c8 | tracks_50 | 3055.4 → 3122.5 | 102.2% (95.6–104.8) | 20.7% | 5931.8 → 6234.9 | 97.8% (80.3–114.4) | 50.8% |
| one-core-c8 | tracks_by_album | 3043.2 → 3098.6 | 101.8% (95.7–105.6) | 22% | 6017.3 → 6051.9 | 98.5% (82.5–110.4) | 50.6% |

## Against "Done when"

1. **p50 and p99 drop beyond the run-to-run spread on the nested and sibling queries: not met on this run.** The direction is down everywhere at p50: the branch's median p50 is 85 to 96 % of main's on `nested`, `two_siblings` and `three_siblings` in every profile, with the largest drop at one core, c8 (85 to 89 %). But main's run-to-run spread on this sandbox was 6 to 25 % on all cores and 39 to 78 % on one core, and no figure's whole range of per-round ratios lies outside it. At all cores, c1, where the spread was smallest (5.6 to 6.5 %), `three_siblings` was faster in all 5 rounds at p50 (89.1 to 98.6 %) and the other two queries in 4 of 5. At p99 the medians are 86 to 98 % except at one core, c1, where they rose (120 to 123 %, ranges 65 to 164 %, main's spread 69 to 98 %).
2. **The remote-joins and "Assemble and serialize" stages lower in a `--stages` run: not met.** "Remote joins" includes the right-hand connector round trips (1.3 to 8.5 ms here) and moves with them: lower at c8 (by 200 to 800 µs p50), mixed at all cores, c1, and a little higher at one core, c1. "Assemble and serialize" did not drop. The right-hand rows' parse and `to_value` left the join, but the writer now decodes those rows and looks up each row's key, so 50 to 120 µs p50 stays 50 to 125 µs, within a few µs either way (one core, c1 `nested`: 98 → 110 µs; all cores, c8 `three_siblings`: 103 → 91 µs). Server total is lower in most cells (by 500 to 1,000 µs p50 at all cores, c8), but it includes the connector round trips too.
3. **No rise beyond the spread on `chinook.json` or `one_remote`: met.** `chinook.json` has no remote joins (the change there is one `is_empty` check per object); its medians are 101 to 108 % at p50 and 97 to 110 % at p99, every range inside main's spread (8 to 75 % at p50). `one_remote` behaves like the other remote-join queries (p50 87 to 95 %, nothing beyond the spread; p99 120 % at one core, c1 inside a 90 % spread).
4. **No golden file changes; `just test` and `cargo xtask pr` pass on boat: met.** See Tests above, and the pull request for the final `cargo xtask pr`.

So the end-to-end numbers lean the right way and the change does what the ADR's step 2 diff named (no `to_value` of right-hand rows into left-hand rows, no round trips below the top level, right-hand columns passed through), but this sandbox's noise is larger than the gain at 50 rows, and the stage the change was expected to lower did not move. A quieter machine, more rounds, or a workload with more right-hand rows per request would tell whether the p50 drop is real; that is Paul's call, not rerun here.

## Choices Paul can overrule

- The writer, not the join, computes a row's key from its join columns, so nothing is written into the left-hand rows. The key is the column values in the variable set's order; the variable type is left out because it is fixed for each join.
- A command's value still gets the right-hand rows written in, and the choice is made by the response type, not per row.
- A remote relationship to a command, and joins below a nested field, are written through the old form (parsed, then step 1's code), as rare paths.
