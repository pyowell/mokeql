# As built: where H6's over-bound p99 goes, the engine's server-side total beside the connector's (#181)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 4 ("Connections"), and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H6. Ticket [#181](https://github.com/pyowell/mokeql/issues/181). Paul decided on #176 (Dec 10, 2026) to add the engine's server-side total to the fleet report and run the pair again once, before H6's backend-bound result is read ([#176's note](176-h6-against-the-run-at-the-bound.md), "Open for Paul", question 2). It builds on #176's paired run at the bound. A harness change only: no engine code, and H6's judge and verdict rule are unchanged. The run's report is [181-where-the-over-bound-p99-goes.json](181-where-the-over-bound-p99-goes.json), beside this note.

## What was built

In `crates/latency-harness/src/` (`stages.rs`, `open_loop.rs`, `fleet.rs`). Every figure is in µs.

| Part | What it does |
|---|---|
| The engine's server-side total less the connector | `StepStages::engine_server_us`: per traced request, the engine's root span (`/graphql`) less its connector round trip, then the step's percentiles. It is the same quantity as the per-request report's `engine_overhead_server`, now per step of the open loop. It comes from the spans the engine already exports, so the engine is not touched. |
| Outside the root span | `StepStages::outside_server_us`: per traced request, the client's end to end less the root span. This covers the load generator, loopback, and the engine before its root span opens and after it closes (accepting, reading the request, writing). |
| The load generator's send lag | `StepReport::send_lag_us`: for every successful request, the time from its scheduled start to when the load generator began sending it. That is the harness's own lateness, or the session's previous request still being out, which is rare at about one request a minute per session. It is part of end to end, which is timed from the scheduled start. It is measured in the harness, and nothing is added per request in the engine. |
| The fleet's steps | `Point` carries the p50 and p99 of the root span (`server_total`), of `engine_server`, of `outside_server` and of `send_lag`, beside the connector's figures and end to end. |
| The levels | A level over the bound has six new paired ratios against the same step of the same round's run at the bound, in the same form as #176's `connector_p99_vs_at_bound_pct`: `engine_server_p50/p99_vs_at_bound_pct`, `outside_server_p50/p99_vs_at_bound_pct` and `send_lag_p50/p99_vs_at_bound_pct`. The levels at and over the bound also carry `time_per_round`: each round's p50 and p99 of end to end, the connector, the root span, `engine_server`, `outside_server` and the send lag. |
| The judge | Unchanged. `judge_at_bound`, `h6_status` and the verdict text read none of the new figures. |
| `fleet-rejudge` | Older reports have none of the new fields (each has a serde default) and re-judge to the verdicts they had: #176's report and #165's two. |
| The summary on stderr | Each level over the bound shows the new ratios after the judge's, marked "not judged", and the levels at and over the bound list each round's figures. |

The stage figures come from the traced requests: one in 20, about 920 per 100 % step and 80 to 100 per 10 % step. End to end and the send lag come from every successful request. Each figure is a percentile of a difference taken per request, so the figures do not add up: the p99 of `outside_server` is not end to end's p99 less the root span's.

## Tests

- `stages::tests::a_step_s_traces_split_end_to_end_at_the_root_span_and_the_connector`: two traces with roots of 1,000 and 1,500 µs and a 600 µs connector round trip each give `engine_server` 400 to 900 µs and `outside_server` 100 to 800 µs.
- `open_loop::tests::a_run_reports_each_step_and_its_sessions`: every step has `send_lag_us`, and its maximum is never more than end to end's.
- `fleet::tests::the_split_of_end_to_end_is_paired_with_the_run_at_the_bound_and_never_judged`: three pairs (pass, fail, backend-bound) give the same level statuses and the same H6 status, text and spread with and without the new figures. The six ratios come out as set (120 %, 400 %, 105 %, 120 %, 150 % and 150 %). `time_per_round` has each round's figures, at and over the bound, and none at the 10 % step, which has none.
- `fleet::tests::only_the_runs_at_and_over_the_bound_keep_each_round_s_split`: a one-node run with the figures gets no `time_per_round`; a run at the bound does.
- `fleet::tests::a_point_carries_where_its_step_s_time_went`: a step report's stages and send lag reach the `Point`, and a step with no stages has none of the stage figures.
- `fleet::tests::the_h6_report_of_176_is_judged_again_to_the_same_verdicts`: #176's committed report, re-judged, gives every verdict line "(same)". H6 stays backend-bound with the same text, at a median of 1,223.6 %. #165's re-judge test is unchanged and still passes.

No expectation changed.

## The run

| | |
|---|---|
| Command | `cargo xtask load-test -- --over-bound-at 1011 --rounds 3`, which runs #176's `latency-harness fleet --workload crates/latency-harness/workloads/fleet.json --bin-dir target/release --over-bound-at 1011 --rounds 3` with the open-files limit raised. It went through `.github/boat/run` on a boat large sandbox (8 vCPU, Linux x86-64), with #165's workload and layout: one node on core 0, HTTP/1.1, Postgres and ndc-postgres (pool of 50) on cores 2 to 5, the load generator on cores 6 and 7. |
| Build | The engine is `main` as merged at `4b931a5c` (after #176), with this branch's harness; this change has no engine code. One release build. The harness's clippy (`-D warnings`) and its 152 tests ran first on the same sandbox and passed. |
| Load | As #176. Per round, **at the bound**: 65,536 sessions at 919.1 req/s. **Over the bound**: 72,090 sessions at 1,011 req/s. Steps 10 % and 100 %, 20 s each, in the order at, over (round 1), over, at (round 2), at, over (round 3), each on a freshly started engine. |
| TIME_WAIT | Capped at 4,096 sockets (`net.ipv4.tcp_max_tw_buckets`), as in #167's and #176's runs. Every pass connected all the sessions it should. |
| Date and length | 2026-12-10; the fleet run 15.5 min, `cargo xtask load-test` with its build 18.4 min, the sandbox 21.4 min in all |
| Infrastructure failures | None. The run was made once and not repeated. |

## H6, as judged (unchanged rule)

| 100 % step | Round 1 | Round 2 | Round 3 | Median |
|---|---|---|---|---|
| Over the bound: connected / refused at connect / failed | 65,536 / 6,554 / 0 | 65,536 / 6,554 / 0 | 65,536 / 6,554 / 0 | |
| ... refused in the steps (10 % + 100 %) | 175 + 1,862 | 176 + 1,868 | 175 + 1,864 | |
| At the bound: connected / refused / failed | 65,536 / 0 / 0 | 65,536 / 0 / 0 | 65,536 / 0 / 0 | |
| Goodput, at / over (req/s) | 921.8 / 922.0 | 921.8 / 921.7 | 921.8 / 921.9 | |
| **Connected sessions' p99 over / at** | 705.6 % | 750.8 % | 58.2 % | **705.6 %** (1 of 3 within 105 %) |
| Connector p99 over / at | 265.9 % | 273.9 % | 28.8 % | 265.9 % |
| **H6** | | | | **backend-bound**, as in #176 |

No error, timeout or shed in any pass. Every extra session got the `503` with `connection_bound`.

## Where the over-bound p99 goes

The 100 % step, each round's over-bound run against the same round's run at the bound. Milliseconds unless marked; the ratio is over / at.

| p99 | Round 1, at / over | Round 2, at / over | Round 3, at / over | Median of over / at |
|---|---|---|---|---|
| End to end (the judge) | 5.31 / 37.45 | 4.21 / 31.63 | 98.40 / 57.29 | 705.6 % |
| Connector round trip | 3.31 / 8.81 | 2.14 / 5.87 | 37.91 / 10.93 | 265.9 % |
| The engine's root span (server-side total) | 3.85 / 9.07 | 2.36 / 6.71 | 38.33 / 11.53 | |
| **The root span less the connector (the engine's own time)** | **0.656 / 0.692** | **0.504 / 0.584** | **0.985 / 0.917** | **105.5 %** (105.5, 115.9, 93.1) |
| **Outside the root span** | **2.68 / 34.68** | **2.48 / 27.18** | **38.53 / 48.99** | **1,097.3 %** (1,292.3, 1,097.3, 127.1) |
| **... of which, from every request: the load generator's send lag** | **1.92 / 21.27** | **1.92 / 17.61** | **4.76 / 28.44** | **917.8 %** (1,105.0, 917.8, 597.2) |

| p50 | Round 1, at / over | Round 2, at / over | Round 3, at / over | Median of over / at |
|---|---|---|---|---|
| End to end | 2.66 / 4.24 | 2.22 / 3.18 | 3.74 / 7.27 | 159.4 % |
| Connector round trip | 1.16 / 1.66 | 0.86 / 1.28 | 1.81 / 2.42 | |
| The root span less the connector | 0.244 / 0.267 | 0.176 / 0.225 | 0.337 / 0.297 | 109.8 % |
| Outside the root span | 1.24 / 2.14 | 1.15 / 1.62 | 1.54 / 4.31 | 172.7 % |
| The load generator's send lag | 0.95 / 1.23 | 0.94 / 1.14 | 0.96 / 1.38 | 129.4 % |

**The engine's own time does not rise; most of the over-bound p99 cost is the load generator's.**

- **In the engine's request path, nothing moves.** Inside its root span, the engine's time less the connector round trip is 0.50 to 0.99 ms at p99 in both runs of every pair: +36 µs and +80 µs in rounds 1 and 2, and −68 µs in round 3 (median ratio 105.5 %). At p50 it is 0.18 to 0.34 ms (median 109.8 %). Turning about 93 connections a second away does not make the engine's request handling slower.
- **The cost is outside the root span, and most of it is the load generator sending late.** In the two clean pairs (rounds 1 and 2), the p99 rose by 32.1 and 27.4 ms end to end. Over the same pairs:
  - the time outside the root span rose by 32.0 and 24.7 ms;
  - the load generator's send lag alone rose by 19.3 and 15.7 ms, from 1.9 ms to 21.3 and 17.6 ms. That is the harness's own two cores falling behind their schedule while they also open, are refused on and close the refused sessions' connections;
  - the connector round trip rose by 5.5 and 3.7 ms.
  
  The figures come from different samples and do not add exactly, but the order is clear: the send lag is the largest single part.
- **What this run cannot place.** Two parts remain mixed.
  - About 9 to 13 ms at p99 of the time outside the root span is not the send lag. It is loopback, the harness reading responses late on its busy cores, or the engine before its root span opens (accepting and reading the request on core 0, which is also refusing connections). The spans do not reach that far.
  - The connector round trip rose by 2.7 times at p99 (by 3.7 to 5.5 ms), though the backend's load was the same: goodput was 921.7 to 922.0 req/s in all six runs, and the refused requests never reach the connector. The engine times that round trip on its one core, so a connector response that waits while the core accepts and refuses connections shows up there, and not in the engine's time less the connector. H6's backend-bound label rests on that rise, so it may still hide a cost of refusing connections on the node's core. It is a few milliseconds, against the 16 to 19 ms of the send lag.
- **Round 3's run at the bound was disturbed.** Its 100 % p99 was 98.4 ms, with the connector at 37.9 ms and the time outside the root span at 38.5 ms, while the engine's own time was 0.98 ms. Something stalled the backend and the client side together for about 38 ms; the figures do not say what. Its pair is the one round "within" (58.2 %), because of the baseline, not because of the run over the bound. The run was not repeated, as the ticket asks.
- **The 10 % step** shows the same thing more noisily: the send lag p99 is 377 % to 657 % of the run at the bound, and the time outside the root span 318 % to 583 %. The engine's own p99 of 80 to 100 traces is one or two requests, and swings from 73 % to 3,126 % (37.7 ms in round 1).
- **The send lag is about 1 ms at p50 even at the bound** (0.94 to 0.96 ms). That fits a tokio timer, which fires on a 1 ms tick, plus the harness's scheduling. It is in every open-loop end-to-end figure, in both runs of each pair, so it does not bias the ratios. It does make every absolute open-loop latency about 1 ms longer than the engine and the wire alone.

## Proposed next step (not started)

Take the load generator out of the pair, then look at the node.

1. Run the pair once more with the refused sessions sent by their own load-generator process pinned to a core of their own: core 1 is idle in a one-node run. Alternatively, give the harness more cores. If the connected sessions' send lag then stays at the run at the bound's, the end-to-end ratio shows what the node costs.
2. If the connector round trip or the time outside the root span still rises, profile one node over the bound (`perf` on core 0) to see what accepting, answering `503` and closing about 93 connections a second costs the engine's core.

## Proposed wording (for Paul; nothing changed in spec 02 or ADR 0020)

For spec 02's H6 "Checked by", after "paired within rounds":

> Beside the connected sessions' p99, the report gives the load generator's send lag, the engine's root span less the connector round trip, and the connector round trip, each paired the same way. A step whose send lag rose past 105 % of the run at the bound's is **not measured**: the load generator, not the node, fell behind. A step is backend-bound only when the connector's p99 rose and the send lag did not.

Under that wording, this run's H6 would be **not measured**, not backend-bound: the send lag p99 rose to 917.8 % of the run at the bound.

## Open for Paul

1. **Adopt a send-lag rule for H6?** The wording above makes a load generator that falls behind void the step, as an infrastructure limit. Today the judge calls this run backend-bound, because the connector's p99 also rose. Nothing was changed: the verdict stays what #176 built.
2. **Which next step, if any:** the pair with the refused sessions on a core of their own, a profile of one node over the bound, or both, in that order.
3. **The send lag's 1 ms floor.** Every open-loop latency includes about 1 ms of timer lateness at p50 (above). Timing the open loop from the send, or reporting the send lag beside every step, would remove it from the absolute figures. That would change what the north-star numbers mean, so it is Paul's call.
