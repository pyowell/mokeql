# As built: L, Q and W as settings, the wait bound held, and a run over L = 64 to 256 (#173)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 7 "Admission control and overload" and open question 5, and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H4. Ticket [#173](https://github.com/pyowell/mokeql/issues/173), the follow-up of [#164](https://github.com/pyowell/mokeql/issues/164) ([as-built note](164-admission-control.md)), whose run 2 layout and `fleet --overload-at 3370` it repeats. The run's table is in [173-admission-tuning.json](173-admission-tuning.json), beside this note, as `latency-harness overload-table` wrote it.

**In short.** L, Q and W are now engine settings, and W holds for every admitted request: the longest admitted wait was 10.0 ms at every L, against 219 to 462 ms on main. No L from 64 to 256 met all three of the ticket's targets. Admitted p99 stayed far above single-user p99 + W at every L, and backend-bound by spec 02's rule. Lowering L toward the connector pool cut admitted p99 at 150 % and 200 % from 340–489 ms to 94–181 ms (L = 64), but the median goodput fell to 46 to 93 % of main's (55 and 69 % at L = 64). L's default stays 256 until Paul picks the trade-off (below).

## What was built

| Part | Where | What it does |
|---|---|---|
| The settings | `crates/engine/src/admission_control.rs` (`AdmissionSettings`), flattened into `ServerOptions` in `bin/engine/main.rs` as a block of its own after `--max-connections` | `--max-in-flight <COUNT>` / `MOKEQL_MAX_IN_FLIGHT` (L, default 256), `--max-queued <COUNT>` / `MOKEQL_MAX_QUEUED` (Q, default 512), `--max-queue-wait-ms <MILLISECONDS>` / `MOKEQL_MAX_QUEUE_WAIT_MS` (W, default 10). `main.rs` builds the layer with `engine::admission_layer_with(server.admission.limits())`. |
| Reading them | `crates/admission/src/settings.rs` (new) | The defaults (`DEFAULT_IN_FLIGHT`, `DEFAULT_QUEUE`, `DEFAULT_WAIT_MS`, `DEFAULT_LIMITS`, which `admission::LIMITS` now is) and one parser each. A value of `0` is rejected at start with exit status 2 and a message saying why, from the flag or the environment variable alike. So is anything not a whole number, and an L above what tokio's semaphore can count (`Semaphore::MAX_PERMITS`, which would otherwise panic at start). |
| The wait bound | `Admission::wait` in `crates/admission/src/lib.rs` | A waiter handed a permit before its deadline but polled after it is no longer admitted. It gets the `wait_timeout` `503`, counted as a `wait_timeout` shed with its wait, and the permit it found goes back to the semaphore at once, so the next waiter gets it. The bound is inclusive: polled at exactly W, a waiter is admitted. #164 measured admitted waits of up to 256 ms against W = 10 ms; this is what the ticket asked for if the wait still ran past W, and it did (main below). The fast path is unchanged; a waiter pays one comparison. |
| The harness | `crates/latency-harness/src/overload_table.rs` (new), subcommand `latency-harness overload-table` | Reads `fleet --overload-at` reports, `--report LABEL=PATH` once per round, and prints per step and build the goodput, the admitted p99 against each run's own single-user p99 + W, the longest admitted wait, the waits, the `503`s by reason, the failures and the connector p99. Then, per build, the ticket's three readings at 150 % and 200 % against a baseline build: every admitted wait ≤ W; every run's admitted p99 ≤ its single-user p99 + W; and goodput at least the baseline's median, "within noise" (its median at least the baseline's worst run), or lower. `--out` writes it as JSON. |

**As #164 built them:** the `503`, `Retry-After: 1`, `x-mokeql-overload-reason`, `/mcp`'s -32001 and the `mokeql_admission_*` metrics. The serve path and the connection handling (#165, `serve.rs`) are untouched.

### Names, provisional (ADR 0020, open question 5)

`--max-in-flight`, `--max-queued`, `--max-queue-wait-ms` and their `MOKEQL_` environment variables follow `--max-connections`. They are defined in one place, `AdmissionSettings`, and are provisional until Paul names operator settings. W is a whole number of milliseconds (`-ms` in the name), not a duration string, to keep one parser per unit.

### Rejected values

- `0` for L (no request could ever be admitted), for Q (it does not mean unlimited) and for W (a request that may not wait makes the queue useless), as the ticket asked.
- `0` for Q could instead mean "no queue": shed whenever L are in flight. That is a product choice, so it is rejected for now (question 3 below).

## Tests

- `crates/admission/src/settings.rs`: the defaults are the engine's limits, with Q = 512 and W = 10 ms; whole numbers of at least 1 are read, with spaces trimmed; `0` is rejected for each, with its reason; `-1`, `many`, `1.5`, `10ms` and an empty value are rejected; L up to `Semaphore::MAX_PERMITS` is read and one more is rejected.
- `crates/admission/src/lib.rs`, on a paused clock: **a waiter handed the permit at 4 ms but polled at 25 ms is shed** with `wait_timeout` and its 25 ms, **and the permit goes to the next waiter**, admitted after its own 5 ms (the counts: 2 admitted, 1 after a wait, 1 shed). A waiter polled at exactly W is admitted. Both new tests fail without the bound and pass with it.
- `crates/admission/src/layer.rs`: through the layer, a request woken after W gets the `503` with `Retry-After: 1`, `wait_timeout`, an `admission_wait` above W in `Server-Timing`, and never reaches the routes; nothing stays in flight or waiting.
- `crates/engine/src/admission_control.rs`, through the clap options the binary flattens: no settings give the defaults; each flag sets its bound; `0`, `-1` and `ten` are rejected for each flag as a value error; and each setting has its environment variable. The binary itself was checked by hand to reject `MOKEQL_MAX_IN_FLIGHT=0` at start.
- `crates/latency-harness/src/overload_table.rs`: rows per step and build, in the order the steps run, across runs; the verdicts for a baseline with p99 past its bound and a build that holds every bound; a wait past W, a p99 past its run's bound and lower goodput each fail. One run reaching the baseline's worst run is not "within noise": the build's median must reach it.

## The run

| | |
|---|---|
| Command | One script through `.github/boat/run`, on a boat large sandbox (8 vCPU, Linux x86-64). It built both engines, then ran `latency-harness fleet --workload crates/latency-harness/workloads/fleet.json --overload-at 3370 --rounds 1` once per build and round, and `latency-harness overload-table` over the reports. The script is not committed. |
| Layout | #164 run 2's, which `fleet` sets: one node on core 0, HTTP/1.1, 50,000 sessions, 20 s steps (3,370, 5,055, 6,740 and back to 1,685 req/s), each run with its own single-user pass (200 sessions, 40 req/s, 45 s). Postgres and ndc-postgres (pool of 50) on cores 2 to 5, the load generator on cores 6 and 7, a fresh stack per run. |
| Builds, in one batch | **main**: main at `59e4496` (#174 merged), L = 256 as its constant. **L256, L128, L96, L64**: this branch, one binary, run with `MOKEQL_MAX_IN_FLIGHT` at that value and the default Q and W. Every build was measured by this branch's harness. Before measuring, the script checked that only the branch binary has `--max-in-flight`. |
| Rounds | 3 per build, **interleaved**: each round ran every build once, the order rotated by one each round, so the builds share the sandbox's drift. |
| Date and length | 2026-12-09. The rounds took 66 min; the whole sandbox, with both builds, 73 min. |
| Infrastructure failures | None in this run. Two earlier attempts measured nothing. The first was stopped during setup, after 20 s, to start it again detached from the local shell's two-hour limit. The second failed to build the branch: the script built main and the branch in one cargo target directory, where cargo reused main's `admission` crate. Cargo names artifacts of workspace crates the same whatever the checkout's path, and the branch's files were older than main's fresh build. The script now gives main its own target directory and checks each binary. |
| A slow period | Round 2 (about 20:50 to 21:16 UTC) ran on a slower sandbox for every build: single-user p99 was 8 to 50 ms against 6 to 24 ms in rounds 1 and 3, and every build's goodput dropped, L96's to 419 to 652 req/s. Its numbers are in the ranges below. The paired ratios, round by round, show it apart. |

## Results

Ranges are over the 3 rounds. "Single-user p99 + W" is each run's own single-user p99 plus 10 ms, the bound of H4 (d); "Runs within" counts the runs whose admitted p99 met it. "Failed" is timed out, reset or any other status: none, in any build or step.

| Offered | Build | Goodput (req/s) | Admitted p99 (ms) | Single-user p99 + W (ms) | Runs within | Longest admitted wait (ms) | Admitted after a wait | Shed by reason | Connector p99 (ms) |
|---|---|---|---|---|---|---|---|---|---|
| 3,370 (100 %) | main | 2,233–2,733 | 368–404 | 18–36 | 0/3 | 219.1 | 119,082 | wait_timeout 51,351 | 158–162 |
| | L256 | 2,748–3,213 | 247–316 | 17–21 | 0/3 | 10.0 | 44,515 | wait_timeout 20,920 | 178–215 |
| | L128 | 1,085–2,439 | 142–343 | 16–26 | 0/3 | 10.0 | 70,857 | wait_timeout 97,990 | 86–248 |
| | L96 | 652–2,622 | 99–308 | 18–41 | 0/3 | 10.0 | 72,558 | wait_timeout 84,476 | 62–210 |
| | L64 | 844–1,892 | 94–185 | 19–61 | 0/3 | 10.0 | 81,830 | wait_timeout 109,097 | 58–129 |
| 5,055 (150 %) | main | 1,772–2,619 | 445–752 | 18–36 | 0/3 | 368.7 | 137,440 | queue_full 9,223, wait_timeout 157,300 | 178–261 |
| | L256 | 2,116–2,455 | 340–381 | 17–21 | 0/3 | 10.0 | 137,594 | wait_timeout 163,740 | 231–281 |
| | L128 | 859–1,892 | 188–299 | 16–26 | 0/3 | 10.0 | 73,825 | queue_full 114, wait_timeout 221,743 | 127–202 |
| | L96 | 420–1,689 | 144–373 | 18–41 | 0/3 | 10.0 | 64,904 | queue_full 3,454, wait_timeout 226,323 | 97–244 |
| | L64 | 736–1,636 | 94–172 | 19–61 | 0/3 | 10.0 | 68,094 | wait_timeout 229,470 | 57–125 |
| 6,740 (200 %) | main | 1,507–2,786 | 389–998 | 18–36 | 0/3 | 461.7 | 123,960 | queue_full 64,491, wait_timeout 215,231 | 150–372 |
| | L256 | 1,364–2,759 | 345–489 | 17–21 | 0/3 | 10.0 | 127,947 | queue_full 54, wait_timeout 273,096 | 246–330 |
| | L128 | 993–1,841 | 197–268 | 16–26 | 0/3 | 10.0 | 87,255 | queue_full 78, wait_timeout 311,504 | 128–184 |
| | L96 | 471–1,093 | 187–400 | 18–41 | 0/3 | 10.0 | 38,628 | queue_full 2,591, wait_timeout 352,283 | 129–269 |
| | L64 | 585–1,473 | 106–181 | 19–61 | 0/3 | 10.0 | 62,526 | queue_full 84, wait_timeout 336,086 | 61–122 |
| back to 1,685 (50 %) | main | 1,660–1,674 | 29–370 | 18–36 | 0/3 | 275.4 | 1,645 | wait_timeout 676 | 18–161 |
| | L256 | 1,672–1,677 | 30–278 | 17–21 | 0/3 | 10.0 | 337 | wait_timeout 115 | 6–175 |
| | L128 | 1,648–1,676 | 78–178 | 16–26 | 0/3 | 10.0 | 1,580 | wait_timeout 619 | 45–121 |
| | L96 | 653–1,676 | 66–422 | 18–41 | 0/3 | 10.0 | 13,368 | wait_timeout 25,590 | 36–315 |
| | L64 | 1,251–1,675 | 45–156 | 19–61 | 0/3 | 10.0 | 12,058 | wait_timeout 8,959 | 25–109 |

"10.0" is the harness's rounding: the longest admitted wait was 9,999 µs in every branch run. Single-user connector p99 was 3 to 35 ms (3 to 19 ms outside round 2).

**Goodput paired within rounds**, each build over main in the same round (round 1, 2, 3):

| Step | L256 | L128 | L96 | L64 |
|---|---|---|---|---|
| 150 % | 99, 119, 93 % | 76, 48, 52 % | 68, 24, 61 % | 66, 42, 52 % |
| 200 % | 86, 91, 145 % | 64, 66, 97 % | 31, 31, 57 % | 53, 39, 69 % |

### Against the ticket's "Done when"

| Build | Every admitted wait ≤ 10 ms | Admitted p99 ≤ single-user p99 + W at 150 % and 200 % | Goodput at 150 % / 200 %, medians against main's | All three |
|---|---|---|---|---|
| main | no (219–462 ms) | no | 100 % / 100 % | no |
| L256 | **yes** | no | 98.4 % (within noise) / 126.2 % (at least) | no |
| L128 | **yes** | no | 54.6 % (lower) / 92.9 % (within noise) | no |
| L96 | **yes** | no | 64.5 % (lower) / 46 % (lower) | no |
| L64 | **yes** | no | 54.5 % (lower) / 69.2 % (lower) | no |

**No L meets all three.** The best on each axis:

- **Goodput:** L = 256, 98 to 126 % of main's. With the wait bound it also cut admitted p99 at 150 % and 200 % from 445–998 ms on main to 340–489 ms, and its wait now holds.
- **Admitted p99:** L = 64, 94 to 181 ms, with the connector's p99 at 57 to 125 ms. It costs 31 to 61 % of main's goodput in each paired round (median 55 % and 69 % of main's).
- **Between them**, L = 96 and 128 paid in goodput without reaching L = 64's p99.

**H4 (d) is backend-bound at every L.** The connector's p99 rose to 3 to 61 times its single-user p99 at 150 % and 200 % for every build, past spec 02's 105 %, so the runs are backend-bound, neither pass nor fail. Spec 02 then asks for a run with more connector or database capacity. That is a separate run; this ticket's limits allow one batched run.

## What the run says

1. **The wait bound works, and costs no goodput.** At the same L = 256, the branch admitted nothing after 10 ms, where main admitted requests after up to 462 ms, and its goodput was within main's range. Of its `503`s, at most 54 per step were `queue_full`: W empties the queue before Q fills, so Q binds only where W does not hold, as on main.
2. **Waiters are polled late on a saturated core.** At L = 256 a `wait_timeout` `503`'s time in the engine, including its wait, had a p99 of 138 to 211 ms, though none was admitted after 10 ms. Many waiters are first polled 100 ms or more after their deadline, which is how long the one core's run queue is. The same queue delays a request before it reaches the layer (its connection read and parse) and after it is admitted. No bound in the admission layer reaches those, and the client times them all.
3. **Lowering L moves the queue, it does not remove it.** At L = 256 requests queue in front of the connector pool of 50 (connector p99 231 to 330 ms). At L = 64 the connector's p99 falls to 57 to 125 ms, but admitted p50 stays about 52 ms: the backend serves about 1,300 to 1,900 req/s at 64 in flight outside round 2, and by Little's law 64 / 1,500 req/s is about 43 ms each. More requests are shed instead, so goodput falls. Admitted p99 within single-user + W (16 to 61 ms here) needs the backend not to be saturated, which on this node it is at every L.
4. **Recovery** (back to 50 %) was full for L256 and L128 (1,648 to 1,677 req/s, up to 619 sheds). L96 and L64 had a slow round 2 there too.

## The defaults

- **L stays 256.** The ticket asked to set it near the connector pool from the run, and, if no L met all three, to report the trade-off for Paul. Near the pool, L = 64 roughly halves goodput past capacity for p99 that still misses H4 (d) by a factor of 3 to 5. L = 256 keeps goodput and, with the wait bound, holds W. Which of the two matters more past capacity is Paul's choice (question 1). Operators can set `--max-in-flight` now.
- **Q stays 512 and W 10 ms.** The run shows no reason to move them. Q never bound on the branch (at most 3,454 `queue_full` per step, against 226,323 `wait_timeout`), and W now holds. W is also the margin H4 (d) promises over single-user p99, so changing it changes the target.

## Changed expectations

None. `admission::LIMITS` keeps its values (256, 512, 10 ms) and its test. The change in behavior is the wait bound: a waiter polled after W used to be admitted and now gets the `wait_timeout` `503`.

## Questions for Paul

1. **L's default past capacity: goodput or latency?** On one node with this backend, L = 256 keeps goodput (1,364 to 2,759 req/s at 150 % and 200 %) with admitted p99 at 340 to 489 ms. L = 64 holds admitted p99 to 94 to 181 ms but serves 585 to 1,636 req/s. No L in between met both. This build keeps 256.
2. **The names** `--max-in-flight`, `--max-queued`, `--max-queue-wait-ms` and `MOKEQL_MAX_IN_FLIGHT`, `MOKEQL_MAX_QUEUED`, `MOKEQL_MAX_QUEUE_WAIT_MS` are provisional (ADR 0020, open question 5).
3. **Q = 0:** rejected as the ticket asked. Should it instead mean "no queue" (shed whenever L are in flight)?
4. **H4 (d) needs a run that is not backend-bound** (spec 02 says to repeat with more connector or database capacity): for example a larger connector pool, or the backend on more cores. Should that be a ticket of its own?

## Proposed wording (spec 02 and ADR 0020 left as they are)

- **Section 7, "Rules":** "If the wait reaches W, *or the request is first polled after W*, it is answered at once with `503` and `Retry-After: 1`. No request is admitted after waiting more than W."
- **Section 7, the table's L row:** "256, kept after the load test (#173): on one core with a pool of 50, an L near the pool held admitted p99 lower but cut goodput past capacity by about half; neither met H4 (d), which was backend-bound."
- **Open question 5** (its "Until then they are constants" no longer holds for L, Q and W, as it did not for the connection bound after #165): "L, Q and W have settings (`--max-in-flight`, `--max-queued`, `--max-queue-wait-ms`, provisional names); the connection bound has `--max-connections`; the idle timeout and P have none yet."
