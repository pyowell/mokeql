# As built: phase 5 measured performance

Under [ADR 0017](../../0017-revised-latency-budgets.md) for the
[phase 5 close-out](https://github.com/pyowell/mokeql/issues/238).
[Trimmed JSON by round](238-phase-5-check.json) · [Roadmap](../../../spec/15-roadmap.md) · [Revised scope](https://github.com/pyowell/mokeql/issues/1)

**Phase 5’s hit path and isolation checks pass on this workload.**
For both MCP and GraphQL, hits beat misses including fill at p50 and
p99 in every paired mix. Leave Invoice off by default. Cold fills cost
more, and the replay study recommended no shipped policy.

**Earlier targets remain open.** The isolated connector sample falls
below both limits but does not establish a consistent reduction. The c8 replay
shows a possible regression, and several MCP twins miss the required
win count. Large joins improved at both concurrencies. Across 592
unsampled runs, 756,480 measured requests succeeded with zero errors,
plus 19,680 measured requests in separate trace runs. The mixed twins
passed 320 row comparisons before timing.

## Hit path on Invoice

All three arms use main. Values are medians of client p50 / p99 in µs,
then medians of paired ratios. No policy is the shipped default.

| Frontend | Clients | No policy µs | Hit µs | Miss + fill µs | Hit / miss % | Hit / no policy % | Miss / no policy % |
|---|---:|---:|---:|---:|---:|---:|---:|
| MCP | 1 | 249.2 / 504.6 | 40.7 / 80.2 | 275.3 / 526.1 | 14.8 / 14.7 | 16.5 / 16.9 | 109.8 / 110.5 |
| MCP | 8 | 382.6 / 778.0 | 247.8 / 469.0 | 496.9 / 1,266.5 | 52.2 / 38.2 | 65.9 / 60.7 | 125.8 / 151.3 |
| GraphQL | 1 | 338.5 / 613.9 | 46.3 / 88.0 | 362.9 / 668.3 | 11.2 / 13.7 | 12.5 / 14.9 | 107.3 / 105.6 |
| GraphQL | 8 | 649.4 / 1,497.6 | 246.1 / 526.6 | 826.1 / 1,762.4 | 29.8 / 31.3 | 38.8 / 36.1 | 124.0 / 119.6 |

All 48 hit runs recorded 16 warm-up misses then 1,600 hits each.
All 48 forced-miss runs recorded 1,616 misses each including warm-up.
Counters showed no bypasses, coalesced fills or role labels. No-policy
runs had no result-cache counters. Against no policy the only mixed
loss was MCP c8 p50 in round 5 (356.8 vs 332.1 µs). Individual operations
varied more. MCP lookup c8 p99 in round 11 reached 197.4% of no policy.
All four operations’ median hit ratios beat both alternatives at both
percentiles on each frontend and profile.

The earlier [MCP Invoice check](../../0008/as-built/236-mcp-result-cache.md)
measured 38.8 / 75.8 µs on c1 hits. The [GraphQL check](../../0008/as-built/237-graphql-result-cache.md)
measured 52.8 / 110 µs on an album lookup. Use the paired Invoice arms
above for the comparison. Revisit a policy only with an observed reuse
rate and a decision about stale totals. Profile fill cost under contention
before recommending it for low-reuse traffic.

## No-policy comparison with phase 4

The comparison build is [phase 4](https://github.com/pyowell/mokeql/commit/9d4d7e8e5fc9be81828be28475594394ad79de7f)
(`9d4d7e8e5fc9be81828be28475594394ad79de7f`). The candidate is
[main at start](https://github.com/pyowell/mokeql/commit/51021abd5af41907f16ff310ff05dc28aecfe6a0)
(`51021abd5af41907f16ff310ff05dc28aecfe6a0`). Neither arm has a
CachePolicy. A and B both run that exact main binary.

Each cell gives p50 / p99. Times are medians of per-run client
percentiles in µs, from first request byte to last response byte.
Percentages are medians of ratios **within rounds**. Below 100% favors
the numerator. The [harness comparison](../../../../crates/latency-harness/src/compare.rs)
flags a profile above 105% at either percentile. The same screen on
replay and individual operations is descriptive.

| Workload | Clients | Phase 4 µs | Main µs | Main / phase 4 % | B / A % |
|---|---:|---:|---:|---:|---:|
| Chinook | 1 | 588.3 / 1158.3 | 583.8 / 1127.9 | 100.5 / 97.6 | 100.4 / 97.7 |
| Chinook | 8 | 604.1 / 1182.8 | 608 / 1203.7 | 104.5 / 99.1 | 96.9 / 102.8 |
| Unique | 1 | 770.2 / 1505.7 | 785 / 1517.5 | 99.4 / 104.2 | 100.1 / 100.8 |
| Unique | 8 | 1342.6 / 2634.3 | 1288.5 / 2326.9 | 94.9 / 89.2 | 99.3 / 98.6 |
| MCP twins | 1 | 477 / 1172.8 | 460.1 / 1119.9 | 96.8 / 95.4 | 96.9 / 98.8 |
| MCP twins | 8 | 664.2 / 1550.6 | 703 / 1600.9 | 102.2 / 101.7 | 101.2 / 100.4 |
| Remote joins | 1 | 816 / 1369.3 | 793.8 / 1342.1 | 99.8 / 100.5 | 106.4 / 102.5 |
| Remote joins | 8 | 1325.1 / 2414.7 | 1368.3 / 2534.4 | 101.4 / 104.7 | 103.4 / 105.7 |
| Large joins | 1 | 15456.1 / 76205.8 | 10643.2 / 50013.4 | 71.4 / 60.1 | 96.5 / 97.9 |
| Large joins | 8 | 87791.4 / 196444.9 | 43455.4 / 93281.4 | 50.1 / 48.6 | 103.9 / 96.8 |
| Replay | 1 | 105.3 / 547.7 | 97.5 / 544.3 | 93.1 / 96.3 | 98.5 / 97 |
| Replay | 8 | 237.4 / 829.5 | 266.1 / 884.3 | 111.2 / 106.2 | 105.9 / 101.4 |

**The c8 replay is a regression signal.** Main lost eight p50 pairs
and seven p99 pairs. Phase 4 first versus main first gave 113.3% versus
109.2% at p50 and 99.9% versus 106.6% at p99. The p50 increase spans
discovery, resource reads and calls. Even replacing main’s value by
the median of its three runs per round as a sensitivity check yields
109.7% / 106.8% against phase 4. The same-binary p50 control itself
crossed 105% and ranged from 61.2% to 155.7%. Phase 4 always occupied
an end position and main an inner position, so reversing order alone
cannot separate that effect. Keep the signal open. In the next approved
batch rotate all four positions, use longer samples, and split JWT,
queue and connector wait time before assigning a cause.

The [original replay](../../0008/as-built/235-cache-justification.md)
recommended leaving Invoice off. Every c1 run reproduced 147 projected
30-second hits out of 786 calls (18.7%). This models repeats within a
session. Production reuse and acceptable staleness remain unknown.

Chinook c8 illustrates the noise. Main / phase 4 p99 was 88.0% with
phase 4 first and 107.5% with main first. Even with identical binaries,
round 7 took 1,405.2 µs on A and 11,930.6 µs on B at p99. All five
queries on B exceeded 4 ms at p99 with zero errors. That stall needs
no code difference to occur. The unsampled requests cannot identify
where it happened. Small paired deltas cannot prove zero regression.

### Large joins

[Chunked fan-out](../../0027/as-built/233-chunked-fan-out.md) sends two
balanced halves above 512 distinct keys. Main won all six mixed c8 pairs
and five of six c1 p50 pairs, six of six at c1 p99. This agrees in
direction with the [final fan-out comparison](https://github.com/pyowell/mokeql/pull/244).
The 513-key boundary on the final code remains unmeasured.

| Keys | Clients | Phase 4 µs | Main µs | Main / phase 4 % | B / A % |
|---|---:|---:|---:|---:|---:|
| 1,000 | 1 | 7,608.6 / 13,766.7 | 5,872.9 / 9,665.6 | 79.3 / 73.2 | 96.3 / 92.4 |
| 10,000 | 1 | 59,384.2 / 86,782.9 | 34,531.0 / 51,396.8 | 60.3 / 59.2 | 97.8 / 97.1 |
| 1,000 | 8 | 49,064.4 / 104,472.9 | 19,089.9 / 47,836.0 | 41.5 / 42.4 | 105.9 / 108.5 |
| 10,000 | 8 | 128,133.4 / 231,104.9 | 71,722.7 / 94,812.7 | 58.4 / 41.3 | 102.2 / 98.9 |

## Earlier targets

[Phase 1’s sibling comparison](../../0005/as-built/80-parallel-sibling-remote-joins.md)
found 66.4% / 66.7% at c8 for three siblings against sequential execution.
Here both builds already parallelize siblings. The same shape moved
from 1,368.5 / 2,195.8 to 1,407.0 / 2,295.6 µs (101.0% / 104.7% paired,
control 104.1% / 111.1%). The nested tail reached 111.2% (control 107.6%).
The mix’s c8 p99 was 109.7% with phase 4 first and 95.0% in reverse.
Even the control tripped the screen on c1 p50 and c8 p99. Investigate
the nested shape separately with longer samples before changing the join
path. Chinook’s c8 reference tail also warrants a longer sample at
110.5% (control 93.3%). These are per-query observations, outside the
profile-level verdict.

The [destination check](../../0005/as-built/194-destination-check.md)
already missed stock-relative GraphQL c1 (mix 113.15% / 109.45%) and
passed c8 (63.85% / 66.11%). The present comparator includes all the
[phase 4 hardening](../../../audit.md#results-against-main). Dividing
today’s client times by historical stock figures across machines would
lose the pairing. No new stock comparison was authorized.

### Phase 2 tools/call vs GraphQL

Use the [shuffled order](143-mcp-twins-order.md) and
[row-checked twins](104-mcp-twins.md). Each ratio here compares MCP to
GraphQL **on the indicated build** in the same mixed run. A win is
strictly below 100%. Apply [spec 02](../../../spec/02-north-star-and-latency-budget.md#other-system-targets)
to rounds 1–5 and 6–10 separately. Four wins out of five are required
at each percentile. Win counts below are p50 / p99 for main.

| Query | Clients | Phase 4 % | Main % | Wins 1–5 | Wins 6–10 |
|---|---:|---:|---:|---:|---:|
| Album by ID | 1 | 92.0 / 91.2 | 90.0 / 90.9 | 5 / 4 | 5 / 5 |
| Albums with artist | 1 | 94.9 / 95.6 | 96.4 / 96.6 | 5 / 4 | 5 / 4 |
| 50 tracks | 1 | 92.9 / 91.3 | 92.8 / 94.9 | 5 / 3 | 5 / 4 |
| Tracks by album | 1 | 91.6 / 92.4 | 90.9 / 93.0 | 5 / 3 | 5 / 3 |
| Album by ID | 8 | 98.4 / 94.8 | 97.8 / 90.5 | 2 / 3 | 5 / 3 |
| Albums with artist | 8 | 101.7 / 97.5 | 99.1 / 96.9 | 3 / 4 | 3 / 3 |
| 50 tracks | 8 | 98.9 / 98.1 | 96.9 / 98.7 | 4 / 2 | 4 / 3 |
| Tracks by album | 8 | 99.3 / 96.7 | 95.6 / 98.2 | 3 / 3 | 5 / 3 |

Main won on all ten-round medians. Only the first two c1 pairs passed
both blocks. The previous destination check passed all c1 pairs and
only tracks by album at c8. Each request here gets about 150 samples per
round, making p99 roughly the second slowest. Repeat with longer shuffled
rounds and split connector time from time outside the root span before
attributing the misses. The two-level query still lacks a matching tool.

## Phase 3 connector overhead minus the database

Following the [transport measurement](../../0020/as-built/232-connector-transport.md),
collect engine and connector spans in Jaeger separately from the client
comparison. For each physical send follow parent IDs from `send_request`
through `request`, `/query`, `Execute query` and `Database request`.
Match the body read by the send’s parent. Compute
`send_request + read_response_body − Database request` **per send** before
ranking. The database span includes the driver and link. The residual
includes HTTP, scheduling, permit wait and connector work outside that
span. Exclude joined waits. Concurrent sends each contribute a sample.

Use `always_on`, 25 ms batch delay, one service name per run, 20 warm-ups
and alternating base/main order. Retain complete roots with matching
build, query and decode counts for sends plus joins. Sampled roots include
warm-up and twin checks. Jaeger can miss late exports when the engine
stops. The JSON records returned and complete counts. The isolated
`albums_artist_50` reference has four pairs of 800 measured requests.
The mixes have two pairs of 400 (60 for large joins). Counts sum physical
sends across rounds. Times are medians of run percentiles in µs.

| Mix | Clients | Sends before / after | Phase 4 µs | Main µs | Paired % |
|---|---:|---:|---:|---:|---:|
| Isolated reference | 1 | 3,258 / 3,238 | 233.5 / 631.5 | 233 / 639.5 | 98.3 / 95.1 |
| Chinook | 1 | 809 / 803 | 217.5 / 543.5 | 225.5 / 571.5 | 103.7 / 107.4 |
| Chinook | 8 | 205 / 225 | 316.5 / 3,354.5 | 310 / 4,235.5 | 98.1 / 144.2 |
| Unique | 1 | 799 / 837 | 283 / 924.5 | 247 / 604 | 88.0 / 75.2 |
| Unique | 8 | 663 / 735 | 483 / 3,657.5 | 541.5 / 3,366.5 | 112.8 / 93.0 |
| Remote joins | 1 | 2,469 / 2,442 | 211.5 / 754 | 204.5 / 681.5 | 96.9 / 90.5 |
| Remote joins | 8 | 1,460 / 1,719 | 459.5 / 4,043.5 | 506.5 / 6,592 | 111.0 / 162.5 |
| MCP twins | 1 | 837 / 829 | 196 / 564.5 | 221 / 772.5 | 112.7 / 137.2 |
| MCP twins | 8 | 308 / 406 | 379 / 6,451 | 391 / 3,261 | 104.8 / 51.0 |

The [300 / 1,000 µs budget](../../../spec/02-north-star-and-latency-budget.md#latency-budget-per-stage)
applies only to the isolated reference at c1. Both samples fall below
the limits, as did the earlier 233 / 601 µs sample. This four-pair
diagnostic leaves the formal five-run stage check unmeasured.
Main won two of four rounds at each
percentile. In rounds 2 and 3 it won p50 but lost p99. The other two
rounds reversed that pattern. **A consistent reduction remains unproven.**
No transport setting changed. For the c8 tails, profile permit wait,
connector queueing and time outside the connector separately with longer
paired traces and a traced control before considering transport changes.
The two-round mixes describe where to look. They cannot resolve small
changes and their absolute times include tracing overhead.

The four original mixes and reference yielded 18,897 complete roots
of 19,104 returned, with 22,042 sends. **Large-join overhead minus DB
is unmeasured.** All 640 returned large-join traces lacked the connector
chain. The collector started after the large stack. The connector was
configured for export and its service appeared in Jaeger, but the saved
traces cannot distinguish late export from disconnected traces. Start
the collector with the large stack and verify linked spans before the
next approved measurement. Replay’s Server-Timing includes database
time, so its minus-DB split is also unmeasured.

## Isolation on the measured tree

[Main on 51021ab](https://github.com/pyowell/mokeql/actions/runs/49164155941)
passed its [reuse check](../../../../.github/workflows/main.yml) and skipped
the duplicate test job. The [passing Checks log](https://github.com/pyowell/mokeql/actions/runs/49157932057/job/151231014119)
for `9f0ce32c951092bb089820824c2779ef454e06e8` records PASS for each
test below. The two commits have identical Git tree
`f17339f5428edf2cfdfed105844338f98fef6899`. The 3% instruction gate
including `iai_tier1` passed there. That comparison covers the GraphQL
cache change against its parent, not the cumulative phase 4 to 5 delta.

| Frontend | Role, tenant and other session variables | Forwarded headers |
|---|---|---|
| [MCP](../../../../crates/engine/tests/mcp_result_cache.rs) | `seeded_sessions_with_the_same_tenant_never_share_across_roles`, `even_an_unused_session_variable_partitions_entries_and_admin_can_bypass` | `remote_permission_hook_isolates_results_in_both_eras_and_modes`, `remote_include_varies_by_the_target_hooks_header`, `remote_permission_connector_presets_partition_even_without_declared_headers` |
| [GraphQL](../../../../crates/engine/tests/graphql_result_cache.rs) | `roles_tenants_and_unused_session_variables_partition_entries` | `remote_permissions_and_joins_isolate_rows_by_forwarded_header`, `remote_argument_presets_are_derived_even_with_empty_policy_headers`, `auth_webhook_baggage_reaching_a_remote_predicate_partitions_results` |

[ADR 0008](../../0008-caching-is-opt-in-and-guarded.md) still requires
per-model opt-in, the role and every session variable in the key, private
cache control, no errors or partial results stored, and full bypass with
`MOKEQL_CACHE=off`. [Role labels](../../0020/as-built/236-metrics-role-labels.md)
remain off by default.

## Scale and other unmeasured targets

**H1–H6 including H2a — unmeasured, needs fleet run (awaiting Paul's approval)**.
The [spec 02 workload](../../../spec/02-north-star-and-latency-budget.md#high-concurrency)
keeps result caching off. Short closed-loop c8 runs cannot establish
500,000 connected sessions at 50,000 requests/s, 105% tail and median
bounds, per-node capacity, idle RSS and growth, overload and recovery,
two-node scaling or behavior above the connection bound.

After approval, start with one Boat `large` and the existing
[fleet workload](../../../../crates/latency-harness/workloads/fleet.json).
Keep the report and step files before deleting the sandbox. The commands
below are a plan only.

```sh
.github/boat/starts-left --min 20 --wait 900
# In the approved large sandbox, from the pinned tree after setup
cargo xtask load-test -- --rounds 5 --sessions 50000 --step-seconds 60
```

This [runner](../../../../crates/latency-harness/src/fleet.rs) calibrates
one node and exercises up to two on one sandbox. Its fixture is GraphQL
only, and [flatness uses the light step](../../0020/as-built/168-flatness-against-the-light-step.md).
Use the GraphQL-only fallback for calibration while
`artists_albums_tracks` lacks a fifth MCP twin. Paul needs to decide
whether to use the four existing twins for the 20% MCP share or wait for
full coverage. Before claiming H1 directly, implement the agreed mix and distribute
distinct JWTs and generators over enough independently provisioned nodes
(ten at the 50,000-session / 5,000 requests/s floor). Pair a true
single-user reference each round, warm every connection then run steady
for 60 s and measure at least 300 s. Check 4/5 rounds, connector saturation
and [generator lag](../../0020/as-built/183-send-lag-rule-and-refused-sessions-apart.md)
before judging the engine. Agree the topology and cost with Paul first.

Also unmeasured here are stock-relative GraphQL latency and throughput,
tier 1 and serialization stage budgets, persisted queries, TCP idle gaps,
TLS and negotiated HTTP/2, MCP own time, isolated per-tool throughput,
synthetic tools/list flatness and throughput, catalog build, cold start,
hot reload, allocations and RSS. The [tools/list check](105-tools-list.md)
met 20 µs p50 but missed 10% flatness. The [decoded-call check](142-decoded-call-cache.md)
left the 20 / 60 µs c1 budget unresolved. Neither gets a new verdict here.

## How to reproduce the batch

On Dec 13, 2026, one Boat `large` ran the release engines, client and
synthetic Chinook stack. Build `mokeql` from each revision with
`cargo build --release --locked --bin mokeql`, save phase 4 under
`target/base`, then build `latency-harness` from main. The report includes
binary digests. Core 0 ran the engine, cores 1–7 ran everything else.
There was no compilation alongside measurement. Tier 1 caches, [request
coalescing](../../0018-request-coalescing-at-the-connector-client.md) and
the [64-send limit](../../0020/as-built/213-connector-limits.md) stayed at
their defaults.

For the first five [workloads](../../../../crates/latency-harness/workloads),
start the named Compose services once per dataset and pin them off core 0.
Use scratch copies without `stack.compose`. Keep `one-core-c1` and
`one-core-c8`, draws, order and twin checks. Use 128 warm-up and 1,200
measured requests for the small mixes, ten rounds. Switch to a fresh
database seeded by the large workload’s Compose file for the large
mix, retaining its 10 warm-up and 200 measured requests, six rounds.
The NDC v0.1 connector is pinned at `122d80f6c`.

```sh
h=target/release/latency-harness
"$h" bench --workload "$copy" --repeat "$rounds" --out "$test" \
  --variant base=target/base --variant main=target/release
"$h" bench --workload "$copy" --repeat "$rounds" --out "$control" \
  --variant a=target/release --variant b=target/release
"$h" compare --report "$test" --reference base --candidate main \
  --out "$comparison" --summary "$summary"
```

Each pair alternated order on fresh engines. The control pairs ran
separately immediately after the test pairs for each workload. They
show variation on the same machine and cannot correct an individual
round. No discarded slow rounds or gate changes.

### Replay and cache probes

Use the [replay fixture](../../../../crates/latency-harness/workloads/replay/mcp_agent_sessions.json)
on a fresh database with its NDC v0.2 service. Seed 235 generates 160
sessions, two roles crossed with two tenants, 1,656 requests including
786 tool calls. The c1 run checks each tool against its GraphQL twin
for every profile before timing.

```sh
"$h" bench --agent-sessions --repeat 10 --out "$replay" \
  --workload crates/latency-harness/workloads/replay/mcp_agent_sessions.json \
  --variant base=target/base --variant main=target/release \
  --variant a=target/release --variant b=target/release
```

The [replay command](../../../../crates/latency-harness/src/agent_sessions.rs)
is serial. For c8 a temporary Rust driver expanded the same seeded
`Replay::session` steps into eight lists by session index modulo eight.
It pinned each request to that session’s JWT user and preserved step order.
After the 52 warm-up requests, a barrier released eight concurrent
[load::run](../../../../crates/latency-harness/src/load.rs) calls, one
worker per list with one pass through its requests. Pool all successful
samples before computing nearest-rank percentiles. Both replay profiles
reversed all four arms on even rounds. c8 measures client latency only.
Its clients use the standard load generator’s request preparation and
error checks, without c1’s per-request miss cost model. Compare builds
within each profile.

For the cache probes use that same driver with one or eight workers
on main. Cycle lookup, first page, next page and count on MCP or their
GraphQL twins. Worker `i` at zero-based step `j` uses operation
`(j + i) % 4` and fixture profile `(floor(j / 4) + i) % 4`.
Warm the 16 combinations once, then send 1,600 requests divided evenly
among workers. Give each arm a fresh engine. Start with no policy,
hit, miss. Reverse even rounds and rotate the starting order left after
each pair for 12 rounds. The two policy arms append only this object
to Invoice’s subgraph in a temporary copy of the composed replay metadata.

```json
{"kind":"CachePolicy","version":"v1","definition":{"target":{"model":"Invoice"},"ttl":"30s","mode":"always","keyBy":{"headers":["x-mokeql-sample"]}}}
```

All requests carry the eight-digit header, constant zero except for
distinct values on every forced miss including warm-up. The full role
and session key remains mandatory. The driver and scratch files were
confined to the sandbox.
