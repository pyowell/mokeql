# As built: sibling remote joins run concurrently, measured on a new remote-join workload (#80)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#80](https://github.com/pyowell/mokeql/issues/80). Spec: [03 Request pipeline](../../../spec/03-request-pipeline.md), stage 7. The harness is described in [ADR 0013](../../0013-latency-harness-is-our-own-rust-load-generator.md); the method follows [the upstream baseline (#9)](9-upstream-baseline.md).

Expected direction: **p50 and p99 down** for queries with two or more sibling remote relationships; **no change** for one remote relationship, for nested joins and for queries without remote joins.

Results, each the harness's report written once without whitespace (`jq -c`, same content):

- [`80-parallel-sibling-remote-joins.json`](80-parallel-sibling-remote-joins.json): the main run, four variants on `remote_joins.json`.
- [`80-parallel-sibling-remote-joins-controls.json`](80-parallel-sibling-remote-joins-controls.json): a second run with only the two control queries.
- [`80-parallel-sibling-remote-joins-chinook.json`](80-parallel-sibling-remote-joins-chinook.json): `chinook.json`, which has no remote joins.

## The change

`execute_join_locations` (`crates/execute/src/execute/remote_joins.rs`) collects the join nodes of one level from the left-hand rows, then used to run them in a `for` loop with an `.await` each: fetch the right-hand side, run the joins of its sub-tree, merge it into the left-hand rows, then the next node. Now:

1. Every sibling's fetch, with the joins of its own sub-tree, is a future of `fetch_join_node`. All of them run at once on the request's task (`futures::future::join_all`, as root fields already run).
2. Their results are then merged into the left-hand rows one by one, in the order the nodes were collected.

The nodes were all collected from the left-hand rows before any merge, as before, so no fetch depends on another's merge, and the merged rows are byte for byte the ones the loop produced. Errors keep their order too. A node's mapping, request build, fetch and sub-tree come before its merge, and the merge of node *n* before anything of node *n + 1*. So walking the results in order and stopping at the first error returns the same error as the loop did. What differs is out of the client's sight. When an earlier sibling fails, the later siblings' requests (and any pre-NDC-request plugins for them) are still sent, where the loop never sent them. The error also reaches the client only once the slowest sibling has answered, since `join_all` waits for all of them. Nested joins still recurse inside each sibling's future, so a sub-tree's own siblings also run at once. Chunked parallel fan-out of large foreach batches is not in this change (spec 03 stage 7, phase 3).

`Server-Timing` needs no change: a stage there is the time during which at least one of its spans was open (#7), so overlapping connector calls are counted once.

## Tests

**Offline** (`cargo xtask pr` runs them): `crates/execute/src/execute/remote_joins/tests.rs`, a MokeQL-only file. A stub NDC connector (axum on a free local port) answers `POST /query` with one row per variable set after a delay set per collection. It counts the requests in flight, and fails on request for chosen collections. The join tree is built by hand: three sibling remote joins `a` (200 ms, with a nested remote join `n`, 200 ms, on its rows), `b` (600 ms) and `c` (400 ms).

- `sibling_remote_joins_overlap_and_merge_as_one_after_another`: with all three in one tree, three requests are in flight at once, and the call takes at least 600 ms and less than 1,000 ms (near the slowest path, 600 ms, halfway to the 1,400 ms sum, which leaves room for a loaded runner). Running each sibling in a tree of its own, one after another, gives the old order: one request in flight at a time, at least 1,400 ms. Both give the same rows, which are also checked value by value, nested join included.
- `the_first_failing_sibling_in_order_gives_the_error`: `b` fails after 600 ms and `c` at once. The error is `b`'s, as when the siblings ran in order, and every sibling's request was sent.

On boat both passed (0.6 s and 2.0 s), and `cargo clippy -p execute --all-targets -- -D warnings` was clean.

**With the Docker services**: `just test -p engine -p execute` on the same sandbox: **341 passed, 0 failed**. That includes the 116 tests of `crates/engine/tests/relationship.rs`, the remote-relationship execution tests among them. No golden or snapshot file changed.

## The workload

`crates/latency-harness/workloads/remote_joins.json`: ndc-postgres (`postgres_connector_ndc_v01`, port 8080) on the Chinook data, registered as two data connectors. Those are the subgraphs `connector_1` and `connector_2` of the engine's fixture `common_metadata/two_postgres_connector_schema.json`, each with a link `db` to the same connector. Same stack, profiles, warm-up (5 s) and measured phase (20 s) as `chinook.json`; noAuth, role `admin`.

**The metadata**, `crates/latency-harness/workloads/remote_joins/metadata.json`, is MokeQL's own, generated with jq. It uses the flags of the Chinook fixture `chinook.json` uses. Every model has `admin` select permissions without a filter, every field is readable, and there are no boolean expressions (a remote join needs only the connector's equality operator).

| Subgraph | Models | Relationships (all object, all remote) |
|---|---|---|
| `connector_1` | `Tracks` (`TrackId`, `Name`, `AlbumId`, `GenreId`, `MediaTypeId`), `Artists` | `Track.Album`, `Track.Genre` and `Track.MediaType`, to `connector_2` |
| `connector_2` | `Albums` (`AlbumId`, `Title`, `ArtistId`), `Genres`, `MediaTypes` | `Album.Artist`, back to `connector_1` |

**Requests.** Each reads the first 50 tracks (`Track(limit: 50, order_by: {TrackId: Asc})`), then:

| Query | Remote joins | Connector calls |
|---|---|---|
| `one_remote` (the control) | `Album` | 2 |
| `two_siblings` | `Album`, `Genre` | 3 |
| `three_siblings` | `Album`, `Genre`, `MediaType` | 4 |
| `nested` | `Album`, then `Artist` under it | 3, one after another |

The 50 tracks share a few albums, genres and media types, so each right-hand request is one foreach query with a few variable sets. A request by hand for the first two tracks returned the right album, artist, genre and media type for each.

## How it was measured

### Variants

All four ran on one hand-made boat `large` sandbox (8 cores, Linux x86_64), one boat start, on Dec 7, 2026.

| Variant | Engine | Tracing |
|---|---|---|
| `main` | `main` at this branch's merge base, `238d3a2`. Built from `git archive` in a tree of its own: `cargo build --release --locked --bin mokeql`. | Nothing sampled |
| `branch` | This branch, built by `cargo xtask bench`. | Nothing sampled |
| `main-stages` | The same binary as `main`. | One request in 10 of each query traced |
| `branch-stages` | The same binary as `branch`. | One request in 10 of each query traced |

The `-stages` variants exist so that tracing's cost (0 to 15 % at c1 on #9's baseline) stays out of the `main` against `branch` comparison.

### The command

```sh
cargo xtask bench crates/latency-harness/workloads/remote_joins.json --repeat 5 -- \
  --variant main=<main tree>/target/release --variant branch=target/release \
  --variant main-stages=<main tree>/target/release --variant branch-stages=target/release \
  --stages main-stages --stages branch-stages --stages-one-in 10
```

It ran from 19:27 to 20:02 UTC: 80 runs, 2,151,517 measured requests, **0 errors**. All 101,663 traced requests arrived complete.

The report's `stamp.engine_commit` (`7ac2fbd`, dirty) is the throwaway commit the sandbox made of the pushed worktree. It is not a MokeQL commit: the branch's engine is `238d3a2` plus this ticket's change.

### Reading the numbers

Latencies are in µs. A round runs the variants back to back, in an order that rotates from round to round, so each round gives one `branch` / `main` ratio per query, percentile and profile, with the drift between rounds taken out. The tables give:

- **main** and **branch**: the median of the 5 runs;
- **spread**: (largest − smallest) / smallest across those runs;
- **ratio**: the median of the 5 within-round ratios, in percent, with the largest of them in brackets.

A change counts as beyond the noise here when every one of the 5 round ratios is on the same side of 100 % (bold in the tables). The run-to-run spreads are large (11 to 186 %), so few medians also move by more than the spread.

## Results: `main` against `branch`, untraced

| Query | Profile | p50 main / branch (spread) | p50 ratio | p99 main / branch (spread) | p99 ratio |
|---|---|---|---|---|---|
| `three_siblings` | one core, c1 | 1,305 / 1,225 (15 / 15 %) | 92.6 % (≤ 101.6) | 2,249 / 2,114 (31 / 43 %) | 85.4 % (≤ 109.5) |
| `three_siblings` | one core, c8 | 3,865 / 2,848 (51 / 20 %) | **66.4 %** (≤ 94.1) | 6,693 / 4,879 (53 / 25 %) | **66.7 %** (≤ 85.9) |
| `three_siblings` | all cores, c1 | 1,956 / 1,880 (27 / 17 %) | 98.1 % (≤ 107.3) | 4,651 / 3,685 (70 / 51 %) | 91.3 % (≤ 107.6) |
| `three_siblings` | all cores, c8 | 6,629 / 4,036 (105 / 60 %) | **73.5 %** (≤ 79.3) | 15,038 / 7,619 (161 / 93 %) | **72.4 %** (≤ 84.9) |
| `two_siblings` | one core, c1 | 1,013 / 1,002 (11 / 16 %) | 98.4 % (≤ 105.7) | 1,719 / 1,741 (29 / 51 %) | 93.8 % (≤ 125.9) |
| `two_siblings` | one core, c8 | 2,961 / 2,606 (50 / 21 %) | 79.8 % (≤ 112) | 5,241 / 4,589 (48 / 27 %) | 79.8 % (≤ 100.9) |
| `two_siblings` | all cores, c1 | 1,533 / 1,530 (26 / 19 %) | 102.9 % (≤ 112.4) | 3,766 / 3,155 (82 / 62 %) | 94.2 % (≤ 117.3) |
| `two_siblings` | all cores, c8 | 5,009 / 3,616 (105 / 60 %) | **86.9 %** (≤ 93.3) | 11,640 / 6,903 (164 / 88 %) | **86.4 %** (≤ 99.5) |
| `one_remote` | one core, c1 | 773 / 854 (13 / 16 %) | **111.6 %** (≥ 104.5) | 1,324 / 1,511 (29 / 44 %) | 107.2 % (99.1 to 141.8) |
| `one_remote` | one core, c8 | 2,089 / 2,279 (49 / 20 %) | 97.5 % (96.7 to 136.5) | 4,059 / 4,160 (53 / 28 %) | 93.2 % (88 to 123.8) |
| `one_remote` | all cores, c1 | 1,145 / 1,248 (23 / 21 %) | 112.3 % (94.8 to 126.7) | 2,731 / 2,630 (66 / 70 %) | 109 % (73.9 to 127.5) |
| `one_remote` | all cores, c8 | 3,477 / 3,200 (104 / 60 %) | 110.4 % (92 to 119.5) | 8,446 / 6,289 (186 / 103 %) | 105.6 % (72.2 to 125.7) |
| `nested` | one core, c1 | 1,218 / 1,367 (27 / 24 %) | **116.8 %** (≥ 109.6) | 1,897 / 2,197 (33 / 35 %) | **114.1 %** (≥ 108.9) |
| `nested` | one core, c8 | 3,182 / 3,457 (48 / 19 %) | 98.7 % (97 to 137.1) | 5,574 / 5,722 (53 / 27 %) | 92.9 % (90.4 to 120.4) |
| `nested` | all cores, c1 | 1,739 / 2,026 (22 / 19 %) | 119.3 % (99.8 to 131.3) | 4,069 / 3,912 (64 / 59 %) | 118.1 % (74.6 to 132.3) |
| `nested` | all cores, c8 | 5,229 / 4,780 (99 / 59 %) | 110.4 % (91.4 to 118.5) | 11,884 / 8,868 (154 / 94 %) | 109.8 % (70.7 to 122.1) |

Throughput, all four queries together (median req/s, `main` / `branch`): one core c1 847 / 842, one core c8 2,486 / 2,700, all cores c1 513 / 538, all cores c8 1,423 / 1,921.

## Results: `main-stages` against `branch-stages`

The same comparison between the traced twins, over all their requests:

| Query | Profile | p50 ratio | p99 ratio |
|---|---|---|---|
| `three_siblings` | one core, c1 | **85.9 %** (≤ 97.5) | **80.5 %** (≤ 98.1) |
| `three_siblings` | one core, c8 | **71.2 %** (≤ 78.2) | **84.9 %** (≤ 88.2) |
| `three_siblings` | all cores, c1 | 89.6 % (≤ 116.4) | **84 %** (≤ 94.3) |
| `three_siblings` | all cores, c8 | **68.5 %** (≤ 93.9) | 74.1 % (≤ 127.4) |
| `two_siblings` | one core, c1 | 89.4 % (≤ 109.1) | 84.2 % (≤ 105.9) |
| `two_siblings` | one core, c8 | **85 %** (≤ 93.8) | 98.7 % (≤ 102.9) |
| `two_siblings` | all cores, c1 | 93.3 % (≤ 123.6) | 102 % (≤ 112.6) |
| `two_siblings` | all cores, c8 | 80.5 % (≤ 111.9) | 85 % (≤ 141.1) |
| `one_remote` | one core, c1 | 102.3 % (97.8 to 124) | 109.5 % (84.9 to 139.8) |
| `one_remote` | one core, c8 | **104.8 %** (103.6 to 116.1) | 106.8 % (94.9 to 118) |
| `one_remote` | all cores, c1 | 101.9 % (96.7 to 138.4) | 119.7 % (91.6 to 137.4) |
| `one_remote` | all cores, c8 | 102.1 % (89.1 to 138.7) | 105.5 % (93.2 to 170.8) |
| `nested` | one core, c1 | **107.8 %** (104.7 to 127.8) | 103.6 % (94.6 to 137.9) |
| `nested` | one core, c8 | **105.1 %** (104.5 to 115.7) | 111.2 % (96 to 119.6) |
| `nested` | all cores, c1 | **109.1 %** (101.2 to 144.2) | 117.6 % (91.2 to 130.1) |
| `nested` | all cores, c8 | 101 % (88.7 to 138.9) | 103.7 % (92.3 to 172.3) |

### Stages of the traced requests

Each cell is p50 `main-stages` / `branch-stages` in µs, the median across the 5 runs, as measured in [#9's note](9-upstream-baseline.md#how-stages-are-measured). "Server" is the `/graphql` root span.

| Query | Profile | Connector round trip | Remote joins | Server | End to end |
|---|---|---|---|---|---|
| `one_remote` | one core, c1 | 704 / 702 | 386 / 368 | 919 / 923 | 1,039 / 1,045 |
| `two_siblings` | one core, c1 | 1,063 / 1,207 | 675 / 820 | 1,335 / 1,107 | 1,438 / 1,220 |
| `three_siblings` | one core, c1 | 1,344 / 1,754 | 982 / 1,388 | 1,713 / 1,261 | 1,839 / 1,382 |
| `nested` | one core, c1 | 1,214 / 1,268 | 865 / 899 | 1,482 / 1,532 | 1,612 / 1,662 |
| `one_remote` | all cores, c8 | 2,211 / 2,464 | 1,129 / 1,231 | 2,775 / 2,998 | 3,214 / 3,457 |
| `two_siblings` | all cores, c8 | 3,345 / 3,808 | 2,255 / 2,604 | 4,165 / 3,381 | 4,546 / 3,804 |
| `three_siblings` | all cores, c8 | 4,536 / 5,432 | 3,382 / 4,188 | 5,636 / 3,832 | 6,089 / 4,290 |
| `nested` | all cores, c8 | 3,621 / 3,974 | 2,527 / 2,775 | 4,368 / 4,694 | 4,725 / 5,099 |

**How to read the remote-joins stage now.** A stage's time is the sum of its spans in one trace (`crates/latency-harness/src/stages.rs`). The remote-joins stage sums the `execute_remote_join_query` spans, one per sibling, and the connector round trip sums every `send_request` and `read_response_body`. With siblings running at once, these sums are **work, not wall-clock time**: they no longer fit inside the request, and they *rise* with the change (three siblings at one core, c1: 982 to 1,388 µs), because each call now waits for the others on the engine's core and on the connector. The saving shows only in the stages that are wall-clock time: "Server" (the root span, 1,713 to 1,261 µs) and end to end (1,839 to 1,382 µs). The harness's "engine overhead" (end to end − connector round trip) comes out as 0 for the sibling queries on `branch-stages`, because the summed round trip now exceeds end to end. It means nothing for those queries; read engine overhead only for `one_remote` and `nested`, whose joins still run one after another. Reading the remote-joins wall time would need the union of the spans' intervals, as `Server-Timing` computes it. The harness does not compute that yet.

## The control queries on their own

In the main run, `one_remote` and `nested` came out slower in every round in several cells (bold above):

- untraced, one core, c1: `one_remote` p50 +4.5 to +19.8 %; `nested` p50 +9.6 to +24.5 % and p99 +8.9 to +44 %;
- traced: `one_remote` p50 at one core, c8 (+3.6 to +16 %), and `nested` p50 at one core c1, one core c8 and all cores c1 (+1 to +44 %).

The stages of the traced `one_remote` requests at one core, c1 show no difference (server 919 / 923 µs, end to end 1,039 / 1,045 µs). For a single join node the code adds one `join_all` over one future, well under a microsecond.

So the run was repeated with a workload of only those two queries (`remote_joins_controls`: `remote_joins.json` without the sibling queries, made on the sandbox and not committed). `main` against `branch`, 5 rounds, from 20:14 to 20:31 UTC, 973,441 requests, 0 errors. That run was much noisier than the first: run-to-run p50 spreads of 13 to 313 %, with nothing else running on the sandbox. Its within-round ratios fall on both sides of 100 % in every profile:

| Query | One core, c1 | One core, c8 | All cores, c1 | All cores, c8 |
|---|---|---|---|---|
| `one_remote` p50 | 58.9 to 110.9 % | 89.1 to 124.8 % | 61.5 to 144.6 % | 70.8 to 128 % |
| `nested` p50 | 59.8 to 110.2 % | 90.2 to 124 % | 62.2 to 139.7 % | 70.9 to 126.3 % |

So, run alone, the controls show no consistent rise. But neither run proves the change is neutral for them.

**Not explained yet.** One explanation fits both runs, though neither proves it. In the mixed run, the sibling queries' concurrent calls keep several connections to ndc-postgres busy (and through it, several Postgres backends), where `main` mostly uses one. That could slow the next request of any query, controls included. A quieter sandbox and more rounds, or a mixed run with the controls and siblings separated by connector, would tell.

## `chinook.json`

`chinook.json` has no remote joins. For it, the change is a `join_all` over no futures where the loop had nothing to iterate, so its run is in effect an A/A comparison: it shows the sandbox's noise floor. `main` against `branch`, 5 rounds, from 20:31 to 20:48 UTC, 40 runs, 1,594,521 requests, **0 errors**.

The p50 within-round ratios, per profile, over all five queries:

| Profile | Median ratio, by query | Range of the round ratios | Run-to-run p50 spread |
|---|---|---|---|
| one core, c1 | 104.1 to 107.8 % | 97.5 to 189 % | 36 to 69 % |
| one core, c8 | 99.8 to 100.5 % | 76.7 to 120.5 % | 21 to 59 % |
| all cores, c1 | 106 to 108.8 % | 96.4 to 218.8 % | 136 to 517 % |
| all cores, c8 | 91.5 to 94.1 % | 63.7 to 192.3 % | 103 to 186 % |

At p99, the median ratios run from 93.8 to 125.3 %. So on this sandbox, at this hour, a change that does nothing moved the median ratio by up to 9 % at p50 and 25 % at p99, with single rounds off by a factor of two. No query rose beyond the spread.

## Against "Done when"

**Two and three siblings, p50 and p99 down beyond the spread on every profile: not met on every profile.**

| Query | Where every round is lower | Size of the drop |
|---|---|---|
| `three_siblings` | Both c8 profiles, p50 and p99 | To 66 to 74 % of `main` |
| `three_siblings` | Traced at one core, c1 (p50 and p99) and all cores, c1 (p99) | 14 to 20 % |
| `two_siblings` | All cores, c8 (p50 87 %, p99 86 %); traced at one core, c8 (p50 85 %) | 13 to 15 % |

Everywhere else the median ratios lie between 80 and 103 %, with some rounds above 100 %. At c1 the engine has one request at a time, so the siblings' calls overlap only their network and connector time. The per-sibling engine work (building the foreach request, decoding, joining) still runs one after another, and at one core it also shares the core with the other siblings' I/O.

**No rise for the control, the nested query and `chinook.json`: not met as measured.**

- `chinook.json` shows no rise. Its A/A-like run moved median ratios by up to 9 % at p50 and 25 % at p99.
- The control and `nested` rose in every round in some cells of the main run: by 12 to 17 % at c1 untraced (above that 9 % noise floor), and by 5 to 9 % traced. Run alone, they showed no consistent direction. Whether the rise is real, and where it comes from, is open (above).

**No golden file changes; `just test` and `cargo xtask pr` pass on boat**: no golden file changed, and `just test -p engine -p execute` passed (see Tests). `cargo xtask pr` is recorded in the pull request.

## Limits

- One sandbox, 5 rounds. Its noise changed within an hour, from spreads of 11 to 186 % in the main run to 13 to 313 % in the controls-only run, so the c1 profiles cannot resolve a few percent either way. More rounds, or a quieter sandbox, would settle the controls.
- The workload's right-hand sides are small (a few variable sets each), on one connector registered twice. Remote joins to a slower connector, or to a second machine, would gain more from the overlap; joins whose right-hand side is mostly engine CPU would gain less.
- The remote-joins stage figure is summed work, not wall time (above).
