# As built: tools/call against its GraphQL twins, end to end and per stage

Under [ADR 0017: latency budgets and system targets revised against the upstream baseline](../../0017-revised-latency-budgets.md). Ticket [#104](https://github.com/pyowell/mokeql/issues/104), phase 2's "Done when" ([15 Roadmap](../../../spec/15-roadmap.md)): `tools/call` no slower than GraphQL end to end. It measures three rows of ADR 0017: "End-to-end `tools/call` against the same query on `/graphql`", "`tools/call` throughput per core" and "MCP layer, its own time". The harness changes it needed are in [As built: MCP stages, profiles that run each request alone, and the twin row check](../../0013/as-built/104-mcp-stages-alone-twin-check.md). The report is [`104-mcp-twins.json`](104-mcp-twins.json) (each run's per-request stage tables dropped to keep it at 0.5 MB; the medians and ranges across runs are kept).

## Verdict

| Row | Target | Result |
|---|---|---|
| `tools/call` p50 and p99 against the GraphQL twin, `one-core-c1` | median within-round ratio ≤ 100 % | **Met** by every pair: p50 88.8 to 97.7 %, p99 93.3 to 96.4 %. |
| The same, `one-core-c8` | ≤ 100 %, or within the run-to-run spread above it | `album_by_id` and `tracks_by_album` **met** (under 100 %). `albums_artist_50` (p50 100.6 %, p99 101.0 %) and `tracks_50` (100.6 %, 100.5 %) are **within the spread but counted as misses**: `albums_artist_50`'s p50 was above 100 % in all 10 runs. The stage that costs it is outside the root span. Follow-up: [#143](https://github.com/pyowell/mokeql/issues/143). See "Within the spread". |
| `tools/call` throughput per core, `one-core-c8` | each MCP twin at least its GraphQL twin's | **Met by the median of the per-run ratios** (103.4 to 113.8 %), on weak evidence: see "Throughput per core". |
| MCP layer, its own time, reference twin | 20 / 60 µs | **Missed**: 35.2 / 89.3 µs on `one-core-c1`, 23.3 / 66.3 on `one-core-c8`. The stage that costs it is `mcp_decode`. Follow-up: [#142](https://github.com/pyowell/mokeql/issues/142). |

Every run of every profile had 0 errors, and before each run all four pairs returned the same rows.

## The workload

`crates/latency-harness/workloads/mcp_twins.json`: chinook's stack, metadata (noAuth, role `admin`), phases (5 s warm-up, 20 s measured) and its two one-core profiles, with four of chinook's GraphQL queries, unchanged, each paired with the `tools/call` that returns the same rows (spec 14, item 3). An offline test (`the_mcp_twins_are_chinook_s_queries_on_chinook_s_stack`) keeps the GraphQL side, the stack and the profiles equal to `chinook.json`.

| Twin | GraphQL (chinook) | MCP |
|---|---|---|
| `album_by_id` | `AlbumByID(AlbumId: 1) { AlbumId Title }` | `get_albums_by_album_id` `{album_id: 1, fields: [AlbumId, Title]}` |
| `tracks_50` | `Track(limit: 50, order_by: {TrackId_opendd: Asc}) { TrackId_opendd Name AlbumId GenreId }` | `query_tracks` with the same fields, `order_by` and `limit` |
| `albums_artist_50` (the reference query) | `Album(limit: 50, order_by: {AlbumId: Asc}) { AlbumId Title Artist { ArtistId Name } }` | `query_albums` `{fields: [AlbumId, Title], order_by, limit: 50, include: {Artist: {fields: [ArtistId, Name]}}}` |
| `tracks_by_album` | `Track(where: {AlbumId: {_eq_opendd: $albumId}}) { TrackId_opendd Name Genre { Name } }`, `albumId: 3` | `query_tracks` with the flat argument `album_id: 3`, `fields: [TrackId_opendd, Name]`, `include: {Genre: {fields: [Name]}}` |

Left out:

- **`artists_albums_tracks`** nests two levels (Artist, Albums, Tracks). A per-model tool's `include` goes one level deep, and this four-model graph is below the compact threshold, so no tool expresses it.
- **An aggregate pair.** The workload's metadata has no AggregateExpression, so `aggregate_<model>` is not offered on it. Measuring one needs other metadata (#99's `Invoice` fixture on NDC v0.2), so it would not share chinook's stack; it is left for a workload that wants it.

**Same rows.** Before its warm-up, every run sends each pair once and fails unless the GraphQL `data`'s root value equals the MCP `structuredContent`'s (the same rows in the same order, the same fields and values). It passed in all 60 runs (stderr: `album_by_id … return the same object`, `albums_artist_50 … the same 50 rows`, `tracks_50 … the same 50 rows`, `tracks_by_album … the same 3 rows`). The MCP side of `tracks_by_album` sends the tool's default `limit` of 50 to the connector and GraphQL sends none; album 3 has 3 tracks, so both return the same rows.

**Profiles.** `one-core-c1` and `one-core-c8` are chinook's: the engine pinned to one core, all eight requests in turn, so each pair shares its rounds and the ratio is taken within a run. `one-core-c8-alone` (new, see the ADR 0013 note) runs each request by itself for 2 s of warm-up and 8 s measured, one after another, which gives each request its own requests per second: in a mix every request is sent equally often, so per-request throughput cannot be read from it. That profile is a departure from the ticket, which names `one-core-c8`: the mixed `one-core-c8` profile is kept for the latency pairs, and the throughput row reads the profile that can answer it. The all-cores profiles were left out to fit 10 rounds of both variants on one sandbox; ADR 0017's MCP rows name only the one-core profiles.

## How it was measured

One boat `large` sandbox (8 cpus), one release build of this branch (`a6b5f154e` with the branch's changes):

```
cargo xtask bench crates/latency-harness/workloads/mcp_twins.json --repeat 10 -- \
  --variant plain=target/release --variant stages=target/release --stages stages --stages-one-in 10
```

Ten rounds; each round runs every profile with both variants of the same build: `plain` (no request traced; the end-to-end and throughput figures) and `stages` (one request in 10 traced; the stage figures), in an order that rotates from round to round. 49 min 28 s with the build. Stage traces: 15,847 traced at `one-core-c1`, 62,595 at `one-core-c8`, all complete.

The sandbox was noisy in absolute terms: a request's p50 moved by 50 to 72 % from one round to another at `one-core-c1` (album_by_id 68.9 %), and total throughput by 52 % at `one-core-c8`. That is why every verdict uses the ratio of the two twins within one run, whose spread is far smaller (below).

## End to end: the within-round ratios

MCP over GraphQL, in percent, `plain` variant: the median of the 10 per-run ratios, then its range `[min–max]`, and in how many runs MCP was no slower (≤ 100 %).

| Twin | c1 p50 | c1 p99 | c8 p50 | c8 p99 |
|---|---|---|---|---|
| `album_by_id` | **91.2** [90.7–93.7], 10/10 | **93.3** [82.8–103.4], 9/10 | **98.8** [97.9–99.2], 10/10 | **98.3** [91.7–101.4], 6/10 |
| `tracks_50` | **93.5** [92.9–94.2], 10/10 | **96.4** [83.3–104.3], 8/10 | **100.6** [99.4–101.2], 2/10 | **100.5** [98.7–106.5], 5/10 |
| `albums_artist_50` | **97.7** [95.6–99.1], 10/10 | **96.4** [82.8–114.9], 8/10 | **100.6** [100.1–101.2], 0/10 | **101.0** [98.1–106.6], 3/10 |
| `tracks_by_album` | **88.8** [87.8–90.2], 10/10 | **93.3** [87.6–97.1], 10/10 | **98.7** [97.4–100.4], 9/10 | **99.2** [93.8–104.3], 8/10 |

The `stages` variant agrees (c1 p50 87.8 to 98.4 %; c8 p50 98.6 to 101.1 %).

Absolute medians across the rounds, µs (`plain`):

| Request | c1 p50 | c1 p99 | c8 p50 | c8 p99 |
|---|---|---|---|---|
| `album_by_id` / `_mcp` | 812.2 / 736.7 | 3,100.3 / 2,607.2 | 1,734.4 / 1,711.9 | 4,985.8 / 4,962.0 |
| `tracks_50` / `_mcp` | 902.0 / 842.0 | 2,994.0 / 2,625.3 | 1,850.8 / 1,867.3 | 5,264.0 / 5,273.0 |
| `albums_artist_50` / `_mcp` | 1,430.9 / 1,402.8 | 3,797.1 / 3,435.4 | 2,587.1 / 2,606.2 | 6,101.0 / 6,225.1 |
| `tracks_by_album` / `_mcp` | 992.1 / 877.8 | 3,252.8 / 3,052.9 | 1,875.4 / 1,857.7 | 5,218.7 / 5,065.0 |

### Within the spread

The ticket's rule: a pair meets "no slower" when its median ratio is at most 100 %, or above it by no more than the run-to-run spread of that ratio. The spread used is the range of the 10 per-run ratios (max − min), stated with each:

| Pair, `one-core-c8` | Median | Above 100 % by | Spread of the ratio (max − min) |
|---|---|---|---|
| `albums_artist_50` p50 | 100.6 % | 0.6 points | 1.1 points (100.1–101.2) |
| `albums_artist_50` p99 | 101.0 % | 1.0 | 8.5 (98.1–106.6) |
| `tracks_50` p50 | 100.6 % | 0.6 | 1.8 (99.4–101.2) |
| `tracks_50` p99 | 100.5 % | 0.5 | 7.8 (98.7–106.5) |

Each is within its spread, so the ticket's rule holds by its letter. But `albums_artist_50`'s p50 was above 100 % in every one of the 10 runs (0/10 no slower), and `tracks_50`'s in 8, so the gap is real, not noise. ADR 0017's own pairing rule for upstream (the median meets the target **and** most rounds are under 100 %) would fail both. They are counted as misses, with a follow-up, [#143](https://github.com/pyowell/mokeql/issues/143).

**The stage that costs the difference is outside the root span.** Inside the root span the MCP path is cheaper at c8, but end to end minus the root is higher (stage variant, p50 / p99 µs):

| Request, `one-core-c8` | Engine overhead, server side | Outside the root span |
|---|---|---|
| `albums_artist_50` / `_mcp` | 190.3 / 515.0 against 142.7 / 397.2 | 426.0 / 2,726.6 against 446.9 / 3,227.7 |
| `tracks_50` / `_mcp` | 155.5 / 450.2 against 107.1 / 305.0 | 424.9 / 2,510.3 against 464.4 / 2,801.4 |

At c1, where nothing queues, the same gap is about 20 µs and MCP's cheaper engine work more than covers it, so MCP is faster on every pair. At c8 the queue outside the root dominates. #143 is to find what the `/mcp` request does outside its root span that `/graphql` does not.

## Throughput per core

`one-core-c8-alone`, `plain`: each request alone at concurrency 8 on one core, its requests per second as a ratio of its twin's, per run, then the median and range; and in how many runs MCP served at least as many.

| Twin | MCP ÷ GraphQL | No lower in | GraphQL req/s (median) | MCP req/s (median) |
|---|---|---|---|---|
| `album_by_id` | **105.4 %** [95.6–143.4] | 8/10 | 5,636 | 5,608 |
| `tracks_50` | **113.8 %** [91.5–156.9] | 8/10 | 4,106 | 4,731 |
| `albums_artist_50` | **103.4 %** [86.8–131.8] | 5/10 | 2,397 | 2,576 |
| `tracks_by_album` | **111.0 %** [86.6–123.9] | 7/10 | 4,790 | 4,974 |

Every median ratio is at least 100 %, which is the verdict above. The evidence is weak:
- These runs are much noisier than the mixed ones. The two twins run one after the other, 8 s each, not interleaved, so any drift of the sandbox between them falls on one side. The absolute req/s ranged from about 2,000 to 8,000 between rounds.
- For `album_by_id`, the median of the per-run ratios (105.4 %) and the ratio of the median req/s (5,608 against 5,636, 99.5 %) disagree.
- `albums_artist_50` was no lower in only 5 of 10 runs.
- The `stages` variant gives 98.3 % for `tracks_50` (102.4 to 109.7 % for the others). Its traced requests cost throughput, so `plain` is the measure.

The c8 latency ratios agree, at about 100 %: at concurrency 8 on a busy core, throughput is concurrency over latency.

## Stages: the reference twin

`albums_artist_50` and `albums_artist_50_mcp`, `stages` variant, medians of the 10 runs, p50 / p99 µs. `mcp_decode` is the `decode` span (the whole `tools/call` body read: header and `_meta` checks, the argument decode into a `QueryRequest`); `write` writes the rows straight into the reply; "MCP layer, own time" is the `mcp` span minus `plan`, `execute` and `write`, so it holds `mcp_decode`.

| Stage | GraphQL, c1 | MCP, c1 | GraphQL, c8 | MCP, c8 |
|---|---|---|---|---|
| Auth (noAuth) | 2.9 / 13.5 | 3.7 / 18.6 | 2.0 / 12.1 | 2.4 / 13.5 |
| Parse | 4.4 / 14.1 | | 2.8 / 13.0 | |
| Normalize (tier 1 hit) | 0.9 / 1.8 | | 0.9 / 1.8 | |
| `mcp_decode` | | 20.8 / 53.0 | | 13.0 / 44.8 |
| IR and plan | 55.7 / 143.2 | 34.1 / 96.5 | 31.7 / 135.1 | 20.7 / 84.2 |
| NDC request build | 8.1 / 23.1 | 6.9 / 23.5 | 4.9 / 20.6 | 4.8 / 20.0 |
| Connector round trip | 1,301.3 / 2,986.8 | 1,298.9 / 2,990.6 | 2,070.2 / 5,407.3 | 2,104.3 / 5,848.6 |
| Decode connector response | 22.0 / 42.8 | 20.9 / 41.8 | 17.4 / 40.2 | 17.0 / 37.3 |
| Assemble and serialize / `write` | 48.9 / 120.0 | 23.5 / 49.0 | 35.0 / 108.1 | 20.9 / 48.4 |
| **MCP layer, own time** | | **35.2 / 89.3** | | **23.3 / 66.3** |
| Engine overhead, server side (root − connector) | 265.9 / 687.1 | 196.1 / 485.1 | 190.3 / 515.0 | 142.7 / 397.2 |
| Outside the root span (end to end − root) | 166.3 / 635.6 | 188.4 / 705.6 | 426.0 / 2,726.6 | 446.9 / 3,227.7 |

Against the budget of 20 / 60 µs, the MCP layer's own time misses at both profiles. The stage that costs the difference is `mcp_decode`: 20.8 µs at p50 on `one-core-c1`, at the whole budget by itself, and 53.0 at p99; the rest of the layer (session, catalog lookup, building the response) is about 14 µs at p50. ADR 0017 lowered this row from 50 to 20 µs on the reasoning that the layer replaces parse and normalize; with the normalized-query cache those now cost GraphQL 5.3 µs, so the MCP side has to come down to compete there. [#142](https://github.com/pyowell/mokeql/issues/142) (`wayfinder:task`, `afk`, on the map) is to cut it; phase 2 is not done until it closes.

The MCP path is cheaper overall: server-side engine overhead 196 against 266 µs at c1 (−26 %), from planning one `QueryRequest` instead of IR and plan (34 against 56 µs) and writing 50 rows straight to the reply instead of assembling and serializing a GraphQL response (24 against 49 µs). Outside the root span MCP is about 20 µs slower at c1 (188 against 166 µs), which this run does not explain; its p99 is about as much above, inside that figure's wide spread.

## What this means for the rows of ADR 0017

- "End-to-end `tools/call` against the same query on `/graphql`": measured. Met at `one-core-c1`. At `one-core-c8`, two pairs are within the spread but consistently slower; #143.
- "`tools/call` throughput per core": measured, met by the median per-run ratio, on weak evidence (above).
- "MCP layer, its own time": measured, 35.2 / 89.3 µs against 20 / 60; open in #142.
