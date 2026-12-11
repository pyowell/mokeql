# As built: H6's send-lag rule, the send lag at every step, and the refused sessions in their own process (#183)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 4 ("Connections"), and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H6. Ticket [#183](https://github.com/pyowell/mokeql/issues/183). It builds on [#181's note](181-where-the-over-bound-p99-goes.md), whose proposed wording Paul approved, and on [#176's paired run at the bound](176-h6-against-the-run-at-the-bound.md). A harness change only: no engine code. The run's report is [183-send-lag-rule-and-refused-sessions-apart.json](183-send-lag-rule-and-refused-sessions-apart.json), beside this note.

## What was built

In `crates/latency-harness/src/` (`fleet.rs`, `open_loop.rs`, `stub.rs`, `main.rs`). Every figure is in µs unless marked.

### (a) The send-lag rule

| Part | What it does |
|---|---|
| Spec 02 and ADR 0020 | #181's proposed wording, as Paul approved it, is in spec 02's H6 "Checked by" and in ADR 0020's "Tests and measurement". Nothing else in either changed, apart from this note's index line in ADR 0020. |
| The judge | `judge_at_bound` gives a step over the bound **not measured** when the median of its paired `send_lag_p99_vs_at_bound_pct` is past 105 % (`send_lag_rose`). Otherwise it judges as before: the connected sessions' p99 within 105 % passes; past it, the step is backend-bound only when the connector's p99 rose too, which now also requires that the send lag did not, since a step with a risen send lag is not measured. `h6_status` takes the last step's status, as before. |
| The verdict text | H6's text gives the send lag's paired ratio at the last step (rounds within, median over and at), and says whether it voids the step. A report with no send lag (made before #181) says so: "the send-lag rule (#183) cannot apply: this report has no send lag paired with a run at the bound (made before #181)". The spread gives the send lag's ratio per round when there is one. |
| `fleet-rejudge` | Re-judges a committed report under the rule and prints each changed verdict. |

### (b) The send lag beside every step

| Part | What it does |
|---|---|
| Open-loop runs | Each step's line on stderr (`latency-harness run --open-loop`, `StepReport::summary`) gives the send lag p50 and p99 beside end to end's percentiles, or "no send lag". The report already carried `send_lag_us` per step (#181). |
| The fleet | Every level (light, one node, two nodes, HTTP/2, overload, at and over the bound) carries `send_lag_p50_us` and `send_lag_p99_us`, and its summary line gives them beside the p99 (`level_line`). |
| Timing | Unchanged: end to end is still timed from each request's scheduled start, so coordinated omission stays out. |
| The timer floor | Not changed (see "Proposed (not done)", item 4, below). |

### (c) The refused sessions in their own process

| Part | What it does |
|---|---|
| The split | `refused_apart`: in a one-node run over the bound, the sessions past the bound (6,554 of 72,090) and their share of the rate (91.9 of 1,011 req/s) go to a second load-generator process, pinned to core 1 (the second node's core, idle in a one-node run). The first process sends the 65,536 connected sessions at 919.1 req/s, from the same cores (6 and 7) and source addresses as the run at the bound. The second sends from a source address of its own, the next after the first process's. |
| Session numbers | `--first-session`: the second process's sessions are numbered from 65,536, so each session keeps the number, role and token it had in one process. |
| Starting together | `--lead DIR` and `--follow DIR`: the follower skips the warm-up and the token cache fill (the leader does both), waits until the leader has connected its sessions, then connects its own, which the engine refuses at the bound. It starts its steps at the leader's start, read from a file as wall-clock time. It reads no `/metrics`. |
| One record | `with_refused_apart` adds the second process's report into the run over the bound: sessions, rates, connections, refusals and each step's counts are summed. Latency, the send lag and the stages are the first process's, the connected sessions'. `RunRecord::refused_apart` says how the run was split, and `files` lists both reports. |
| Plan | `planned_runs` counts the extra process: 47 runs for 5 rounds (was 46). |

## Tests

- `fleet::tests::h6_is_not_measured_when_the_load_generator_fell_behind`: a pass, a fail and a backend-bound pair each become not measured when the send lag p99 rises to 150 %, with the verdict text and spread saying why. At exactly 105 % each keeps its status. A pair with no send lag stays backend-bound, and its text says the rule cannot apply.
- `fleet::tests::the_h6_report_of_181_is_judged_again_not_measured_by_the_send_lag_rule`: #181's committed report.
- `fleet::tests::the_h6_report_of_176_is_judged_again_to_the_same_verdicts` and #165's re-judge test: the same verdicts, with the rule's "cannot apply" text.
- `fleet::tests::every_level_gives_its_send_lag_in_the_report_and_the_summary`
- `fleet::tests::a_run_over_the_bound_sends_its_refused_sessions_apart_on_the_second_node_s_core`: 72,090 sessions at 1,011 req/s give 6,554 sessions at 91.9 req/s from 127.0.0.4 on core 1, and the connected run 919.1 req/s. Two nodes, the run at the bound and a run at or under the bound are not split. The second process's arguments.
- `fleet::tests::the_refused_sessions_run_is_added_into_the_run_over_the_bound`: the sums, H6 still judged on the connected sessions, and two reports with different steps refused.
- `open_loop::tests::a_run_that_follows_another_is_refused_past_its_bound_and_starts_with_it`: against the stub with a bound of 4 connections (`stub::Mode::Bound`, which answers `503` with `connection_bound` past it and closes), a leader of 4 sessions and a follower of 2 numbered from 4 run together. The leader connects all 4; every one of the follower's sessions and requests is refused; the follower warms nothing up and fills no token cache.
- `open_loop::tests::a_start_on_the_wall_clock_comes_back_to_the_same_instant`
- `open_loop::tests::a_step_s_summary_line_gives_its_send_lag`

## Changed expectations

Each is listed in the pull request too.

| Test | Was | Now | Why |
|---|---|---|---|
| #181's re-judge (new) | (#181 had no re-judge test) | Over the bound 10 %: fail → not measured. Over the bound 100 %: backend-bound → not measured. H6: backend-bound → not measured. | The send lag p99 rose to 917.8 % (100 %) and 598.1 % (10 %) of the run at the bound's. |
| `the_h6_report_of_176_is_judged_again_to_the_same_verdicts` | H6's text "... connector p99 ... of it; for reference ..." | The same, with "; the send-lag rule (#183) cannot apply: ... (made before #181)" before "for reference". Every verdict the same. | #176's report has no send lag. |
| #165's re-judge test | The text as before | The same verdicts; H6's text ends with the rule's "cannot apply" sentence. | #165's reports have no send lag. |
| `the_split_of_end_to_end_is_paired_with_the_run_at_the_bound_and_never_judged` (renamed `..._and_judges_nothing_in_105`) | The over-bound send lag (p50, p99) of the three pairs at (30, 75) against (20, 50), a p99 ratio of 150 %, and the judge reading none of the split | At (21, 52), a p99 ratio of 104 %: within the rule, so each pair keeps its status. The text gains the send-lag sentence and the spread its ratio. | Only the send lag p99 is now judged; at 150 % every pair would be not measured, which the new test above covers. |
| `planned_runs(5)` | 46 | 47 | The refused sessions' process is one more run per plan. |

## #165's, #176's and #181's reports, judged again

`fleet-rejudge` on the three committed reports, as the tests above check:

| Report | Before | Under the send-lag rule |
|---|---|---|
| #165 (both) | Their verdicts | The same verdicts. H6's text says the rule cannot apply: no send lag. |
| #176 | H6 backend-bound | **Backend-bound** (the same). The text says the rule cannot apply: no send lag. |
| #181 | Over the bound 10 %: fail; 100 %: backend-bound; H6 backend-bound | **Not measured** at both steps and for H6: the send lag p99 rose to 917.8 % (0 of 3 rounds within) at 100 %, and to 598.1 % at 10 %. |

## The run

| | |
|---|---|
| Command | `cargo xtask load-test -- --over-bound-at 1011 --rounds 3`, as #176 and #181: `latency-harness fleet --workload crates/latency-harness/workloads/fleet.json --bin-dir target/release --over-bound-at 1011 --rounds 3` with the open-files limit raised, through `.github/boat/run` on a boat large sandbox (8 vCPU, Linux x86-64). The layout of #165, #176 and #181: one node on core 0, HTTP/1.1, Postgres and ndc-postgres (pool of 50) on cores 2 to 5, the connected sessions' load generator on cores 6 and 7, and now the refused sessions' load generator on core 1. |
| Build | The engine is `main` as merged at `efa6f0a7` (after #181), with this branch's harness; this change has no engine code. One release build. |
| Load | As #176 and #181. Per round, **at the bound**: 65,536 sessions at 919.1 req/s. **Over the bound**: the same 65,536 at 919.1 req/s from cores 6 and 7 and 127.0.0.1 to .3, and 6,554 more at 91.9 req/s from core 1 and 127.0.0.4: 72,090 at 1,011 req/s. Steps 10 % and 100 %, 20 s each, in the order at, over (round 1), over, at (round 2), at, over (round 3), each on a freshly started engine. |
| TIME_WAIT | Capped at 4,096 sockets (`net.ipv4.tcp_max_tw_buckets`), as in #167's, #176's and #181's runs. Every pass connected all the sessions it should. |
| Date and length | 2026-12-11 (UTC); the fleet run 18.1 min, `cargo xtask load-test` with its build 21.7 min, the sandbox 22.7 min in all. |
| A first attempt (infrastructure) | The first run, on the sandbox that also ran the harness's clippy and tests and `cargo xtask pr`, left out the TIME_WAIT cap. Four of its six passes lost sessions at connect: the load generator could not bind its own client ports (`could not bind 127.0.0.1: Address already in use`), as in #167's first run. Over the bound, the refused sessions' process then took the free slots (403 to 1,728 sessions connected that should have been refused). Its figures are not comparable, and are not used. The measurement alone was run again once with the cap; nothing else was repeated. |
| Infrastructure failures | None in the run used. |

## H6, as judged (with the send-lag rule)

| 100 % step | Round 1 | Round 2 | Round 3 | Median |
|---|---|---|---|---|
| Over the bound: connected / refused at connect / failed | 65,536 / 6,554 / 0 | 65,536 / 6,554 / 0 | 65,536 / 6,554 / 0 | |
| ... refused in the steps (10 % + 100 %) | 175 + 1,864 | 175 + 1,864 | 175 + 1,864 | |
| At the bound: connected / refused / failed | 65,536 / 0 / 0 | 65,536 / 0 / 0 | 65,536 / 0 / 0 | |
| Goodput, at / over (req/s) | 921.4 / 921.8 | 921.8 / 921.8 | 921.8 / 921.8 | |
| **The load generator's send lag p99 over / at** | 69.5 % | 99.8 % | 100.1 % | **99.8 %** (3 of 3 within 105 %): the rule does not void the step |
| **Connected sessions' p99 over / at** | 2.4 % | 144.4 % | 94.0 % | **94.0 %** (2 of 3 within 105 %) |
| Connector p99 over / at | 2.7 % | 242.2 % | 91.3 % | 91.3 % |
| **H6** | | | | **Fail**: the median is within 105 %, but spec 02's "Paired" needs 4 of 5 rounds within, which is 3 of 3 here, and round 2 is not. The connector's median did not rise, so the step is not backend-bound. |

No error, timeout or shed over the bound. Every refused session's first request and every one of its requests in the steps got the `503` with `connection_bound` (the refused process: 0 connected, 0 errors, in every round). The 10 % step is backend-bound (p99 118.6 %, connector 220.5 %, send lag 98.9 %). The run at the bound shed 8 requests at 100 % in round 1 (below).

## Where the time goes, now that the load generator keeps up

The 100 % step, each round's over-bound run against the same round's run at the bound. Milliseconds; the ratio is over / at.

| p99 | Round 1, at / over | Round 2, at / over | Round 3, at / over | Median of over / at |
|---|---|---|---|---|
| End to end (the judge) | 462.09 / 10.98 | 9.26 / 13.38 | 11.01 / 10.35 | 94.0 % |
| Connector round trip | 277.42 / 7.62 | 6.29 / 15.23 | 6.91 / 6.31 | 91.3 % |
| The engine's root span | 278.14 / 7.95 | 6.66 / 15.79 | 7.38 / 6.62 | |
| **The root span less the connector (the engine's own time)** | **0.829 / 0.496** | **0.490 / 0.524** | **0.692 / 0.634** | **91.7 %** (59.8, 106.8, 91.7) |
| Outside the root span | 220.98 / 3.14 | 3.65 / 5.56 | 4.53 / 3.74 | 82.4 % (1.4, 152.4, 82.4) |
| **The load generator's send lag** | **2.80 / 1.95** | **1.97 / 1.97** | **1.97 / 1.97** | **99.8 %** (69.5, 99.8, 100.1) |

| p50 | Round 1, at / over | Round 2, at / over | Round 3, at / over | Median of over / at |
|---|---|---|---|---|
| End to end | 6.44 / 4.04 | 4.13 / 4.01 | 4.42 / 4.29 | 97.1 % |
| Connector round trip | 3.90 / 2.39 | 2.44 / 2.32 | 2.49 / 2.38 | |
| The root span less the connector | 0.485 / 0.282 | 0.248 / 0.288 | 0.386 / 0.358 | 92.7 % |
| Outside the root span | 2.19 / 1.35 | 1.34 / 1.43 | 1.58 / 1.54 | 97.1 % |
| The load generator's send lag | 0.978 / 0.938 | 0.937 / 0.956 | 0.945 / 0.938 | 99.3 % |

- **The load generator is out of the pair.** With the refused sessions sent from core 1, the connected sessions' send lag over the bound is the run at the bound's: 1.95 to 1.97 ms at p99 against 1.97 to 2.80 ms. In #181, with every session in one process on cores 6 and 7, it was 17.6 to 28.4 ms against 1.9 to 4.8 ms. The over-bound p99 fell with it, from 31.6 to 57.3 ms in #181 to 10.4 to 13.4 ms here.
- **The engine's own time does not rise.** The root span less the connector is 0.50 to 0.83 ms at p99 in all six runs, with a median of 91.7 % over / at. The ticket's condition for a profile is the engine's own time or the connector's p99 past 105 % with the send lag within it. On the medians neither rose (91.7 % and 91.3 %), so no profile was run.
- **Round 2 is the round past 105 %.** Its connector p99 was 15.2 ms over the bound against 6.3 ms at it (242.2 %), and the time outside the root span 5.6 against 3.7 ms (152.4 %). The engine's own time rose by 34 µs (106.8 %), and the send lag stayed flat (99.8 %). The p50s barely moved (97.1 % end to end). One round in three is not enough to say whether refusing about 93 connections a second on the node's core slows its connector round trips, or whether the backend was slow in that window. Round 3's connector p99 over the bound was lower than at the bound (91.3 %).
- **Round 1's run at the bound stalled.** Its 100 % p99 was 462.1 ms, with the connector at 277.4 ms and the time outside the root span at 221.0 ms, and it shed 8 requests, while the engine's own time was 0.83 ms. #181's round 3 had a smaller stall of the same shape (98.4 ms). That pair counts as within (2.4 %) because of its baseline, not because of the run over the bound.
- **The runs at the bound are slower than #181's.** p99 9.3 to 11.0 ms in rounds 2 and 3, against 4.2 to 5.3 ms in #181, on another sandbox of the same type with the same layout and build of the engine. The send lag at the bound is the same (about 1.97 ms). Most of the difference is the connector round trip (6.3 to 6.9 ms against 2.1 to 3.3 ms). The figures do not say why.

## Verdict

H6 is **not met** as judged: the report says fail, on the rounds within (2 of 3), with a median of 94.0 %. It is not "not measured": the send-lag rule does not apply, since the send lag stayed within 105 % in every round. The engine shows no cost over the bound on the medians, so, as the ticket asks, no profile was made, and this note stops there. Whether round 2 is the node's cost or noise is the open question below.

## Proposed (not done)

1. **The TIME_WAIT cap in the tool** ([#184](https://github.com/pyowell/mokeql/issues/184)). `cargo xtask load-test` (or `fleet`) should set `net.ipv4.tcp_max_tw_buckets` itself, or refuse to start without it. Every H6 run so far has needed it, and a run without it loses sessions. Also, a session the load generator could not bind a port for is the load generator's failure, not the engine's. The fleet should report it as an infrastructure failure, not as a failed session in H6's text.
2. **A profile of one node over the bound, if Paul wants round 2 settled.** `perf` on core 0 over the 100 % step of one over-bound run, as the ticket describes. The batched script of this ticket already does it when the medians call for it; run alone, it is one boat start.
3. **More rounds for H6.** With 3 rounds, spec 02's "4 of 5 within" means every round, and one stall in a run at the bound or over it decides the verdict. Five rounds, the spec's own count, would let one round be noisy. That is about 30 min of fleet time on a boat large sandbox.
4. **The timer floor (part b) is not changed.** The send lag is about 0.94 to 0.98 ms at p50 at and over the bound alike: tokio's timer fires on a 1 ms tick. A finer timer would mean spinning on the load generator's two cores with 65,536 sessions to schedule. That is not cheap, and it would take cores from the sessions it measures. Because the floor is in both runs of every pair, it does not move H6's ratios. It does add about 1 ms to every absolute open-loop latency, and the send lag is now reported beside every step so that it can be read off.
5. **Smaller harness follow-ups from the review.**
   - The follower does not warn if it reads the leader's start after that moment has passed. In this run it connected in 0.6 to 0.9 s, inside the leader's 5 s idle wait.
   - `with_refused_apart` does not merge `shed_reasons`. H6 does not read it, and the refused process was never shed.
   - The judge gives "not measured" for a step whose send lag rose before it looks at errors or sheds, as the approved wording reads. A step with errors and a risen send lag is not measured, not a fail. `h6_status` still fails a bad bound (refusals, failures) first.

## Open for Paul

1. **H6's verdict.** The send lag is now flat, the median is 94.0 % and the engine's own time does not rise, but round 2 is at 144.4 % (its connector at 242.2 %), so H6 fails on spec 02's rounds within. Should the next step be:
   - the profile of one node over the bound (Proposed 2);
   - five rounds (Proposed 3);
   - or both?
   Nothing was decided here.
2. **The TIME_WAIT cap and bind failures in the tool** (Proposed 1): a harness change for a later ticket?
