# As built: the v3 destination check (#194)

Under [ADR 0005](../../0005-north-star-is-client-observed-end-to-end-latency.md) for [#194](https://github.com/pyowell/mokeql/issues/194). [Spec 02 targets](../../../spec/02-north-star-and-latency-budget.md#other-system-targets) · [Results JSON](194-destination-check.json)

**The destination was missed.** With request coalescing on, GraphQL met every target at concurrency 8 (c8) and missed every latency target at concurrency 1 (c1). All four measured tool calls beat their GraphQL twins at p50 in every round at both concurrencies. Three c8 tails and three throughput comparisons missed the paired rule.

One batch had **3,206,198 successful requests, zero errors and 80 successful twin checks** across 40 runs. The JSON contains both harness reports, `chinook` and `mcp_twins`, with binary directories made repository-relative.

| Target on one engine core | c1 | c8 |
|---|---|---|
| GraphQL vs stock, all five together (p50 / p99 ≤95% / 95%) | **Missed** 113.15% / 109.45% | **Met** 63.85% / 66.11% |
| GraphQL reference `albums_artist_50` (≤92% / 95%) | **Missed** 101.27% / 113.83% | **Met** 64.96% / 65.29% |
| No individual GraphQL query slower at either percentile | **Missed** all five, both percentiles | **Met** all five, both percentiles |
| GraphQL throughput per core ≥ stock | Outside target | **Met** 155.02% |
| `tools/call` latency ≤ GraphQL per query | **Met** all four pairs | **Missed** p99 on three pairs. Only `tracks_by_album` met both percentiles. |
| `tools/call` throughput per core ≥ GraphQL per query | **Missed** `albums_artist_50` | **Missed** `tracks_50` and `tracks_by_album` |

### What decided the misses

- **GraphQL c1, [#196](https://github.com/pyowell/mokeql/issues/196).** All five queries moved together. Main was faster in rounds 1 and 4 only. For the mix, 1,230.4 µs divided by 1,383.6 µs would suggest a p50 win. Pairing first gives 113.15%, with a range of 62.06% to 133.30%. That spread leaves the cause uncertain. This run compares whole builds and cannot isolate the cost of coalescing.
- **Tool latency c8, [#197](https://github.com/pyowell/mokeql/issues/197).** `album_by_id`, `tracks_50` and `albums_artist_50` had median p99 ratios below 100% but each beat its twin in only three rounds.
- **Tool throughput c1, [#198](https://github.com/pyowell/mokeql/issues/198).** The reference call won twice and missed the median threshold at 98.56%.
- **Tool throughput c8, [#199](https://github.com/pyowell/mokeql/issues/199).** The two misses cleared the median threshold but won only three rounds each.

## How to read the results

Each row compares five pairs in round order. Latency is client-observed end to end. Ratios are main ÷ stock for GraphQL and MCP ÷ its GraphQL twin for tool calls. The absolute columns give the two separate medians in µs for latency or successful requests/s per core for throughput (rps). **The verdict uses the median of the five ratios.** Spread is the largest minus the smallest ratio in percentage points. Calculations use the per-run values in the JSON before rounding the displayed percentages.

- **Latency** needs a median at or below the limit and at least four rounds strictly under 100%. The reference query’s stricter limits include the individual-query check.
- **Throughput** needs a median of at least 100% and at least four rounds strictly above 100%. This is the same four-of-five rule applied to time per successful request at fixed concurrency. A tie does not count as better.
- **Not measured** applies to `artists_albums_tracks` on MCP for both percentiles and throughput at c1 and c8. It needs two nested relationships. A per-model tool can include only one level, and the four-model graph is below the compact threshold. A shallower call would return different rows. This query remains in the five-query GraphQL comparison.

### GraphQL vs stock, c1

| Query | Metric | Target % | Stock / main | Rounds 1–5 (%) | Median % | Spread (pp) | Better | Verdict |
|---|---|---:|---:|---|---:|---:|---:|---|
| All five | p50 | ≤95 | 1383.6 / 1230.4 | 62.06 · 113.15 · 114.05 · 74.5 · 133.3 | **113.15** | 71.25 | 2/5 | missed |
| All five | p99 | ≤95 | 3863.3 / 3069.7 | 52.83 · 120.84 · 109.45 · 77.54 · 169.99 | **109.45** | 117.17 | 2/5 | missed |
| `album_by_id` | p50 | ≤100 | 895.6 / 913.9 | 65.49 · 121.19 · 119.35 · 81.92 · 161.34 | **119.35** | 95.85 | 2/5 | missed |
| `album_by_id` | p99 | ≤100 | 2742.4 / 2469.6 | 55.32 · 171.89 · 127.35 · 86.71 · 204.67 | **127.35** | 149.35 | 2/5 | missed |
| `tracks_50` | p50 | ≤100 | 1090.6 / 1011.7 | 62.69 · 108.47 · 107.09 · 75.35 · 144.58 | **107.09** | 81.89 | 2/5 | missed |
| `tracks_50` | p99 | ≤100 | 3330.7 / 2465.1 | 49.52 · 132.93 · 115.1 · 74.01 · 183.29 | **115.1** | 133.77 | 2/5 | missed |
| `albums_artist_50` | p50 | ≤92 | 1760.7 / 1710.5 | 63.57 · 101.27 · 104.46 · 79.17 · 124.44 | **101.27** | 60.87 | 2/5 | missed |
| `albums_artist_50` | p99 | ≤95 | 4264.7 / 3430.4 | 51.66 · 113.83 · 116.59 · 77.64 · 165.03 | **113.83** | 113.38 | 2/5 | missed |
| `artists_albums_tracks` | p50 | ≤100 | 1844.5 / 1620.1 | 62.33 · 100.84 · 102.1 · 73.14 · 123.87 | **100.84** | 61.53 | 2/5 | missed |
| `artists_albums_tracks` | p99 | ≤100 | 4504.0 / 3462.1 | 54.82 · 124.05 · 108.67 · 74.45 · 147.61 | **108.67** | 92.8 | 2/5 | missed |
| `tracks_by_album` | p50 | ≤100 | 1066.5 / 1042.1 | 64.75 · 117.04 · 114.19 · 77.67 · 143.95 | **114.19** | 79.2 | 2/5 | missed |
| `tracks_by_album` | p99 | ≤100 | 3365.3 / 2697.0 | 51.35 · 141.87 · 124.09 · 74.6 · 165.23 | **124.09** | 113.88 | 2/5 | missed |

### GraphQL vs stock, c8

| Query | Metric | Target % | Stock / main | Rounds 1–5 (%) | Median % | Spread (pp) | Better | Verdict |
|---|---|---:|---:|---|---:|---:|---:|---|
| All five | p50 | ≤95 | 4847.9 / 2900.3 | 63.85 · 59.83 · 52.53 · 89.08 · 67.61 | **63.85** | 36.55 | 5/5 | met |
| All five | p99 | ≤95 | 12617.1 / 8902.4 | 64.22 · 70.56 · 52.41 · 109.69 · 66.11 | **66.11** | 57.29 | 4/5 | met |
| All five | rps | ≥100 | 1496.4 / 2414.6 | 155.02 · 161.36 · 190.07 · 106.07 · 146.31 | **155.02** | 84.01 | 5/5 | met |
| `album_by_id` | p50 | ≤100 | 4176.6 / 2378.5 | 60.22 · 56.95 · 47.86 · 86.43 · 59.57 | **59.57** | 38.57 | 5/5 | met |
| `album_by_id` | p99 | ≤100 | 11502.6 / 7846.1 | 67.63 · 68.21 · 48.58 · 113.82 · 56.76 | **67.63** | 65.24 | 4/5 | met |
| `tracks_50` | p50 | ≤100 | 4495.6 / 2550.2 | 61.58 · 56.73 · 49.29 · 88.02 · 61.44 | **61.44** | 38.74 | 5/5 | met |
| `tracks_50` | p99 | ≤100 | 11814.9 / 8386.7 | 67.04 · 70.98 · 49.5 · 114 · 62.17 | **67.04** | 64.5 | 4/5 | met |
| `albums_artist_50` | p50 | ≤92 | 5561.0 / 3444.1 | 64.96 · 61.93 · 55.06 · 91.56 · 71.18 | **64.96** | 36.5 | 5/5 | met |
| `albums_artist_50` | p99 | ≤95 | 13434.1 / 9554.0 | 62.29 · 71.12 · 53.25 · 107.03 · 65.29 | **65.29** | 53.78 | 4/5 | met |
| `artists_albums_tracks` | p50 | ≤100 | 5485.6 / 3620.9 | 69.07 · 65.31 · 57.99 · 95.72 · 75.64 | **69.07** | 37.73 | 5/5 | met |
| `artists_albums_tracks` | p99 | ≤100 | 14051.2 / 9722.7 | 66.67 · 69.19 · 55.84 · 106.07 · 70.75 | **69.19** | 50.23 | 4/5 | met |
| `tracks_by_album` | p50 | ≤100 | 4435.0 / 2522.6 | 61.29 · 56.88 · 49.94 · 85.93 · 66.54 | **61.29** | 35.99 | 5/5 | met |
| `tracks_by_album` | p99 | ≤100 | 12238.0 / 8184.1 | 62.32 · 66.87 · 49.59 · 111.51 · 62.82 | **62.82** | 61.93 | 4/5 | met |

### Tool calls vs GraphQL, c1

| Query | Metric | Target % | GraphQL / MCP | Rounds 1–5 (%) | Median % | Spread (pp) | Better | Verdict |
|---|---|---:|---:|---|---:|---:|---:|---|
| `album_by_id` | p50 | ≤100 | 1032.9 / 989.2 | 95.77 · 97.05 · 92.6 · 91.2 · 92.69 | **92.69** | 5.85 | 5/5 | met |
| `album_by_id` | p99 | ≤100 | 3284.6 / 3014.5 | 98.61 · 105.6 · 93.52 · 96.83 · 90.57 | **96.83** | 15.03 | 4/5 | met |
| `album_by_id` | rps | ≥100 | 1415.5 / 1762.6 | 127.34 · 107.04 · 135.51 · 113.75 · 109.85 | **113.75** | 28.46 | 5/5 | met |
| `tracks_50` | p50 | ≤100 | 1162.4 / 1099.2 | 94.56 · 93.79 · 95.16 · 95.78 · 94.61 | **94.61** | 2 | 5/5 | met |
| `tracks_50` | p99 | ≤100 | 3423.8 / 3195.3 | 99.02 · 96.86 · 92.06 · 91.71 · 93.33 | **93.33** | 7.31 | 5/5 | met |
| `tracks_50` | rps | ≥100 | 792.4 / 1153.5 | 106.11 · 105.53 · 149.98 · 113.33 · 113.77 | **113.33** | 44.45 | 5/5 | met |
| `albums_artist_50` | p50 | ≤100 | 1582.1 / 1483.5 | 94.82 · 92.9 · 96.76 · 96.03 · 95.81 | **95.81** | 3.87 | 5/5 | met |
| `albums_artist_50` | p99 | ≤100 | 4295.4 / 3918.4 | 103.15 · 90.49 · 94.97 · 93.65 · 95.21 | **94.97** | 12.65 | 4/5 | met |
| `albums_artist_50` | rps | ≥100 | 522.6 / 492.2 | 128.89 · 124.46 · 83.54 · 86.62 · 98.56 | **98.56** | 45.36 | 2/5 | missed |
| `tracks_by_album` | p50 | ≤100 | 1168.7 / 1086.3 | 92.95 · 92.51 · 94.19 · 93.82 · 92.36 | **92.95** | 1.83 | 5/5 | met |
| `tracks_by_album` | p99 | ≤100 | 3258.8 / 3116.1 | 83.86 · 87.36 · 90.13 · 94.88 · 95.62 | **90.13** | 11.76 | 5/5 | met |
| `tracks_by_album` | rps | ≥100 | 988.2 / 1131.8 | 111.53 · 107.92 · 114.53 · 187.98 · 188.42 | **114.53** | 80.49 | 5/5 | met |

### Tool calls vs GraphQL, c8

| Query | Metric | Target % | GraphQL / MCP | Rounds 1–5 (%) | Median % | Spread (pp) | Better | Verdict |
|---|---|---:|---:|---|---:|---:|---:|---|
| `album_by_id` | p50 | ≤100 | 1689.8 / 1643.1 | 98.33 · 97.24 · 96.79 · 97.53 · 97.42 | **97.42** | 1.54 | 5/5 | met |
| `album_by_id` | p99 | ≤100 | 5027.0 / 4704.8 | 96.36 · 101.82 · 93.04 · 99.22 · 100.52 | **99.22** | 8.78 | 3/5 | missed |
| `album_by_id` | rps | ≥100 | 6695.2 / 8448.7 | 130.9 · 113.69 · 110.63 · 105.11 · 127.53 | **113.69** | 25.79 | 5/5 | met |
| `tracks_50` | p50 | ≤100 | 1714.6 / 1688.1 | 97.73 · 98.45 · 98.27 · 98.2 · 97.44 | **98.2** | 1.01 | 5/5 | met |
| `tracks_50` | p99 | ≤100 | 4816.0 / 4754.5 | 101.96 · 104.14 · 98.72 · 94.88 · 97.26 | **98.72** | 9.26 | 3/5 | missed |
| `tracks_50` | rps | ≥100 | 6451.8 / 6049.1 | 67.32 · 111.54 · 93.33 · 123.87 · 118.14 | **111.54** | 56.55 | 3/5 | missed |
| `albums_artist_50` | p50 | ≤100 | 2255.4 / 2237.5 | 98.25 · 99.21 · 98.8 · 98.31 · 99.02 | **98.8** | 0.95 | 5/5 | met |
| `albums_artist_50` | p99 | ≤100 | 5821.1 / 5694.9 | 101.19 · 96.76 · 97.83 · 102.42 · 98.37 | **98.37** | 5.66 | 3/5 | missed |
| `albums_artist_50` | rps | ≥100 | 2980.4 / 3236.3 | 143.54 · 75.9 · 121.8 · 123.59 · 100.26 | **121.8** | 67.64 | 4/5 | met |
| `tracks_by_album` | p50 | ≤100 | 1763.5 / 1724.4 | 97.7 · 97.78 · 97.37 · 97.03 · 96.97 | **97.37** | 0.82 | 5/5 | met |
| `tracks_by_album` | p99 | ≤100 | 4959.6 / 4841.4 | 98.96 · 99.86 · 97.62 · 98.23 · 101.02 | **98.96** | 3.4 | 4/5 | met |
| `tracks_by_album` | rps | ≥100 | 5953.2 / 8273.1 | 81.82 · 169.84 · 98.37 · 113.45 · 130.18 | **113.45** | 88.02 | 3/5 | missed |

## Reproducing the batch

On 2026-12-12, one `.github/boat/run` invocation used a boat large sandbox (Linux x86_64, eight CPUs, Rust 1.94.1). The engine had CPU 0. The client, ndc-postgres and Postgres used CPUs 1–7. Both workloads used the Chinook stack, the same metadata, noAuth as `admin`, no result cache and no sampled traces.

| Build | Commit | Binary |
|---|---|---|
| Stock v3, pinned by [#9](9-upstream-baseline.md) | Split `4e6f996bbe45c0f7e7497c7b13bbe022c456f1d5`, origin revision `cc07047a7edb961dd9d9f2804a91cb4ba9e7b770` | `engine` |
| [main](https://github.com/pyowell/mokeql/commit/f0942fbac558c12290d1e68df04e4d68e398716a) | `f0942fbac558c12290d1e68df04e4d68e398716a` | `mokeql` |

The candidate included [request coalescing](../../0018/as-built/84-request-coalescing.md) with `MOKEQL_COALESCE` unset (on). [Admission control](../../0020/as-built/164-admission-control.md) kept its defaults of 256 requests in flight, 512 queued and 10 ms maximum wait. The [connection bound](../../0020/as-built/165-connection-bound.md) stayed at 65,536. These fixed-concurrency runs used at most eight workers. The harness probed `/health` at startup, well below the bound where it answers 503.

The only untracked input was the stock archive, which explains `engine_dirty: true`. The tracked tree matched main. Before starting the sandbox, make the archive with `git archive --format=tar.gz -o stock-194.tar.gz "$(tail -1 xtask/upstream-base)"`. The batch verified its embedded commit with `git get-tar-commit-id` and extracted it in a separate tree. Set `RELEASE_VERSION` to each build’s commit because the sandbox receives no source history.

```sh
mkdir -p target/194/stock
tar xzf stock-194.tar.gz -C target/194/stock
(cd target/194/stock && RELEASE_VERSION="$MOKEQL_UPSTREAM_COMMIT" cargo build --release --locked --bin engine)
export RELEASE_VERSION="$MOKEQL_GIT_COMMIT"
w=crates/latency-harness/workloads
jq '.profiles |= map(select(.engine_cores=="one"))' "$w/chinook.json" > target/194/chinook.json
jq '.profiles += [(.profiles[] | select(.name=="one-core-c8-alone") | .name="one-core-c1-alone" | .concurrency=1)]' "$w/mcp_twins.json" > target/194/mcp_twins.json
cargo xtask bench target/194/chinook.json --repeat 5 -- \
  --variant upstream=target/194/stock/target/release --variant mokeql=target/release
cargo xtask bench target/194/mcp_twins.json --repeat 5 -- --variant mokeql=target/release
```

The first command measured stock and main back to back, starting a fresh engine each time. Stock went first in rounds 1, 3 and 5. Each run warmed up for 5 s and measured for 20 s. The aggregate uses all successful requests in the run.

The second command reused main’s release build. [Per-request endpoints](../../0013/as-built/103-per-request-endpoint.md) put four GraphQL queries and four `tools/call` requests in the same workload. Each profile kept one engine for its five runs. Latency came from the [shuffled mix](../../0013/as-built/143-shuffled-order.md), with the same 5 s warm-up and 20 s measurement. Each pair had to return identical rows before every run.

In the mix, each request gets an equal turn, so its share of traffic cannot measure its own throughput. For that comparison, [the harness runs each request alone](../../0013/as-built/104-mcp-stages-alone-twin-check.md) for 2 s of warm-up and 8 s measured, GraphQL then MCP for each pair. The ticket also asks for c1 throughput, so the temporary workload copied `one-core-c8-alone` with concurrency 1. These sequential measurements are more exposed to drift than the mixed latency pairs.
