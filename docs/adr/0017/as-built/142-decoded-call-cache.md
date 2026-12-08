# As built: the decoded-call cache and the MCP layer's own time

Under [ADR 0017: latency budgets and system targets revised against the upstream baseline](../../0017-revised-latency-budgets.md), row "MCP layer, its own time" (20 / 60 µs). Ticket [#142](https://github.com/pyowell/mokeql/issues/142). The design is [ADR 0021: a tier 1 decoded-call cache for MCP tool calls](../../0021-decoded-call-cache-for-mcp-tool-calls.md). The report is [`142-mcp-twins.json`](142-mcp-twins.json) (each run's per-request tables dropped; the medians and ranges across runs are kept).

## Verdict

| "Done when" | Result |
|---|---|
| Own time of `albums_artist_50_mcp` ≤ 20 / 60 µs on `one-core-c1`, median of 5 rounds | **Not shown.** Measured 50.6 / 89.5 µs, against 57.9 / 142.8 for main in the same rounds. This run's `one-core-c1` profile was disturbed: its p50 spread between runs was 239 to 406 %, and main's own time is 64 % above #104's for the same code. See "One core, concurrency 1". Paul's decision: the ticket's code is accepted on the `c8` result and the stable instruction counts, and `one-core-c1` is checked again in the next on-demand `perf-full` run. |
| The same at `one-core-c8` (not in "Done when"; #104's other figure) | **Met**: 10.9 / 30.5 µs (main 14.4 / 36.2). `one-core-c8-alone`: 10.7 / 29.7 (main 16.5 / 44.4). |
| `tools/call` twin ratios no worse than #104 | **No worse at p50** in any pair or profile. At p99, `one-core-c8`, two pairs moved up within their range across runs: see "Twin ratios". |
| `cargo xtask pr` | Passes on boat (6 min 21 s). The instruction-count gate (`cargo xtask bench-gate`) passes: no count grew by more than 3 %. |

## What changed

1. **A decoded-call cache** (`crates/mcp/src/decoded_calls.rs`, ADR 0021): a tool call's argument bytes to what they decode to (`Arc<Decoded>`), per role and tool, exact keys, a 32 MiB weighed bound, off in the `tier1-cache/off` build. Only the per-model tools are cached; errors, command tools and compact mode's tools never are.
2. **The body's one pass** borrows `params.arguments` as raw bytes and looks them up; a miss decodes them with the tool's seed. Missing or `null` arguments are `{}`, on both paths, as before.
3. **The uncached decode** checks UTF-8 once over the arguments and then reads them as a `str` (serde_json's `StrRead`, which does not check each string again), and builds field names without `format!`: 22,023 to 20,292 instructions.

## Instruction counts (iai-callgrind)

The reference body (`albums_artist_50_mcp`), `iai_mcp_decode`, from the gate's run (`cargo xtask bench-gate`, main at `2f45f9da7` against this branch, one sandbox). `read_call` is the whole `decode` span: the MCP headers, the body read with the protocol checks, and the call. Its `miss` and `hit` start from a cache that holds 63 other calls of the same tool, its pending work done.

| Bench | main | branch |
|---|---|---|
| `decode` (arguments to `QueryRequest`) | 22,023 | 20,292 (−7.9 %) |
| `read_call::uncached` | (no such bench) | 29,326 |
| `read_call::miss` | | 31,352 (+2,026 on uncached: 10.0 % of the argument decode, 6.9 % of the span) |
| `read_call::hit` | | **9,961 (−66 % on the uncached span)** |

`read_call::uncached` is main's path plus the trimmed decode: main has no `read_call` bench, and before compact mode (#145) its span counted 29,001.

moka batches an insert's bookkeeping and does it on a later call. With 64 inserts pending, one read did all of it: 24,943 instructions, about 390 an insert. So a miss costs about 2,400 instructions in all, about 12 % of the argument decode. ADR 0015 keeps a cache whose miss costs at most 10 % of the stage. ADR 0021 records why this one is kept (the steady workload hits, and a hit saves two thirds of the span); Paul can overrule it.

## Weight

`tests/decoded_call_weight.rs` inserts 32 spacings of each call through real `tools/call` reads and measures the heap they add with a counting allocator, moka's own share included. The weight is 1,024 bytes, plus 24 per key byte, plus 384 per field the tool can select (its model's fields and every include's). It never reads the decoded call.

| Call | Heap an entry adds | Weight |
|---|---|---|
| `query_albums`, the reference arguments | 4,368 | 8,500 |
| `query_albums` `{}` | 1,913 | 5,092 |
| `query_tracks` `{}` | 2,277 | 6,244 |
| `query_tracks` `album_id` and an include of `Genre` | 5,221 | 7,492 |
| `query_tracks` with `fields`, two `order_by`, `limit`, `offset` | 2,614 | 9,868 |
| `get_albums_by_album_id` `{"album_id":1}` | 2,093 | 5,380 |
| `get_albums_by_album_id` with `fields` and an include of `Artist` | 3,790 | 6,412 |

The weight is 1.4 to 3.8 times the heap, so the 32 MiB bound holds at least 32 MiB of entries' heap, and 3,900 reference calls at the least.

## The paired run

`cargo xtask bench crates/latency-harness/workloads/mcp_twins.json --repeat 5 -- --variant main=<main> --variant main-stages=<main> --variant plain=target/release --variant stages=target/release --stages main-stages --stages stages`, one sandbox, main and the branch in the same rounds; 45 min 49 s. "main" is `9fc5aeb75`, before #143 (`2f45f9da7`), so the workload ran in its `rotation` order and `/mcp`'s root span closed when the handler returned; neither changes the `mcp` span or its child spans, from which the own time is computed. The branch was rebased onto #143 and compact mode (#145) after the run. The branch built for it was the tree before the review: the same hit path, with a weigher that walked the decoded call and no `null` fix. The hit path's instruction count is the same within 0.5 % (9,889 then, 9,939 now).

### MCP layer, its own time, and `mcp_decode`

`albums_artist_50_mcp`, `stages` variants, median of the 5 runs, p50 / p99 µs.

| Profile | main: `mcp_decode` | branch: `mcp_decode` | main: own time | branch: own time |
|---|---|---|---|---|
| `one-core-c1` | 35.6 / 90.1 | 23.3 / 39.7 | 57.9 / 142.8 | **50.6 / 89.5** |
| `one-core-c8` | 8.2 / 24.2 | 4.4 / 17.4 | 14.4 / 36.2 | **10.9 / 30.5** |
| `one-core-c8-alone` | 8.7 / 28.8 | 3.8 / 16.1 | 16.5 / 44.4 | **10.7 / 29.7** |

### One core, concurrency 1

In this run `one-core-c1`'s MCP stages took 4 to 5 times as long as the same stages at `c8`, and its runs disagreed: the own time's p50 ranged from 19.0 to 57.2 µs on the branch. The p50 spread between runs was 239 to 406 % for every variant, and the connector round trip's p50 was 2,308 µs (#104: 1,299). Main is affected in the same way, so within this run the branch's own time is 87 % of main's at p50 and 63 % at p99. Applied to #104's 35.2 / 89.3, that would be about 31 / 56 µs, an estimate and not a measurement. Under the CI-cost rules the run was not repeated. Paul decided not to repeat it for this ticket: `one-core-c1` is checked again in the next on-demand `perf-full` run.

### Twin ratios

`tools/call` as a percentage of its GraphQL twin, `plain` and `main` variants, median of the per-run ratios (range), p50 / p99.

| Pair | c1 main | c1 branch | c8 main | c8 branch |
|---|---|---|---|---|
| `album_by_id` | 91.4 / 102.8 | 88.5 / 98.6 | 98.1 / 100.6 | 98.0 / 99.3 |
| `albums_artist_50` | 97.1 / 103.8 | 97.1 / 98.3 | 100.3 / 100.1 (98.9–101.8) | 100.1 / 101.6 (96.1–104.3) |
| `tracks_50` | 93.6 / 95.5 | 92.3 / 94.5 | 100.4 / 101.1 | 99.9 / 100.8 |
| `tracks_by_album` | 92.0 / 102.7 | 86.8 / 97.3 | 97.7 / 96.4 (94.4–97.4) | 98.0 / 98.4 (95.5–99.9) |

Every p50 is the same or lower. Of the p99s, two at `one-core-c8` are higher: `albums_artist_50` by 1.5 points and `tracks_by_album` by 2.0 points, each inside the other variant's range across runs. The cache only removes work from the MCP side, so this is read as noise. The `c8` p50 of `albums_artist_50` is still above 100 % (#143).

## Questions for Paul

1. The miss costs about 12 % of the argument decode, against ADR 0015's 10 % rule (ADR 0021, item 4). Keep the cache, as built?
