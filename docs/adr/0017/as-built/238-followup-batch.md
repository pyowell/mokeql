# As built: Phase 5 follow-up batch

Under [ADR 0017](../../0017-revised-latency-budgets.md) for the
[Phase 5 close-out](https://github.com/pyowell/mokeql/issues/238).
[Previous check](238-phase-5-check.md) · [Raw rounds](238-followup-batch.json) ·
[Budget and pairing rules](../../../spec/02-north-star-and-latency-budget.md)

**The c8 replay regression is not confirmed, not explained.** The longer
replay flagged p99 twice, but the effect did not follow the build when
both executables were duplicated. Hits beat cold fills on the median.
Three of four twins passed at c1 and none at c8. **The absolute connector
budget comparison is inconclusive.** No reduction is established. Phase 3
stays open. Large joins now have linked database spans. The first split
occurs at 513 keys, with an unexplained c1 tail excess even below it.

Absolute times across the batch were often **2–9× slower** than in
[#251](238-phase-5-check.md). Main's c8 replay p50 doubled, its mixed
twins c8 p99 rose 6.4× and Phase 4's reference overhead p50 rose 8.8×.
The slowdown was uneven. GraphQL c1 hit p50 barely moved, while the
Phase 4 reference p99 rose nearly 13×. Use the paired rounds and
controls to assess differences within this batch.

## What was compared

One Boat `large`, December 13, 2026. Phase 4 was
`9d4d7e8e5fc9be81828be28475594394ad79de7f` (base). Main was
`702c801c5d19e05a5cebd50596f01fb5138e5be6`. A and B used the same
main executable. The [driver](../../../../crates/latency-harness/src/agent_sessions/probe.rs)
was committed first at `7f956f089ed98551c8c9a25ccce5cc2872115fee`.
Use separate target directories for the two locked release builds.
Core 0 ran each fresh engine. The client, collector, Postgres and
connector used cores 1–7. No builds overlapped measurement. Default
admission, connector limits, tier 1 caches and coalescing stayed on.

Pairs of numbers are p50 / p99. Client times in µs run from the first
request byte to the last response byte. Take nearest ranks over individual
samples, then the median of run percentiles. For comparisons take the
median of **within-round ratios**. A smaller time favors the numerator.
The harness screens for a ratio over 105% at either percentile. For
these diagnostics an excess also needs to persist across positions
and stand apart from the same-binary control before attributing it to
code. The [paired-latency issue](https://github.com/pyowell/mokeql/issues/222)
documents drift on this platform. The batch recorded 3,112,064
untraced and 83,744 traced measured requests with zero errors, excluding
preflights. No slow round was dropped.

**Five-round position bias.** With four arms and one left rotation
between rounds, round five repeats the opening order. Phase 4 ran first twice for twins and
boundary at both concurrencies and for reference and large joins at c1.
It ran last twice for reference and large joins at c8. Every five-round
Main / Phase 4 comparison below can therefore include a position effect.

## Session replay

[Raw replay rounds and positions](238-followup-batch.json) · `replay`, `long`, `confirm`, `cross`

| Sessions | Clients | Rounds | Phase 4 µs | Main µs | Main / Phase 4 % | B / A % |
|---:|---:|---:|---:|---:|---:|---:|
| 160 | 1 | 8 | 206.1 / 1,593.3 | 182.9 / 1,408.2 | 102.1 / 102.6 | 96.8 / 109.1 |
| 160 | 8 | 24 | 565.5 / 4,281.4 | 528.8 / 5,934.1 | 97.4 / 97.3 | 109.6 / 119.0 |
| 960 | 8 | 16 | 343.1 / 1,366.3 | 353.1 / 1,499.2 | 102.0 / 109.1 | 99.2 / 99.2 |
| 960 | 8 | 16 | 371.0 / 2,328.0 | 377.5 / 2,358.5 | 103.5 / 121.9 | 98.7 / 91.2 |
| 960 combined | 8 | 32 | 359.9 / 1,807.1 | 361.7 / 2,131.3 | 102.5 / 110.5 | 98.7 / 97.2 |

In the 160-session replay each c8 arm occupied each position six times. With Phase 4 in positions
1 through 4, the paired ratios were 78.9 / 78.9, 97.4 / 107.9,
103.8 / 112.2 and 98.2 / 97.0%. Main won 13 of 24 medians and 12 tails.
Replacing main by the median of all three identical copies in each round
gave 95.4 / 105.5%. Count was the one operation above 105% at c8
(96.9 / 122.9%, control 113.9 / 100.8%). Keep that tail under observation.

The earlier 111.2 / 106.2% falls inside this run's B/A range
(43.7–396.1 / 43.0–329.0%). That wide range is weak evidence of
numerical agreement. The seeded schedule reproduced 1,656 requests,
including 786 tool calls. Absolute times and the direction of the
paired median did not reproduce. Each engine recorded 1,544 verified
token hits and 164 misses including warm-up, with zero admissions
after waiting.

### Does the longer tail follow the executable?

Change only `sessions` to 960 for 10,038 requests per run. Start with
base, main, A, B for 16 rounds, then A, main, B, base for another 16
on a fresh replay stack. Apply the same reversal and rotation in both
blocks. In block 1 all three main copies trailed Phase 4 at p99
(main 109.1%, A 111.2%, B 103.4%). In block 2 only the `main` label
trailed (121.9%, A 98.1%, B 97.7%).

Across all 32 rounds main lost 24 tails. With main in positions
1–4 its p99 ratios were 118.5%, 100.7%, 105.6% and 123.7%.
However, main also measured 108.2% of A and 113.1% of B at p99.
A and B themselves measured 101.5% and 102.5% of Phase 4. Using
the median of all three main copies within each round gives
100.3 / 103.9% versus Phase 4.

For the final 16 rounds, exchange which binary the first two labels
launch and give each build two slots. Start in physical order Phase 4,
main, Phase 4, main, rotating as before. The JSON records the actual
builds as base, main, old and new. Main / base was 88.7 / 91.2% and
new / old was 107.8 / 95.1%. Even base / old, both Phase 4, was
122.2 / 126.7%. Divide the mean of the two main copies by the mean
of the two Phase 4 copies within each round and take the median.
The result is **99.5 / 100.1%**, eight wins in sixteen at each
percentile. The duplicated-build block itself was roughly three times
slower at p50 (main 1,108 µs versus 361.7 µs across the two earlier
blocks). Its p99 was 9,378.6 µs versus 2,131.3 µs. The changed conditions
limit what this comparison can rule out. The regression is **not
confirmed, not explained**. No runtime fix is proposed. Track this in the
[paired latency investigation](https://github.com/pyowell/mokeql/issues/222).

### Where the replay time went

[Raw replay traces](238-followup-batch.json) · `jwtcheck`, `jwt`

Three separate traced rounds per concurrency used the 160-session
fixture. JWT is the nested `jwt_authenticate_request` span within
authentication middleware. The /mcp root covers all methods. `with_db`
measures send plus body read for physical sends before checking database
linkage. The last column requires a linked database span. The traces
include warm-up. Do not add these percentiles or subtract
a server percentile from a client percentile.

| c | Arm | JWT µs | Auth µs | /mcp root µs | Sends / joins linked | `with_db` µs | Less DB µs |
|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | Phase 4 | 3 / 51 | 5 / 53 | 64 / 990 | 2,368 / 0 | 333 / 1,095 | 215 / 706 |
| 1 | Main | 4 / 72 | 6 / 76 | 93 / 1,207 | 2,289 / 0 | 441 / 1,205 | 285 / 797 |
| 1 | A | 3 / 56 | 5 / 59 | 80 / 1,073 | 2,282 / 0 | 379 / 1,122 | 247 / 710 |
| 1 | B | 4 / 78 | 6 / 84 | 98 / 1,660 | 2,314 / 0 | 445 / 1,663 | 286 / 1,066 |
| 8 | Phase 4 | 2 / 25 | 3 / 44 | 38 / 1,740 | 1,073 / 1,248 | 563 / 2,098 | 387 / 1,886 |
| 8 | Main | 3 / 40 | 4 / 42 | 48 / 1,857 | 1,028 / 1,270 | 633 / 2,223 | 467 / 1,970 |
| 8 | A | 2 / 30 | 3 / 35 | 39 / 1,694 | 953 / 1,303 | 610 / 2,476 | 465 / 1,947 |
| 8 | B | 2 / 37 | 4 / 43 | 49 / 2,301 | 1,008 / 1,266 | 675 / 3,192 | 480 / 2,049 |

The [admission counter](../../../../crates/admission/src/metrics.rs)
showed no queue entries ending in admission on any arm. There were no
request errors. JWT p99 rose 15 µs at c8 while the enclosing auth p99
fell 2 µs. The connector tail moved by more between identical binaries
than between builds. Time waiting to be scheduled outside the root
remains unmeasured. The traced replay has no per-request client/trace
join and cannot assign that time to the admission queue.

## Invoice hit path

[Raw cache arms and duplicate controls](238-followup-batch.json) · `cache`

Each arm ran twice back to back on fresh main processes. The times and
win counts use copy 0. The duplicate column independently pairs copy 1.
The last column gives the range of the duplicate hit/miss ratio divided
by the first ratio in the same round, in percent.

| Frontend | c | Plain µs | Hit µs | Miss + fill µs | Hit / miss % | Wins / 12 | Duplicate % | Control range % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| MCP | 1 | 491.7 / 1,325.8 | 58.2 / 134.9 | 483.7 / 1,189.7 | 10.8 / 10.6 | 12 / 12 | 10.8 / 10.5 | 76.3–157.7 / 31.3–259.9 |
| MCP | 8 | 967.0 / 4,496.2 | 361.3 / 2,068.2 | 1,017.8 / 3,892.9 | 35.4 / 53.3 | 12 / 10 | 36.3 / 52.6 | 36.5–377.9 / 14.1–175.3 |
| GraphQL | 1 | 542.2 / 1,313.5 | 46.6 / 92.5 | 633.8 / 1,884.5 | 8.0 / 7.2 | 12 / 12 | 6.6 / 5.7 | 52.6–175.5 / 49.9–335.0 |
| GraphQL | 8 | 928.6 / 3,022.4 | 249.9 / 836.0 | 838.8 / 2,690.5 | 25.1 / 27.4 | 12 / 12 | 24.4 / 27.3 | 69.2–141.9 / 37.6–209.9 |

The [previous check](238-phase-5-check.md#hit-path-on-invoice) measured
14.8 / 14.7% and 52.2 / 38.2% on MCP, 11.2 / 13.7% and 29.8 / 31.3%
on GraphQL (c1 then c8). Divide each previous ratio by the new ratio.
All eight quotients fall within the respective control ranges. Hits had
lower median times in both batches, but the MCP c8 controls alone span
14.1–377.9% across percentiles. These individual pairs give little
evidence about whether the median speedups agree.
MCP c8 hit p99 lost to fill in rounds 7 and 12, so the earlier perfect
win count did not repeat.

Every hit arm recorded 16 misses and 1,600 hits. Every forced-miss arm
recorded 1,616 misses. No bypass, coalesced fill or role label appeared.
Plain runs had no result-cache samples. Only the
[test fixture](../../../../crates/latency-harness/tests/fixtures/invoice-policy.json)
opts in. Keep Invoice without a shipped policy. The
[18.7% projection](../../0008/as-built/235-cache-justification.md)
is for within-session reuse, not a production hit rate.

## Shuffled MCP tools and GraphQL twins

[Raw twin runs and per-operation counts](238-followup-batch.json) · `twins`

Keep the [shuffled workload](../../../../crates/latency-harness/workloads/mcp_twins.json)
and the two mixed one-core profiles. Set 256 warm-up and 12,000 measured
requests. Run five rounds with base, main, A and B, rotating left once
per round. All 160 pre-run row comparisons passed. Each cell compares
tools/call with GraphQL **on the same build in the same round**. A
percentile passes with a median at most 100% and at least four of five
ratios strictly below 100% before rounding. Both percentiles must pass.

| Query | c | Phase 4 % | Main % | Main wins / 5 | A wins / 5 | B wins / 5 | Main result |
|---|---:|---:|---:|---:|---:|---:|---|
| Album by ID | 1 | 89.9 / 90.1 | 89.2 / 95.3 | 5 / 4 | 5 / 4 | 5 / 4 | Pass |
| Albums with artist | 1 | 93.8 / 98.5 | 94.6 / 91.5 | 5 / 3 | 5 / 3 | 5 / 2 | Miss |
| 50 tracks | 1 | 91.6 / 85.9 | 90.2 / 94.3 | 5 / 5 | 5 / 4 | 5 / 5 | Pass |
| Tracks by album | 1 | 89.0 / 90.0 | 90.3 / 95.9 | 5 / 4 | 5 / 4 | 5 / 4 | Pass |
| Album by ID | 8 | 97.5 / 107.3 | 97.1 / 97.6 | 3 / 3 | 5 / 3 | 3 / 5 | Miss |
| Albums with artist | 8 | 96.4 / 111.8 | 97.4 / 100.5 | 5 / 2 | 4 / 2 | 5 / 4 | Miss |
| 50 tracks | 8 | 98.6 / 98.7 | 102.1 / 96.1 | 2 / 3 | 4 / 2 | 5 / 3 | Miss |
| Tracks by album | 8 | 97.4 / 95.1 | 98.4 / 102.8 | 4 / 1 | 4 / 3 | 5 / 4 | Miss |

Three pairs passed at c1 and none at c8. Even the two identical
controls disagree at c8 on albums with artist and tracks by album.
See the [earlier twin-tail investigation](https://github.com/pyowell/mokeql/issues/197)
(closed as not planned). The whole mixed profile also crossed the
5% screen on main versus Phase 4, at 124.8 / 196.3% c1 and
106.6 / 113.3% c8. Controls were 109.0 / 125.4% and 105.5 / 126.6%.
Phase 4 ran first twice at both concurrencies. Position can affect these
cross-build ratios. The twin verdict compares requests within each run.

## Connector overhead on the reference query

[Raw trace runs and linkage checks](238-followup-batch.json) · `reference`, `refcheck`

| c | Phase 4 µs | Main µs | Main / Phase 4 % | A µs | B µs | B / A % | Main wins / 5 |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2,061 / 8,152 | 1,275 / 4,483 | 103.6 / 102.2 | 986 / 3,957 | 1,454 / 5,260 | 113.2 / 132.9 | 2 / 2 |
| 8 | 783 / 4,560 | 786 / 6,186 | 86.8 / 99.2 | 1,291 / 8,002 | 2,047 / 11,331 | 142.5 / 90.7 | 3 / 3 |

**The absolute c1 budget comparison is inconclusive.** Every main c1
run exceeded 300 / 1,000 µs on the isolated `albums_artist_50` query,
but the environment drifted substantially. [#251's four pairs](238-phase-5-check.md#phase-3-connector-overhead-minus-the-database)
measured 233.5 / 631.5 µs on Phase 4 and 233 / 639.5 µs on main.
The Phase 4 commit is identical across batches, though the recorded
[earlier](238-phase-5-check.json) and [current](238-followup-batch.json)
binary hashes differ. Even the fastest round here, round 1, took
477 / 1,446 µs on Phase 4 and 494 / 1,478 µs on main, roughly twice
the earlier times. Phase 4 database span p50 jumped from 258 µs to
1,287, 1,361, 1,310 and 1,351 µs over the five rounds. Subtracting
the span leaves HTTP and scheduling costs exposed to the same drift.
There is no published stage baseline for rescaling this residual.

**No reduction is established. Phase 3 stays open.** Phase 4 ran first
twice at c1 and last twice at c8, so position can bias Main / Phase 4.
Main's lower absolute c1 medians conceal two large wins and three losses.
Even B/A crossed 105%. At c8, where the budget does not apply, main
made 650 sends and joined 4,450 flights.
A repeated query at c8 exercises considerable coalescing.

Use the Chinook workload filtered to the reference, with 20 warm-up
and 1,000 measured requests per arm. Start Jaeger in the same Compose
project **before** starting the connector. Export both services to it,
with a distinct engine service name per arm and round, always-on sampling
and a 25 ms engine export delay. A preflight read after 1.5 s found
zero linked sends in 14 Phase 4 reference traces. Reading the same service
later found 14 complete roots with linked database spans. Main's preflight
returned 9 traces with 8 complete roots. Allow 6.2 s after each run
for reference and large-join exports. The replay diagnostic used 1.5 s and can miss late
spans. Retrieval counts include warm-ups and can include other endpoints.
The reference uses all complete roots, including up to 20 warm-ups
per 1,020 requests, so the five-run check approximates the warm tier 1
condition. A strictly warm-only trace distribution is unmeasured.
Stopping the engine can lose late exports.

Follow the [transport measurement](../../0020/as-built/232-connector-transport.md).
Within a trace, follow parent IDs from each physical `send_request` through
`request`, `/query`, `Execute query` to `Database request`. Match
`read_response_body` by the send's parent. Require one build, query
and decode per send or joined request and one body read per send.
Keep only complete chains for attribution. Subtract database duration
from send plus read **before** ranking. Each concurrent send contributes
one observation. Exclude joined waits. This measures work per send,
not wall time on the critical path. The database duration includes
driver and link. Tracing affects absolute times.

## Linked large joins

[Raw linkage probes and measured sends](238-followup-batch.json) · `largecheck`, `large`

The first large preflight had 14 roots without a linked send. The
connector logged a gRPC receive error, 9,612,717 bytes against a
4,194,304-byte maximum. This explains a failure in this batch. The
[previous missing traces](238-phase-5-check.md#phase-3-connector-overhead-minus-the-database)
cannot be diagnosed retroactively. In a scratch Compose override,
run the collector with `--collector.otlp.grpc.max-message-size=134217728`
and `--memory.max-traces=1800`. Set connector
`OTEL_BSP_MAX_EXPORT_BATCH_SIZE=16` and `OTEL_BSP_SCHEDULE_DELAY=100`.
Restart the collector first and check readiness. **Before timing**,
two warm-ups and twelve serial requests alternating 1,000 and 10,000
keys yielded all 28 linked sends on Phase 4 and all 42 on main.

Keep that stack. Use the [large mix](../../../../crates/latency-harness/workloads/remote_joins_large.json)
with 20 warm-ups and 100 measured requests per arm, five rounds.
For this and the traced reference, cycle base, main, A, B left by one
each round, continuing the rotation from c1 to c8. All 4,800 large
roots had complete chains, covering 8,517 sends.

| c | Arm | Sends / joins | Less DB µs | Transport µs | Connector less DB µs | Of which pool µs |
|---:|---|---:|---:|---:|---:|---:|
| 1 | Phase 4 | 1,200 / 0 | 4,638 / 68,914 | 1,855 / 7,832 | 2,571 / 65,902 | 23 / 67 |
| 1 | Main | 1,800 / 0 | 4,164 / 38,308 | 1,795 / 6,994 | 2,059 / 34,259 | 23 / 58 |
| 1 | A | 1,800 / 0 | 4,505 / 43,476 | 1,873 / 8,280 | 2,035 / 36,906 | 22 / 82 |
| 1 | B | 1,800 / 0 | 3,549 / 26,210 | 1,513 / 5,293 | 1,789 / 21,474 | 20 / 50 |
| 8 | Phase 4 | 815 / 385 | 45,816 / 397,290 | 28,776 / 357,081 | 4,905 / 72,112 | 23 / 70 |
| 8 | Main | 384 / 1,416 | 6,759 / 133,641 | 4,155 / 118,548 | 1,897 / 30,748 | 23 / 222 |
| 8 | A | 352 / 1,448 | 5,299 / 103,091 | 2,615 / 92,942 | 1,635 / 18,037 | 21 / 43 |
| 8 | B | 366 / 1,434 | 5,704 / 99,379 | 3,241 / 88,647 | 1,896 / 21,364 | 21 / 45 |

At c8 the [engine permit](../../0020/as-built/213-connector-limits.md)
has zero **contention wait** by construction. A single source releases
its permit before one or [two target sends](../../0027/as-built/233-chunked-fan-out.md).
Eight clients can hold at most 16 of 64 slots, with no other traffic.
Acquisition time itself is unmeasured. Transport is send plus body read
less the connector's outer request span. It includes that uncontested
acquisition, HTTP and scheduling. Connector time excludes the database
and includes the measured `Acquire connection` span. The transport
residual dominates the c8 tail. Pure wire time is unmeasured.

Paired less-DB ratios were 108.2 / 55.6% at c1 and 15.1 / 35.4% at c8,
with controls 82.3 / 88.3% and 121.1 / 95.9%. Phase 4 ran first twice
at c1 and last twice at c8. Position can bias both Main / Phase 4
ratios. Main shifts the mixture toward smaller sends and more joined
requests. This improvement in the
c8 mix does not establish a general connector reduction.

## The first split at 513 keys

[Raw client rounds and serial fan-out checks](238-followup-batch.json) ·
`edge`, `boundary511`, `boundary512`, `boundary513`, `boundary576`

Use four copies of the first large query with names and limits changed
to the key counts below. Keep rotation order, 32 warm-ups and 800
measured requests per arm. Run the same five-round variant rotation
as the twins. The seed has one distinct album per leading track.

| Keys | c | Phase 4 µs | Main µs | Main / Phase 4 % | B / A % |
|---:|---:|---:|---:|---:|---:|
| 511 | 1 | 6,985.6 / 10,535.5 | 8,751.5 / 15,273.5 | 104.0 / 122.4 | 109.5 / 106.9 |
| 512 | 1 | 7,012.5 / 10,836.1 | 9,133.0 / 14,223.4 | 110.0 / 125.6 | 109.8 / 100.6 |
| 513 | 1 | 6,754.7 / 10,653.8 | 7,932.3 / 13,721.2 | 94.9 / 105.3 | 109.5 / 96.6 |
| 576 | 1 | 7,428.1 / 11,039.1 | 7,740.7 / 13,855.2 | 89.1 / 119.4 | 107.2 / 99.0 |
| 511 | 8 | 17,232.5 / 44,212.1 | 18,846.5 / 45,313.5 | 86.3 / 100.2 | 94.7 / 110.0 |
| 512 | 8 | 18,005.9 / 35,465.6 | 17,301.2 / 40,014.7 | 89.6 / 96.6 | 92.1 / 96.8 |
| 513 | 8 | 17,912.1 / 36,312.6 | 16,825.9 / 33,169.0 | 79.8 / 97.4 | 95.0 / 85.6 |
| 576 | 8 | 18,336.4 / 42,641.9 | 17,085.6 / 37,431.1 | 74.8 / 87.8 | 90.6 / 103.1 |

**The c1 tail crosses the 105% screen at every size.** At 511, 512
and 576 keys, Main / Phase 4 p99 was 122.4%, 125.6% and 119.4% against
B/A controls of 106.9%, 100.6% and 99.0%. A and B also crossed 105%
against Phase 4 at all four sizes. Main lost all five 511-key tails.
At 512 keys p50 also crossed the screen (110.0%, control 109.8%).
Neither 511 nor 512 triggers a split, so chunking cannot explain those
losses. Phase 4 ran first twice at both concurrencies, leaving position
unbalanced. The excess is **not attributed, needs a balanced rerun**.
See [#222](https://github.com/pyowell/mokeql/issues/222).

At each size 14 serial roots per build linked to two sends on Phase 4.
Main linked to two sends at 511 and 512, three at 513 and 576, counting
the source. This verifies the [threshold](../../../../crates/execute/src/execute/remote_joins/chunks.rs)
on final code. Within main, 513 / 512 was 86.9 / 95.5% c1 and
93.8 / 107.8% c8. The median got faster in all five rounds at both
concurrencies. The c8 tail won only twice. Phase 4's corresponding
ratios were 99.0 / 98.3% and 99.5 / 101.1%. Main without chunking
at identical key counts is **unmeasured**. The workload has no switch
for the internal constant. Phase 4 includes other differences, and
neighboring sizes change the row count. These runs do not establish
an optimal cutoff.

## Reproducing the comparisons

On demand on Boat, build each engine with
`cargo build --release --locked --bin mokeql` in its own target directory
and build `latency-harness` at the driver commit. For the commands below
`$base` and `$main` are the directories with the two executables, `$h`
is the release harness and `$w` is `crates/latency-harness/workloads`.
Start each dataset's Compose services once, pinned off the engine core.
Use scratch copies of the workload without `stack.compose` when sharing
that stack across commands. Start with the replay's v0.2 connector.
Use fresh Postgres data for the v0.1 reference and twins, then the
[large seed](../../../../crates/latency-harness/workloads/remote_joins_large/keys.sql)
for the join measurements. Binary and image identifiers are in the JSON.

```sh
jq 'del(.stack.compose)' "$w/replay/mcp_agent_sessions.json" > target/replay-input.json
"$h" bench --agent-sessions --workload target/replay-input.json \
  --probe replay --clients 8 --repeat 24 --out target/replay.json \
  --variant base="$base" --variant main="$main" --variant a="$main" --variant b="$main"
"$h" bench --agent-sessions --workload target/replay-input.json \
  --probe mcp-hit --clients 8 --out target/hits.json \
  --variant main="$main" --variant control="$main"
```

The replay validates all 16 tool/profile combinations against their
GraphQL twins in 52 warm-up requests. Session index modulo clients
chooses a list. One worker per list starts at a barrier. The client
pools all successful samples. Reverse the four variants on even rounds
and rotate left after each pair. The probe also supports c1. The
original serial projection mode is unchanged.

For the cache experiment vary the second command over 1 and 8 clients,
`mcp` and `graphql`, with suffixes `-plain`, `-hit`, `-miss` in that
order. Reverse arm order on even rounds and rotate left after each pair
for twelve rounds, saving separate outputs. Worker i at step j uses
operation (j+i) mod 4 and profile (⌊j/4⌋+i) mod 4 for lookup, first page,
next page and count. Use 16 warm-ups, then 1,600 requests split evenly.
The miss arm varies the eight-digit sample header on every sending.

### Scope left open

H1–H6 including H2a and 500,000 sessions are **unmeasured, awaiting Paul's approval**.
No fleet work or `perf-full`. The [stock-relative c1 target](https://github.com/pyowell/mokeql/issues/196),
[isolated tool throughput](https://github.com/pyowell/mokeql/issues/199)
and [tools/list flatness](https://github.com/pyowell/mokeql/issues/149)
were unmeasured. The first two tickets are closed as not planned.
The fifth twin, other stage budgets, idle transport, TLS, metadata scale,
memory, allocations and production cache reuse remain unmeasured here.
The [instruction-count variability](https://github.com/pyowell/mokeql/issues/231)
is separate from wall-clock drift. The 3% instruction gate, zero-reading
guard, [cache safeguards](../../0008-caching-is-opt-in-and-guarded.md)
and [isolation expectations](238-phase-5-check.md#isolation-on-the-measured-tree)
are unchanged. Paul retains the Phase 3 decision.
