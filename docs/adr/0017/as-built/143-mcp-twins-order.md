# As built: tools/call against /graphql at one-core-c8, with the twins in shuffled order

Under [ADR 0017: latency budgets and system targets revised against the upstream baseline](../../0017-revised-latency-budgets.md). Ticket [#143](https://github.com/pyowell/mokeql/issues/143), the follow-up of [As built: tools/call against its GraphQL twins](104-mcp-twins.md): at `one-core-c8`, `albums_artist_50` and `tracks_50` were slightly slower on MCP (p50 100.6 %, p99 101.0 % and 100.5 %), and the stage that cost it looked to be outside the `/mcp` root span. The harness change is in [As built: shuffled request order in the latency harness](../../0013/as-built/143-shuffled-order.md). The report is [`143-mcp-twins-order.json`](143-mcp-twins-order.json) (each run's per-request stage tables dropped, as in #104's).

## Verdict: the ticket's alternative, for Paul to decide

This ticket meets its "Done when" under the alternative clause: the cause is shown to be how the harness orders the requests, not anything `/mcp` does. Paul decides whether that counts. The figures below meet the main clause's thresholds, but only after the workload's order changed (`"order": "shuffled"`). `main`'s engine meets them too under that order, so no engine change closed the gap.

| Pair, `one-core-c8`, shuffled order, 10 rounds | Main clause's threshold | `main`'s engine | This branch |
|---|---|---|---|
| `albums_artist_50` | median within-round ratio ≤ 100 % at p50 and p99, MCP no slower in at least half the runs | p50 98.6 % (10/10), p99 98.4 % (9/10) | p50 98.9 % (10/10), p99 99.1 % (6/10; per-run p99 90.4 to 102.1 %) |
| `tracks_50` | the same | p50 98.4 % (10/10), p99 98.2 % (6/10) | p50 98.3 % (10/10), p99 97.4 % (8/10) |

Every run had 0 errors, and before each run all four pairs returned the same rows.

What the evidence shows, and what it does not:

1. **Pair order moves the ratios more than the gap.** The `rotation` order sends the requests round robin in workload order, so each worker always sends an MCP twin straight after its GraphQL twin. Swapping the two requests of every pair moves the ratios by 1 to 2 points (3 rounds, below). The gap disappears for `albums_artist_50` and `tracks_50`, and `tracks_by_album_mcp`, which then follows `albums_artist_50`, goes above 100 %. A request is slower after a heavier one, whichever route it takes. Where that cost sits (the engine's shared core, the allocator, the connector or the client) was not pinned down. It depends on the neighbour, not on `/mcp`. With `"order": "shuffled"` a request follows every other request about equally often, so the neighbour's cost falls on both twins alike. That is the harness change; the order evidence covers only 3 rounds.
2. **`/mcp` does less outside its root than `/graphql`.** Measured with `perf stat` and `strace` (below), the MCP request costs the engine less CPU in total and makes the same system calls.
3. **The roots covered different work.** `/graphql`'s root span stays open until the reply body is written (`keep_open_until_written`, a `write_response` span); `/mcp`'s closed when the handler returned. So writing the reply counted as "outside the root span" for MCP only, which made #104's stage table point outside the root. `/mcp` now keeps its root open the same way. This change is to measurement, not to speed: it costs nothing measurable (`main`'s engine and this branch agree to within 0.7 points in the mixed profiles).

## What the engine does outside the root span

Each request alone at concurrency 8 (20,000 requests, engine pinned to core 0, `main`'s build), with `perf stat` and `strace -c` on the engine process:

| Request | Engine CPU per request | `writev` / `recvfrom` / `epoll_wait` per request |
|---|---|---|
| `albums_artist_50` | 171.6 µs | 2.80 / 2.81 / 0.54 |
| `albums_artist_50_mcp` | 116.4 µs | 2.80 / 2.80 / 0.56 |
| `tracks_50` | 177.0 µs | 2.80 / 2.81 / 0.53 |
| `tracks_50_mcp` | (noisy run, 9.7 s instead of about 4) | 2.80 / 2.80 / 0.54 |

The MCP request costs the engine less CPU, everything outside the root span included, and makes the same system calls. The route's layers are the same as `/graphql`'s (`TraceLayer`, `DefaultBodyLimit`, the app-wide compression and CORS layers), and both replies are a buffered body with a known length. Nothing extra happens outside the `/mcp` root.

## Pair order, measured

`main`'s engine, one sandbox, the mixed profiles, 3 rounds, each round running both orders: `rotation` as listed (GraphQL twin first) and the same workload with every pair swapped (MCP twin first). MCP ÷ GraphQL, median of the 3 runs, p50 / p99:

| Pair, `one-core-c8` | GraphQL twin first | MCP twin first |
|---|---|---|
| `albums_artist_50` | 100.4 / 102.5 % (p50 above 100 % in 3 of 3 runs) | 99.5 / 100.3 % |
| `tracks_50` | 100.3 / 99.8 % | 98.8 / 95.5 % |
| `album_by_id` | 98.2 / 93.4 % | 99.3 / 99.1 % |
| `tracks_by_album` | 97.0 / 98.4 % | 101.1 / 100.2 % |

The first ordering reproduces #104's gap. Swapping removes it, but makes `tracks_by_album_mcp` slower instead, because it then follows `albums_artist_50`, the heaviest request. So a request's ratio depends on its neighbour. A fixed order cannot be fair to every pair, which is why the fix is a shuffled order rather than a different fixed one.

## How it was measured

One boat `large` sandbox (8 cpus), one release build of this branch, and `main`'s engine built on the same sandbox:

```
cargo xtask bench crates/latency-harness/workloads/mcp_twins.json --repeat 10 -- \
  --variant base=<main's target/release> --variant fix=target/release \
  --variant stages=target/release --stages stages --stages-one-in 10
```

The workload has `"order": "shuffled"`; its requests, stack and profiles are #104's. `base` is `main`'s engine and `fix` is this branch's, both without traces; `stages` traces one request in 10. Each round runs every profile with each variant, in an order that rotates from round to round. Run time: 69 min 28 s, build included. The sandbox was as noisy as #104's (p50 spread between runs 31 to 111 %), so as before every verdict uses the ratio within one run.

## End to end: the within-round ratios

MCP ÷ GraphQL, in percent: the median of the 10 per-run ratios, then in how many runs MCP was no slower. #104's figures (rotation order, `main`'s engine) for comparison.

| Pair | Profile | #104 | `base` (shuffled) | `fix` (shuffled) |
|---|---|---|---|---|
| `album_by_id` | c1 p50 / p99 | 91.2 / 93.3 | 92.2 (10) / 92.8 (8) | 92.4 (10) / 92.6 (10) |
| `tracks_50` | c1 | 93.5 / 96.4 | 93.6 (10) / 92.2 (10) | 93.7 (10) / 92.4 (10) |
| `albums_artist_50` | c1 | 97.7 / 96.4 | 95.7 (10) / 95.2 (9) | 96.2 (10) / 95.4 (10) |
| `tracks_by_album` | c1 | 88.8 / 93.3 | 92.7 (10) / 91.0 (9) | 92.9 (10) / 93.1 (10) |
| `album_by_id` | c8 | 98.8 / 98.3 | 97.5 (10) / 99.3 (6) | 97.5 (10) / 98.8 (7) |
| `tracks_50` | c8 | **100.6 / 100.5** | 98.4 (10) / 98.2 (6) | **98.3 (10) / 97.4 (8)** |
| `albums_artist_50` | c8 | **100.6 / 101.0** | 98.6 (10) / 98.4 (9) | **98.9 (10) / 99.1 (6)** |
| `tracks_by_album` | c8 | 98.7 / 99.2 | 98.2 (10) / 98.0 (10) | 98.2 (10) / 98.0 (9) |

`base` and `fix` agree to within 0.7 points everywhere. The engine change only moves where the root span ends, and costs nothing measurable in these profiles.

`tracks_by_album` at c1 is 92.7 to 92.9 % shuffled against 88.8 % in #104. That is the same ordering effect the other way round: under `rotation`, `tracks_by_album` followed `albums_artist_50_mcp` and its MCP twin followed it. Every pair is still under 100 %.

**Throughput per core** (`one-core-c8-alone`, unaffected by order since each request runs by itself): MCP ÷ GraphQL requests per second, median of the per-run ratios. `base`: 122.0, 112.7, 109.2 and 124.3 % (`album_by_id`, `tracks_50`, `albums_artist_50`, `tracks_by_album`). `fix`: 107.9, 111.6, 106.8 and 103.8 %. Every one is at least 100 %, as in #104 (103.4 to 113.8 %). `fix` is lower than `base` on every pair (by 1 to 20 points), which this run cannot tell from noise: the profile's p50 spread between runs was 22 % for `base` and 56 % for `fix`, the twins run one after the other rather than interleaved, and `fix` was no lower in only 5 to 8 of 10 runs. The mixed profiles, where the twins share rounds, show no difference between the builds.

## Stages: outside the root span, now the same on both

`stages` variant, medians of the 10 runs, p50 / p99 µs. GraphQL's `assemble_and_serialize` and MCP's `write` both include `write_response` now.

| Request | Profile | Engine overhead, server side | Outside the root span | End to end |
|---|---|---|---|---|
| `albums_artist_50` | c1 | 148.6 / 475.8 | 97.9 / 318.0 | 1,017.7 / 1,929.2 |
| `albums_artist_50_mcp` | c1 | 115.0 / 353.4 | 92.1 / 250.6 | 970.4 / 1,876.9 |
| `tracks_50` | c1 | 125.0 / 429.0 | 94.2 / 274.3 | 632.8 / 1,523.8 |
| `tracks_50_mcp` | c1 | 92.0 / 289.4 | 91.0 / 230.4 | 590.3 / 1,381.2 |
| `albums_artist_50` | c8 | 128.1 / 333.9 | 273.8 / 2,081.5 | 1,687.2 / 5,747.8 |
| `albums_artist_50_mcp` | c8 | 99.6 / 255.2 | 267.7 / 2,082.3 | 1,650.0 / 5,406.1 |
| `tracks_50` | c8 | 105.3 / 306.5 | 266.7 / 1,833.4 | 1,212.1 / 4,814.3 |
| `tracks_50_mcp` | c8 | 77.2 / 211.8 | 275.3 / 1,656.2 | 1,192.7 / 4,085.2 |

Outside the root span the twins are now within about 10 µs of each other at p50, either way, where #104 had MCP 21 to 40 µs higher. The server-side engine overhead stays about 30 µs lower on MCP. Write, reference twin: 26.2 / 81.7 µs for GraphQL against 19.5 / 49.7 µs for MCP at c1.

## Changed expectations

- `mcp_twins.json` sends its requests in `"order": "shuffled"`, so its c1 and c8 ratios are not comparable with #104's one for one (table above). `chinook.json` and every other workload keep `rotation`.
- The harness's MCP `write` stage now also counts `write_response`, and an MCP trace without it is incomplete. Stage figures from before this change (#104's) do not include writing the reply.
