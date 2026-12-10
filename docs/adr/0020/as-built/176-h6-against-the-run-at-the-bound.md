# As built: H6 judged against a run at exactly the connection bound, paired within rounds (#176)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 4 ("Connections"), and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H6. Ticket [#176](https://github.com/pyowell/mokeql/issues/176), Paul's decision on [#165](https://github.com/pyowell/mokeql/issues/165) (Dec 9, 2026): the connected sessions' p99 is judged against **the same node at exactly the bound with no extra sessions, paired within rounds**, not against the run's own 10 % step. It builds on #165's bound and harness ([as-built note](165-connection-bound.md)), #167's serve path ([as-built note](167-memory-per-session.md)), #173's admission settings ([as-built note](173-admission-tuning.md)) and #175's `/health` at the bound ([as-built note](175-health-at-the-bound.md)). A harness change only: no engine code. The run's report is [176-h6-against-the-run-at-the-bound.json](176-h6-against-the-run-at-the-bound.json), beside this note.

## Spec 02

H6's "Checked by" now carries the wording Paul adopted from #165's note:

> The step test opens 10 % more connections than the bound; the sessions refused keep sending at their rate, each request on a new connection, so the node turns connections away throughout the steps. It reports how each was answered, and the connected sessions' p99 against the same node at the bound with no extra sessions, paired within rounds.

Nothing else in the spec changed.

## What was built

All in `crates/latency-harness/src/fleet.rs`.

| Part | What it does |
|---|---|
| The run at the bound | A new kind of run, `at_bound` (`RunKind::AtBound`): one node, HTTP/1.1, exactly `CONNECTION_BOUND` (65,536) sessions, so every session connects and none is refused. |
| `fleet --over-bound-at <req/s>` | Each round now runs two passes (`bound_passes`): the run at the bound and the run over it (`--h6-sessions`, 72,090 by default: the bound + 10 %), both with the steps 10 % and 100 %, no calibration and no single-user pass, each on a freshly started engine. The run at the bound goes first in odd rounds and second in even ones, so neither is always the first to meet the backend (#165's first round of each build ran on a cold backend). |
| The rate of the run at the bound | `at_bound_rate`: the over-bound rate's share of the bound's sessions, 919.1 req/s for #165's 1,011 req/s. Each session sends at the same rate in both runs, so the run at the bound is the run over it **with no extra sessions**: its 65,536 sessions offer what the over-bound run's connected 65,536 do, and the over-bound run adds only the refused sessions' requests (about 92 req/s at 100 %, each a new connection and a `503`). See "Open for Paul" for the other reading of "same rate". |
| Pairing | `at_bound_step`: each step over the bound is paired with the step at the same percent of the same round's run at the bound. A level over the bound gets three new paired ratios, `p50_vs_at_bound_pct`, `p99_vs_at_bound_pct` and `connector_p99_vs_at_bound_pct` (per round, median, spread, rounds within 105 %), and `refused`, the requests refused at the bound in that step. |
| The judge | `judge_at_bound`: a step over the bound **passes** when the median of the per-round ratios of the connected sessions' p99 is at most H2's 105 %, 4 of 5 of the rounds run are within it as spec 02 "Paired" asks (all 3 of 3 here; a round whose run at the bound was lost counts as not within), and the step had no error and nothing shed. Otherwise it is **backend-bound** when the connector's p99 rose past 105 % of the run at the bound's (spec 02's rule), else a **fail**. Requests refused at the bound are counted apart and are neither errors nor sheds. It shares its last two rules with the 10 % step's judge (`pass_or_why`, `within_target`). |
| Which judge | A report made now records `settings.h6_at_bound: true`, and its runs over the bound are judged against the runs at the bound only. If none of those was made (an infrastructure failure), H6 is **not measured** and says so; it never falls back to the 10 % step. |
| H6 | `h6_status` also requires every run at the bound to have connected all its sessions, none refused or failed: one that lost a session is not a baseline, and H6 fails. The rest is #165's: every run over the bound connected at most the bound, every other session refused with the `503`, none failed or timed out. The verdict gives the refused counts, both runs' connected p99, the paired ratio and the connector's, and **the old 10 %-step figure as a labelled reference column** ("for reference, against the 10 % step"). |
| The full load test | `fleet` without `--over-bound-at` runs one run at the bound (65,536 sessions at C_rps's share, 100 % only) before its run over the bound, so H6 is judged the same way there. It plans one more child run (46 for 5 rounds; 64 is the limit). |
| `fleet-rejudge` | Still reads reports made before this change: they have no `h6_at_bound` and no run at the bound, so H6 is judged against the 10 % step as before and says so ("no run at the bound in this report (made before #176)"). #165's two reports re-judge to the verdicts they had. |
| The summary on stderr | Each level over the bound shows its ratios against the run at the bound, marked as the judge, before the 10 % step's and single-user's. |

**`/health` at the bound.** Since #175, `/health` answers `503` while the node holds its bound. The harness reads `/health` only to see an engine is up, right after starting it with no connection open, so the run at the bound (which holds the node full for its whole length) never meets that `503`. `/metrics`, which the harness reads during the steps, is still answered at the bound.

## Tests

In `crates/latency-harness/src/fleet.rs`:

- `h6_is_judged_against_the_run_at_the_bound_paired_within_rounds`: three paired rounds. **Passes** at 102.5 % of the run at the bound, though 410 % of the 10 % step (the reference column, which the old judge read as backend-bound); **fails** at 120 % with the connector flat; **backend-bound** at 120 % with the connector up 12.5 %; fails with one round of three at 110 % (median 102.5 %, 2 of 3 within), with a shed request, and with a round whose run at the bound was lost (2 pairs within, of 3 rounds); with runs at the bound planned and none made, H6 is not measured. The verdict's text names the ratio, both p99s and the reference column.
- `h6_fails_when_the_run_at_the_bound_lost_a_session`: a run at the bound with a session refused, or one failed, fails H6; runs at the bound alone are not measured.
- `reports_with_no_run_at_the_bound_still_judge_h6_against_the_light_step`: #165's committed report, both builds, judged again: no level at the bound, H6 `Fail` (main, no bound) and `BackendBound` (#165) as before, with the reason in the text.
- `the_bound_passes_pair_a_run_at_the_bound_with_one_over_it_in_each_round`: per round one run at the bound and one over it, the order turned every round, steps 10 % and 100 %, the same rate per session (1,011 req/s over 72,090 sessions, 919.1 over 65,536).

**Changed expectation:** `the_planned_runs_fit_the_fresh_values` now expects 46 planned child runs for 5 rounds, not 45: the full load test makes one more run, at the bound.

## The run

| | |
|---|---|
| Command | `latency-harness fleet --workload crates/latency-harness/workloads/fleet.json --bin-dir target/release --over-bound-at 1011 --rounds 3`, through `.github/boat/run`, on a boat large sandbox (8 vCPU, Linux x86-64), with #165's workload and layout: one node on core 0, HTTP/1.1, Postgres and ndc-postgres (pool of 50) on cores 2 to 5, the load generator on cores 6 and 7. |
| Build | `main` as merged at `f4a9bbd4` (after #173, #167 and #175) for the engine, this branch's harness; this change has no engine code. One release build. The harness's clippy and its 148 tests ran first on the same sandbox and passed. |
| Load | Per round, **at the bound**: 65,536 sessions at 919.1 req/s; **over the bound**: 72,090 sessions at 1,011 req/s (#135's C_rps and #165's rate). Both have the steps 10 % and 100 %, 20 s each. Passes in the order at, over (round 1), over, at (round 2), at, over (round 3), each on a freshly started engine. |
| TIME_WAIT | Capped at 4,096 sockets for every pass, as in #167's run. Every pass connected all the sessions it should. |
| Date and length | 2026-12-10; the fleet run 19.6 min, the sandbox 23.5 min in all |
| Infrastructure failures | None |

## H6

Each ratio is the round's over-bound figure over the same round's at-bound figure, at the same step. The judge reads the p99 row. Milliseconds unless marked.

| | Round 1 | Round 2 | Round 3 | Median |
|---|---|---|---|---|
| Over the bound: sessions connected | 65,536 | 65,536 | 65,536 | |
| ... refused with the `503` at connect (`connection_bound`) | 6,554 | 6,554 | 6,554 | |
| ... refused in the steps (10 % + 100 %) | 175 + 1,864 | 176 + 1,863 | 175 + 1,868 | |
| ... failed, timed out or shed | 0 | 0 | 0 | |
| At the bound: connected, refused, failed | 65,536, 0, 0 | 65,536, 0, 0 | 65,536, 0, 0 | |
| 100 % step: goodput, at / over (req/s) | 921.8 / 921.9 | 921.8 / 921.9 | 921.8 / 921.7 | |
| **100 % step: connected sessions' p99, at / over** | 111.8 / 288.6 | 5.2 / 240.4 | 4.4 / 54.4 | |
| **... over / at** | 258.1 % | 4,604.2 % | 1,223.6 % | **1,223.6 %** (0 of 3 within 105 %) |
| 100 % step: connector p99, at / over | 51.2 / 59.2 | 3.2 / 49.6 | 2.2 / 12.9 | |
| **... over / at** | 115.6 % | 1,566.9 % | 574.8 % | **574.8 %** |
| 100 % step: p50, at / over | 10.0 / 46.6 | 2.6 / 50.2 | 2.4 / 7.0 | 467.5 % |
| 100 % step: the rest of the request p99 (client-observed end to end less the connector round trip: the engine outside the connector, loopback and the load generator), at / over | 63.3 / 269.6 | 2.8 / 225.4 | 2.6 / 50.8 | |
| 10 % step: p99, over / at | 187.0 % | 691.5 % | 23.5 % | 187.0 % (connector 157.6 %) |
| Reference: over-bound 100 % p99 against its own 10 % step (#165's judge) | 1,126.9 % | 767.9 % | 364.9 % | 767.9 % (connector 392.5 %) |
| **H6 as judged** | | | | **backend-bound** |

- **Every extra session was refused, none timed out: met,** as in #165. In each round 65,536 sessions connected and the other 6,554 got the `503` with `connection_bound` and were closed; in the steps another 2,039 to 2,043 requests a round from the refused sessions got the same `503`. No error, no timeout, no shed. Each run at the bound connected all 65,536 sessions and refused none.
- **The connected sessions' p99 within 105 % of the run at the bound: not met, backend-bound by spec 02's rule.** At 100 %, the connected sessions' p99 was 258 % to 4,604 % of the same round's run at the bound (median 1,224 %), and the connector's p99 also rose past 105 % (median 575 %). As the ticket asks, this is reported as backend-bound, and the run was not repeated.
- **Round 1's run at the bound was the first pass on a fresh backend** (connector p50 6.0 ms at 100 %, against 1.0 to 1.2 ms in rounds 2 and 3), which is why its p99 is 111.8 ms; turning the order each round put the cold start on the baseline once, not on every over-bound run. Round 3's pair is the cleanest: both warm, back to back.
- **Where the time went (not a verdict).** The backend got the same load in both runs of a pair: goodput 921.7 to 921.9 req/s in all six, and the refused requests never reach the connector. Yet over the bound the rest of each request (end to end less the connector round trip) rose far more than the connector round trip did: in round 3, 50.8 ms against 2.6 ms at p99, with the connector round trip 12.9 against 2.2 ms at p99 and 2.2 against 1.0 ms at p50. Two things blur the line between engine and backend here. The connector round trip is timed by the engine's spans on the node's one core, so a busy core lengthens it too. And "the rest" includes the load generator's own time: its two cores also open and close the refused sessions' connections, about 93 a second. So the backend-bound label may hide a cost of turning connections away, in the engine or in the load generator, and this run cannot tell which. See "Open for Paul".
- **Not comparable with #165's run.** #165's over-bound p99 at 100 % (3,507, 54.3 and 21.6 ms) was measured before #167 changed the serve path (idle HTTP/1.1 connections parked), and judged against a different baseline; this run pairs each over-bound run with its own baseline instead.

## Open for Paul

1. **"Same rate" for the run at the bound.** The ticket says the baseline has "exactly the bound's sessions, same rate and steps". This change keeps the same rate **per session** (919.1 req/s over 65,536 sessions, against 1,011 over 72,090), reading the adopted spec wording "the same node at the bound with no extra sessions": the connected sessions then offer the same load in both runs, and the pair isolates what turning the extra sessions away costs. The other reading, the same total rate (1,011 req/s at the bound), would give each connected session 10 % more work in the baseline than over the bound, which favours a pass. Switching is one line (`at_bound_rate`).
2. **Whose cost is this?** By spec 02's rule the result is backend-bound, but the backend's load was the same across each pair, and the rest of each request rose more than the connector round trip (above). The fleet report does not carry the engine's own server-side total per step (the child runs' reports have it as `server_total_us`), so it cannot separate the engine from the load generator. A follow-up could add that figure to the fleet levels and run the same pair again, or profile one node over the bound, before H6's backend-bound rule is read for this pair. Nothing was decided here.
3. **The full load test** now runs one run at the bound before its run over the bound (one more child run, 46 for 5 rounds), so its H6 is judged the same way. The ticket named only `--over-bound-at`; this keeps the full test in line with the spec.
