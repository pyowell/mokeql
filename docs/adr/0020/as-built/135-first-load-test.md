# As built: the high-concurrency load test and its first run on main (#135)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section "Tests and measurement", and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s section "High concurrency" (targets H1 to H6). Ticket [#135](https://github.com/pyowell/mokeql/issues/135). It builds on [#134](https://github.com/pyowell/mokeql/issues/134)'s open loop ([as-built note](134-harness-open-loop-and-sessions.md)) and measures [#156](https://github.com/pyowell/mokeql/issues/156)'s verified-token cache ([as-built note](156-verified-token-cache.md)). No engine change. The run's report is [135-first-load-test.json](135-first-load-test.json), beside this note.

## The run

| | |
|---|---|
| Command | `cargo xtask perf-full` (`bench`, then `load-test`), on one boat large sandbox: 8 vCPU, 15.6 GiB, Linux x86-64 |
| Build | main at `cacd3e5` for the engine. The harness changes of this pull request were uncommitted on top, so the report says `engine_dirty: true`; no engine file differed. |
| Time | 2026-12-09, 03:20 to 07:10 UTC. The load test took 3 h 50 min, and `perf-full` 3 h 55 min with its `bench` step and the release build. |
| Scale | 50,000 sessions per node (H2a's floor), 72,090 for H6, and two nodes for H5. The 500,000 sessions of H1 were not run. One machine holds 50,000 to 100,000 connections, and a CI job gets one machine. That shortfall is an **infrastructure limit**, not a target result. |
| Node | One core (core 0, and core 1 for the second node), on the 8-core sandbox |
| Backend | Postgres 16 with PostGIS (`max_connections` 1000, `fsync` off) and ndc-postgres (NDC v0.1, pool of 50 connections), together on 4 cores |
| Load generator | `latency-harness` on 2 cores |
| Stated rate | 3,370 req/s per node: the closed loop's throughput at concurrency 64 (3,365.9 req/s, p50 19.4 ms, p99 24.8 ms, no errors) |
| Infrastructure failures | None: every run was made. Four run notes, under "What the verdicts left out" below. |

## The targets

Each target is judged on the median of the per-round ratios, with at least 4 of 5 rounds within it, as spec 02's "Paired" asks. **Backend-bound** means the connector round trip's p99 rose past 105 % of the single-user pass's: neither pass nor fail (spec 02).

| Target | Result | Measured | Spread across rounds | Proposed (spec 02 left as it is) |
|---|---|---|---|---|
| H1, fleet tail | **backend-bound** | Two nodes, 50,000 sessions (100,000 connections). The pair's C_rps is its first step, 674 req/s, where p50 was 74 % and p99 83 % of single-user. The pair's next step was backend-bound, so H5 is too. 500,000 sessions were not run (infrastructure). At C_conn 50,000 they need 10 nodes; at this run's C_rps, 50,000 req/s needs 50 such one-core nodes. | p99: 57 % to 365 % over 5 rounds, 4 within | Keep 105 %. Measure it with the backend and the load generator on machines of their own (question 1). |
| H2, flat to capacity | **pass** | One node, 50,000 sessions: flat to **C_rps = 1,011 req/s** (30 % of the stated rate), with p50 76 % and p99 95 % of single-user, no error and nothing shed. Broken at 40 % (1,348 req/s), backend-bound: p99 115 %, connector p99 113 %. The overload rounds started at the same 1,011 req/s and measured that step again: p99 108 % of single-user, 1 of 4 rounds within, with the connector at 103 %, so a fail there. The pass rests on the one-node rounds; the re-measure says C_rps sits right at the edge. | p99 at 30 %: 86 % to 125 %, 4 of 5 within. Each round's own C_rps: 40, 30, none, 30 and 50 % | Keep. Allow 20 s steps with a 5 s settle: 60 s steps and 300 s measured would take about 10 hours for 5 rounds. |
| H2a, capacity floor | **fail** | C_conn 50,000 (meets the floor); C_rps 1,011 req/s, short of 5,000. Spec 02: "a node below the floor fails H2a even if it is flat below its own capacity". The step that ended C_rps was backend-bound, so the engine's own capacity on one core may be higher; it is below the 3,366 req/s the closed loop saturates at, which is short of the floor too. | C_rps per round: 40, 30, none, 30 and 50 % | Keep 5,000 req/s, and state it per node type. Measured on one core: 1,011 req/s flat with a shared 4-core backend, and 3,366 req/s saturated in the closed loop. |
| H3, memory per session, HTTP/1.1 | **fail** | **30,234 B** per idle session (median), against 16,384. Growth after the steps: 9.9 % (within 10 %). | 30,145 to 30,264 B over 5 rounds | 32 KiB as the measured ceiling until connection buffers are cut (question 4) |
| H3, HTTP/2 | **fail** | **40,815 B** per idle session, against 32,768. Growth: 20.2 % (over 10 %). | 40,587 to 40,960 B over 5 rounds | 48 KiB, with the same condition |
| H3, verified-token cache full | (H3's figures) | HTTP/1.1: the full cache adds **33.1 MB at zero connections**, which is 663 B per session at 50,000 sessions. With it the H3 figure is 30,015 B in all (29,352 B above it), against 30,234 B by default: **−219 B**. HTTP/2: +36.6 MB at zero connections (761 B per session at 48,119 sessions), 39,154 B in all against 40,815 B: −1,661 B. Each is one run against the median of five, and lower than all five (30,145 B and 40,587 B the lowest): the cache's fixed cost, 663 and 761 B per session, is smaller than what the rest of a node's memory varies from one run to the next. | One run per HTTP version | — |
| H4 (a), queue within Q and W | **fail** | No admission queue on main (ADR 0020's admission control is not built). | — | Keep |
| H4 (b), 503 with Retry-After | **fail** | At 150 % and 200 % of C_rps: no `503`, and 33,152 requests timed out (30 s) at 200 %. | — | Keep |
| H4 (c), 503 within 1 ms | not measured | No `503` was sent. | — | Keep |
| H4 (d), admitted p99 within single-user + W | **backend-bound** | The worse of the 150 % and 200 % steps has a p99 8.19 s above single-user's (median of the rounds). The connector's p99 was 151 % of single-user's at 150 %, so this is backend-bound by spec 02's rule. With no admission queue, nothing would have held it to W either way. | −1.2 ms to 92 s over 4 rounds, 1 within | Keep |
| H4 (e), goodput at least 95 % of C_rps | pass | The lower step's goodput was 149 % of C_rps (median of the rounds). Two rounds collapsed at 200 % (timeouts and a p99 of 16 s and 92 s), but only round 2's goodput fell, to 41 % of C_rps; round 4's collapsed late in the step, at 192 %. | 41 % to 149 % over 5 rounds, 4 within | Keep |
| H4 (f), RSS within 110 % | pass | 101.5 % of RSS at C_rps (median of the rounds) | 100.4 % to 110.8 % over 5 rounds, 4 within | Keep |
| H4 (g), recovery within 5 s | **backend-bound** | Back at 50 % of C_rps, two rounds recovered: p99 from 5 s into the step was 49 % to 86 % of single-user. Two had not: p99 was 82 s and 23 s, with the connector's p99 45 times single-user's (median), so backend-bound. | 2 of 4 within | Keep |
| H5, two nodes scale 1.9× | **backend-bound** | Two nodes' C_rps 674 req/s against one node's 1,011 (0.67×). Broken at 20 % of the pair's stated rate, backend-bound: connector p99 144 %, with 12,653 requests timed out. Both nodes, the backend and the load generator (100,000 connections) share one machine. | Each round's own C_rps, one node: 40, 30, none, 30 and 50 %; two nodes: 10, 20, 10, none and 20 % | Keep; measure as H1 |
| H6, connection bound | **fail** | All 72,090 connected, none refused (main has no connection bound). The connected sessions' p99 was 172 % of single-user, with the connector at 188 %: backend-bound. | One run: p99 172 % of single-user | Keep |
| Plan cache ([#86](https://github.com/pyowell/mokeql/issues/86)) | not on main | [#87](https://github.com/pyowell/mokeql/issues/87) is not built: no hit ratio to report. | — | — |
| Coalescing ([#120](https://github.com/pyowell/mokeql/pull/120)) | not on main | Not merged: no joined share to report. | — | — |

## Degradation by concurrency level

**One node, HTTP/1.1, 50,000 connected sessions.** These are the medians of 5 rounds. "vs single-user" is the median of the per-round ratios, with the rounds within 105 % in brackets. "vs 10 %" compares p99 with the run's own first step. The single-user pass was p50 4.01 ms and p99 6.57 ms (medians).

| Step | Offered req/s | Goodput req/s | p50 / p99 ms | p50 / p99 vs single-user | p99 vs 10 % | Connector p99 vs single-user | Errors / shed | Result | Degraded? |
|---|---|---|---|---|---|---|---|---|---|
| 10 % | 337 | 331 | 3.29 / 5.80 | 83 % / 92 % (4) | 100 % | 78 % | 0 / 0 | pass | No |
| 20 % | 674 | 668 | 3.18 / 5.89 | 80 % / 94 % (4) | 101 % | 81 % | 0 / 0 | pass | No |
| 30 % | 1,011 | 1,008 | 3.21 / 6.29 | 76 % / 95 % (4) | 104 % | 91 % | 0 / 0 | pass | No |
| 40 % | 1,348 | 1,336 | 3.32 / 7.21 | 84 % / 115 % (2) | 132 % | 113 % | 0 / 0 | backend-bound | p99 latency, not throughput |
| 50 % | 1,685 | 1,677 | 3.80 / 10.35 | 96 % / 162 % (1) | 150 % | 164 % | 0 / 0 | backend-bound | p99 latency, not throughput |
| 60 % | 2,022 | 2,029 | 3.78 / 11.25 | 95 % / 179 % (0) | 194 % | 167 % | 0 / 0 | backend-bound | p99 latency, not throughput |
| 70 % | 2,359 | 2,353 | 4.24 / 273 | 102 % / 42× (0) | 50× | 17× | 80,296 / 0 | backend-bound | Both: timeouts |
| 80 % | 2,696 | 776 | 26 / 218,373 | 7× / 33,000× (0) | — | 140× | 155,157 / 0 | backend-bound | Collapse |
| 90 % | 3,033 | 269 | 240,863 / 287,967 | — | — | — | 258,564 / 0 | backend-bound | Collapse |
| 100 % | 3,370 | 517 | 234,569 / 274,825 | — | — | — | 288,914 / 0 | backend-bound | Collapse |

**Two nodes, 50,000 sessions, each sending to both nodes in turn (100,000 connections).** The 100 % of these steps is 6,740 req/s.

| Step | Offered req/s | Goodput req/s | p50 / p99 ms | p50 / p99 vs single-user | Connector p99 vs single-user | Errors / shed | Result | Degraded? |
|---|---|---|---|---|---|---|---|---|
| 10 % | 674 | 672 | 3.07 / 5.47 | 74 % / 83 % (4) | 91 % | 0 / 0 | pass | No |
| 20 % | 1,348 | 1,346 | 3.28 / 8.26 | 78 % / 125 % (2) | 144 % | 12,653 / 0 | backend-bound | p99 latency, and timeouts |
| 30 % | 2,022 | 1,272 | 3.65 / 15,295 | 103 % / 1,579× (0) | 317 % | 73,292 / 0 | backend-bound | Collapse |
| 40 % to 100 % | 2,696 to 6,740 | 6 to 1,001 | p50 up to 890 s | — | — | 160,323 to 595,477 a step / 0 | backend-bound | Collapse |

**One node, HTTP/2, 50,000 sessions.** At 50 % (1,685 req/s): goodput 1,674, p50 4.29 ms and p99 14.68 ms (100 % and 219 % of single-user), connector p99 209 %, and 29,865 timeouts. That is backend-bound, and it degraded in latency and errors. At 100 %: collapse, with goodput 59 req/s.

**Overload, at C_rps = 1,011 req/s, 50,000 sessions.** Ratios against single-user pair 4 rounds: round 5's single-user pass failed (see below). Its loaded run counts everywhere else: goodput, errors, RSS and H4 (e) and (f).

| Step | Offered req/s | Goodput req/s | p50 / p99 ms | p99 vs single-user | Connector p99 vs single-user | Errors / shed | Result |
|---|---|---|---|---|---|---|---|
| 100 % | 1,011 | 997 | 3.62 / 9.04 | 108 % (1 of 4) | 103 % | 0 / 0 | fail: the C_rps step again, just over |
| 150 % | 1,517 | 1,508 | 4.09 / 10.86 | 137 % (1 of 4) | 151 % | 0 / 0 | backend-bound |
| 200 % | 2,022 | 2,010 | 8.17 / 74.3 | 1,239× (1 of 4) | 1,362× | 33,152 / 0 | backend-bound: two rounds collapsed |
| 50 % | 506 | 503 | 4.03 / 8.63 | 2 of 4 recovered | 45× | 15,645 / 0 | backend-bound: two rounds still collapsed |

**Over the bound (H6), 72,090 sessions at 1,011 req/s.** Goodput 998 req/s, p50 4.01 ms and p99 11.4 ms (99 % and 172 % of single-user), connector p99 188 %, no error and nothing shed. That is backend-bound, and p99 latency degraded.

**Memory and caches by level.** These are the same steps, one node over HTTP/1.1. Memory per session is (RSS at the step's end − RSS at zero connections) ÷ 50,000.

| Step | RSS per session at the step's end | Tier 1 hits (ideal) | Verified-token hits, ideal | JWT span p50, must-miss / may-hit |
|---|---|---|---|---|
| 10 % | 30,207 B | 89.2 % (90.1 %) | 16.0 % | 24.8 / 7.1 µs |
| 20 % | 30,314 B | 89.2 % (89.9 %) | 20.5 % | 21.5 / 6.3 µs |
| 30 % | 30,435 B | 89.8 % (90.0 %) | 33.5 % | 21.1 / 6.1 µs |
| 40 % | 30,584 B | 90.1 % (89.9 %) | 42.1 % | 21.1 / 6.1 µs |
| 50 % | 30,586 B | 90.3 % (90.1 %) | 47.9 % | 20.8 / 6.0 µs |
| 60 % | 30,622 B | 90.0 % (90.0 %) | 53.5 % | 20.2 / 5.9 µs |
| 70 % | 31,222 B | 90.0 % (89.9 %) | 57.5 % | 19.8 / 5.9 µs |
| 80 % to 100 % | 34,631 to 34,931 B | 89.9 % to 90.2 % | 26.1 % to 52.1 % | 18.7 to 21.4 / 6.0 to 7.5 µs |

**The other passes**, the same columns, with the JWT stage of the latency budget (the `authentication_middleware` span, p50 / p99) and the requests refused with `503` (none anywhere: main sheds nothing). The two-node figures are node A's RSS over its 50,000 connections.

| Pass and step | RSS per session | Tier 1 hits (ideal) | Verified-token hits, ideal | JWT span p50, must-miss / may-hit | JWT stage p50 / p99 | Errors / refused |
|---|---|---|---|---|---|---|
| One node, HTTP/1.1, 10 % to 100 % | 30,207 to 34,931 B | as above | as above | as above | 24.1 to 34.7 / 84.5 to 128.4 µs | above / 0 |
| HTTP/2, 50 % | 42,897 B | 89.4 % (90.0 %) | 34.1 % | 20.8 / 6.2 µs | 28.5 / 90.1 µs | 29,865 / 0 |
| HTTP/2, 100 % | 48,434 B | 94.6 % (90.0 %) | 41.3 % | 23.3 / 6.4 µs | 24.7 / 99.5 µs | 330,721 / 0 |
| Two nodes, 10 % | 28,990 B | 89.0 % (89.8 %) | 8.9 % | 22.8 / 6.7 µs | 33.8 / 96.1 µs | 0 / 0 |
| Two nodes, 20 % | 29,480 B | 89.9 % (90.0 %) | 21.5 % | 21.9 / 6.5 µs | 31.3 / 101.1 µs | 12,653 / 0 |
| Two nodes, 30 % | 30,147 B | 89.5 % (89.9 %) | 32.9 % | 21.8 / 6.6 µs | 29.6 / 97.0 µs | 73,292 / 0 |
| Two nodes, 40 % to 100 % (collapse) | 31,414 to 33,029 B | 88.9 % to 100 % | 6.4 % to 28.7 % | 21.7 to 29.5 / 6.1 to 8.2 µs | 17.9 to 49.1 / 49.1 to 119.4 µs | 160,323 to 595,477 / 0 |
| Overload, 100 % | 30,381 B | 88.9 % (90.0 %) | 23.9 % | 22.1 / 6.4 µs | 31.1 / 109.2 µs | 0 / 0 |
| Overload, 150 % | 30,635 B | 90.0 % (90.1 %) | 44.0 % | 21.4 / 6.3 µs | 28.0 / 90.7 µs | 0 / 0 |
| Overload, 200 % | 30,815 B | 89.6 % (90.0 %) | 52.2 % | 21.4 / 6.5 µs | 28.1 / 126.3 µs | 33,152 / 0 |
| Overload, back to 50 % | 30,568 B | 88.3 % (90.0 %) | 43.1 % | 24.1 / 7.7 µs | 31.0 / 95.7 µs | 15,645 / 0 |
| Over the bound, 72,090 sessions | 28,071 B | 90.1 % (90.0 %) | 16.7 % | 22.3 / 6.7 µs | 32.1 / 157.0 µs | 0 / 0 |

In a collapse few requests are traced, so the hit figures of those steps rest on small samples (two nodes at 70 % and 80 %: tier 1 at 100 %).

- **Tier 1** hits what an unbounded cache would: 89 % to 90 % against an ideal of 90 %, the workload's 10 % of fresh values. Its cache is not the bottleneck at 50,000 sessions.
- **The verified-token cache serves hits.** A may-hit request's JWT span is 6 µs at p50, against 21 µs for a token verified in full. The share it can hit grows with the rate, since a session's gap shrinks below the 30 s lifetime. It is 16 % at 10 % and 58 % at 70 %. Its 32 MiB bound holds 22,944 of these tokens (the fill), fewer than the 50,000 sessions, so at the higher steps some may-hit requests are evicted misses. The engine counts no hits, so the actual ratio is not measured (question 3).

**What the verdicts left out** (the report's `run_notes`, which say what happened; the cause below is read from the error samples and the logs):

- Overload round 5: its single-user pass had 1,712 errors and no success, all "internal error" from the connector. It ran right after round 4's collapse, while the backend was still working off the abandoned requests. Round 5 is left out of every ratio against single-user (H4 (d) and (g), and the overload levels' ratios); its loaded run, minutes later and without an error, counts in the rest. The harness now runs such a pass again after 60 s (`fleet::RETRY_AFTER`).
- Overload round 3: its single-user pass had 36 connection errors ("Cannot assign requested address") among 1,676 successes.
- Overload round 5: 297 connection attempts failed and were made again; all 50,000 sessions connected.
- The HTTP/2 full-cache run: 1,881 of 50,000 sessions could not bind a source port ("Address already in use"). The previous run's connections were still in TIME_WAIT. Its figures are over the 48,119 sessions that connected. The harness now sets `SO_REUSEADDR` before binding.

## What this means

- **No degradation holds to 1,011 req/s with 50,000 sessions on one core.** At 10 % to 30 % of the stated rate, latency and throughput did not degrade against the single-user pass. Errors, shedding and memory per session stayed flat.
- **The first limit met was the backend.** From 40 % on, the connector's p99 rose with the engine's, so on this machine the engine's own flat capacity is not measured. It is at least 1,011 req/s per core, and below the 3,366 req/s the closed loop saturates at.
- **Past capacity, main collapses instead of shedding.** Requests queue without bound, time out after 30 s, and goodput falls to a tenth of the offered load. A collapse can outlast the overload: two of four rounds had not recovered 20 s after the load dropped to 50 %. That is H4 and H6: ADR 0020's admission control and connection bound are not built.
- **Memory per idle session is over the budget:** 30 KB on HTTP/1.1 is 1.8 times its 16 KiB, and 41 KB on HTTP/2 is 1.25 times its 32 KiB. 500,000 sessions over 10 nodes would hold 1.5 GB per node for idle connections alone. HTTP/2's figure grows 20 % after load, which is over the 10 % leak bound.
- **The verified-token cache adds its bound once per node, not per session.** 33.1 MB measured against its 32 MiB (33.6 MB) weighed bound, so the weigher's estimate holds within 2 %.
- **The single-user pass is slower than a lightly loaded step**: p50 about 20 % higher, and the connector and the JWT miss slower too. At about 0.1 requests in flight, the pinned cores idle between requests. So ratios against it start near 75 % to 90 %, and the 105 % gate is looser than it reads. The run's own 10 % step gives a second view (`p50_vs_first_pct`, `p99_vs_first_pct`): by it, the one-node p99 is flat to 30 % (104 %) and up 32 % at 40 % (question 2).

## Boat starts used

| Start | What |
|---|---|
| 1 | One boat large sandbox for the measurement: compile and test, a trial run, the full `cargo xtask perf-full`, and a first re-judge. Deleted after; `boat list` showed none of this ticket's sandboxes left. |
| 2 | `.github/boat/run` on a default sandbox: fmt, the brand check, clippy and the tests of `latency-harness` and `xtask`, and a second re-judge |
| 3 | `.github/boat/run`: `cargo xtask pr`, then the final re-judge below, on the same sandbox |
| 4 | The pull request's Checks run (one boat runner) |

The report was re-judged after the run with `latency-harness fleet-rejudge` (judging fixes below; no measured figure changed). The JSON beside this note is that re-judged report.

## How to run it, and only on demand

```text
cargo xtask load-test [-- latency-harness fleet arguments]
cargo xtask perf-full        # `bench`, then `load-test`
```

`cargo xtask load-test` builds `mokeql` and `latency-harness` in release, raises the open-files soft limit to the hard one, and runs `latency-harness fleet` on `crates/latency-harness/workloads/fleet.json`. It writes `target/bench/fleet-load-test.json` and keeps every run it is made of in `target/bench/fleet-load-test-logs/`. It is the second step of `cargo xtask perf-full` (`perf_full_steps` in `xtask/src/main.rs`), so the Perf workflow (`.github/workflows/perf-full.yml`, extended, not duplicated) runs it and uploads both. It exits non-zero only when a run could not be made (an **infrastructure failure**, listed apart in `infrastructure_failures`), or when the engine served nothing at all in the calibration (`engine_failures`: the engine's failure, never filed as infrastructure). A target that fails is in the report, never in the exit status. Before starting, it checks that the planned runs fit the harness's 64 run indexes (`draw::MAX_RUNS`): 8 per round and 5 more, so at most 7 rounds.

**On demand only.** The Perf workflow's triggers are unchanged: a pull request carrying the `perf-full` label (its job is skipped, before reaching a runner, on every pull request without it), a manual `workflow_dispatch`, and a pushed `v*` tag. Checks (`checks.yml`) runs no load test: `cargo xtask pr` has no step of `perf-full`. The workflow's timeout rose from 60 to 330 minutes for the load test's measured time. This pull request does not carry the label, and its Checks run is the proof that no load test ran on it.

## What a run does

The machine is split by cores (`fleet::layout`), on the 8 of a boat large sandbox:

| Part | Cores | What |
|---|---|---|
| Node A | 0 | One `mokeql`, pinned (`taskset`), port 3000 |
| Node B | 1 | A second `mokeql` for the two-node runs, port 3001 |
| Backend | 2 to 5 | Postgres 16 and ndc-postgres (NDC v0.1), from `docker-compose.yaml` |
| Load generator | 6 and 7 | `latency-harness`, every child run pinned there |

A **node is one core.** That makes one machine hold two nodes, their backend and the load generator, and it puts the node, not the backend, nearest its limit, as spec 02's "Node" asks. 500,000 sessions do not fit on one machine, so H1 is checked the way spec 02 allows for that case: H2 on one node and H5 on two, from which N follows.

**Why one machine.** The load test is built for the Perf workflow, whose job gets one boat runner. A sandbox cannot start other sandboxes: sandboxes run with `--no-env` and hold no boat login (`.github/boat/SECURITY-BOAT.md`), so the backend and the load generator cannot be moved to machines of their own from inside the run. Starting them from outside, from this Mac or a workflow with a boat token, is a different design with secrets in it; that is question 1.

**Backend sizing.** ndc-postgres with its pool at the configuration's default of 50 connections; Postgres with `max_connections` 1000 and `fsync` off; both on the 4 backend cores and sharing the sandbox's 15 GiB of memory. This is the most the sandbox has left after the nodes and the load generator. Spec 02 asks for a backend sized so it is not the bottleneck, and to repeat a backend-bound run with more backend capacity. This run did not: the ticket's budget was one batched run on one machine, and there were no cores left to give the backend. Each step where it was the bottleneck is labelled backend-bound, and question 1 asks how to give it more.

**Order of a run** (`latency-harness fleet`, `crates/latency-harness/src/fleet.rs`):

1. **Calibration.** A closed loop at concurrency 64 on node A (the workload's `single-user` profile, one user, 20 s). Its throughput, to 10 req/s, is a node's **stated rate**, the 100 % of every step.
2. **Five rounds** (spec 02 "Paired"). Each round makes three passes. Each pass starts its nodes afresh, runs a **single-user pass**, then the **loaded run**, then stops them:
   - one node, HTTP/1.1, 50,000 sessions, steps 10 % to 100 % of the stated rate (H2, H2a, H3);
   - one node, HTTP/2, 50,000 sessions, steps 50 % and 100 % (H3 on HTTP/2);
   - two nodes, 50,000 sessions each sending to both nodes in turn per request, steps 10 % to 100 % of twice the stated rate (H5, H1).
3. **Overload, five rounds** (H4): one node at the C_rps step 2 found, then 150 %, 200 % and back to 50 % of it.
4. **Over the bound, once** (H6): 72,090 sessions (ADR 0020's proposed bound of 65,536, plus 10 %) at C_rps.
5. **Verified-token cache full, once per HTTP version** (H3 again): the cache filled to its bound before the zero-connections reading.

Each run is a child `latency-harness run --open-loop`, so every figure below is one #134 already defines: latency from the scheduled start (no coordinated omission), `503` counted as **shed** and not as an error, a request over 30 s an **error**, RSS from `/proc/<pid>/smaps_rollup`.

**The single-user pass** is the loaded run's own mix: its 10 roles, its per-session variable values, its 90 % repeated and 10 % fresh values, from the same client. It sends 40 req/s from 200 sessions for 45 s, so about 0.1 requests are in flight. Spec 02 defines single-user as one session at concurrency 1. One session would send one role's rows only, whose sizes differ from the mix, so the ratios would compare different work. The run's reports name it plainly.

**Judging a step** (`fleet::judge`): each round's loaded p50 and p99 over the same round's single-user p50 and p99. A step **passes** when the median of the five ratios is at most 105 % and at least 4 rounds are at or under it, for both p50 and p99, with no error and nothing shed. Otherwise it is **backend-bound** when the connector round trip's p99 (`send_request` + `read_response_body` spans) rose above 105 % of the single-user pass's, and **fails** otherwise. C_rps is the top of the unbroken run of passing steps from 10 %.

**Hit ratios.** The engine counts no cache hits, so the run reads them from what it can see:

- **Tier 1 (normalized query):** from the `normalize` span of 1 traced request in 20: under 3 µs is a hit (`stages::TIER1_HIT_BELOW_NS`; a miss normalizes, 26.7 µs at #9's p50). Beside it, the **ideal** ratio: the share of requests whose (role, request, body) had already been sent to that node.
- **Verified-token cache:** a hit and a miss of an HS256 token are a few microseconds apart, too close to tell one trace from another. So the run splits the `decode_and_parse_jwt_claims` span by what the cache can hold: **must-miss** requests (the token's first use on the node, or its entry older than the cache's 30 s lifetime) against **may-hit** ones. A may-hit p50 well below the must-miss p50 shows the cache serving hits. The ratio given is the **ideal**: the share of may-hit requests, which a cache with no byte bound would serve. At 50,000 sessions the cache's 32 MiB bound holds about 23,000 of these tokens (the fill below), so the actual ratio is at most the ideal one.
- **Plan cache ([#86](https://github.com/pyowell/mokeql/issues/86), [#87](https://github.com/pyowell/mokeql/issues/87)) and request coalescing ([#120](https://github.com/pyowell/mokeql/pull/120)):** not on main, so not measured. Spec 02 asks for each one's hit or joined share "where they are built"; the first run after they merge gives it.

**Filling the verified-token cache** (`--fill-token-cache`): after the warm-up and before the zero-connections reading, the run signs tokens for sessions past the run's own and sends each once, 32 connections at a time, until their weights (256 bytes + 4 per token byte, `verified_token_cache.rs`) would pass the 32 MiB bound (`DEFAULT_MAX_BYTES`). The zero-connections reading then holds the full cache, so H3's per-session figure, which subtracts it, leaves the cache out. The report therefore gives the cache's cost both ways: its extra RSS at zero connections, spread over the sessions, and the per-session figure above it.

**Re-judging** (`latency-harness fleet-rejudge --report <file>`) reads a `fleet` report and derives everything it judges again from the runs it holds: levels, H3 with the cache full, the targets and the notes. It writes the report back. These rules changed after the run, before this note:

- A capacity short of its target that ended on a backend-bound step is **backend-bound**, not a failure (H5, and H1 through H5). The run's own summary had called them failures. H2a is the exception: spec 02 says "a node below the floor fails H2a even if it is flat below its own capacity", so it fails, and its text says the step that ended C_rps was backend-bound.
- H4 (d) and (g), latency targets, take spec 02's backend-bound rule: missed while the connector's p99 was past 105 % of single-user's, they are backend-bound.
- H4 (d), (e) and (f) need the median and at least 4 rounds within, like every paired figure; (e) is now judged per round, not on the levels' medians.
- The verified-token hit share is read from the must-miss and may-hit split above. A fixed 3 µs threshold had read every request as a miss.
- The spreads of H2a, H5 and H6 give each round's own C_rps, or H6's one run.

## Deviations from spec 02

| Spec 02 | This run | Why |
|---|---|---|
| Single-user: one session at concurrency 1 | The loaded mix at about 0.1 requests in flight | Same work as the loaded run; see "The single-user pass" above |
| Steps of 60 s; 300 s measured | Steps of 20 s; the requests from 5 s into a step are kept apart for H4 (g) | Five paired rounds on one sandbox in 4 hours |
| Steps to 100 % of C_rps, then H4 past it | One-node and two-node steps to 100 % of the stated rate (the closed loop's saturation); H4 at 100 %, 150 %, 200 % and 50 % of the C_rps found | C_rps is unknown before the steps find it |
| C_conn: the most sessions at which C_rps passes | 50,000, the floor, plus the H6 run at 72,090 | The time budget: each extra level of sessions is another set of rounds |
| 500,000 sessions over N nodes | H2 on one node and H5 on two (spec 02 H1's "Checked by") | Infrastructure: one machine per CI job |
| H5: two nodes behind a round-robin balancer | No balancer: each session holds a connection to both nodes, and the load generator sends the run's requests to them in turn | The same per-request round robin without another process on the 8 cores; a balancer's own latency is left out |
| A backend that is not the bottleneck | 4 cores shared with nothing else on the machine | The rest of an 8-core machine. The run labels each step where it was the bottleneck. |

## Questions for Paul

1. **Where to run H1 and H5 at scale.** On one machine the backend saturated from 1,348 req/s, and two nodes, the backend and the load generator share 8 cores. Spec 02 says to repeat a backend-bound run with more backend capacity. That needs the backend, and perhaps the load generator, on their own sandboxes, which the CI runner cannot start, or a larger machine type. Which do you want?
2. **The single-user baseline.** Keep it as built (the loaded mix at about 0.1 in flight, 20 % slower than the 10 % step), or judge flatness against the run's 10 % step, which the report now gives beside it?
3. **The verified-token cache's default bound.** 32 MiB holds about 23,000 of these tokens. A node at C_conn 50,000 sends up to 58 % of its requests with a token it verified in the last 30 s. Raise the default bound to hold C_conn tokens (about 73 MB here)? Or add a hit counter or a span attribute so the actual ratio can be measured (an engine change, so not here)?
4. **H3's budget.** 16 and 32 KiB were set before any measurement; main holds 30 and 41 KB. Keep the budget and treat the gap as work for ADR 0020, or revise it to the measured ceiling?
