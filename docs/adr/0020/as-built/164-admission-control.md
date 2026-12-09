# As built: admission control, a 503 with Retry-After and a reason header (#164)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 7 "Admission control and overload", and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H4. Ticket [#164](https://github.com/pyowell/mokeql/issues/164). It is measured with [#135](https://github.com/pyowell/mokeql/issues/135)'s fleet harness ([as-built note](135-first-load-test.md)), and its numbers are compared against that note's. The run's reports are summed up in [164-admission-control.json](164-admission-control.json), beside this note.

## What was built

| Part | Where | What it does |
|---|---|---|
| The limiter | `crates/admission` (new, MokeQL's own) | At most **L** requests in flight, a FIFO queue of at most **Q**, each waiting at most **W**. A `tokio` fair semaphore holds the L permits. A counter bounds the queue, and a timeout bounds the wait. The fast path (a permit is free) takes no lock and allocates nothing. |
| The layer | `crates/admission/src/layer.rs` | A tower layer. If the queue is full it answers at once; if the wait runs out it answers then. The answer is a `503` with `Retry-After: 1`, the reason header, and `Server-Timing` (`admission_wait` when the request waited, and `total`). An admitted request that waited gets `admission_wait` as the first `Server-Timing` stage, and the wait is added into `total`. |
| The routes | `crates/engine/src/admission_control.rs` (new), `bin/engine/main.rs` | The layer goes outermost on the request routes, so it runs before authentication and before any body is read. It sits inside CORS, so a preflight takes no permit and a `503` carries the CORS headers. **Exempt:** `/health`, `/metrics` (so a node can be read while it sheds), `/metadata` and `/metadata-hash`. `/graphql` (including its WebSocket upgrade), `/v1/explain`, `/v1/rest/*` and every other request route get the GraphQL error body (`{"data": null, "errors": [{"message": ...}]}`). `/mcp` gets a JSON-RPC error with a null id. |
| The header | `mokeql_brand::OVERLOAD_REASON_HEADER` | `x-mokeql-overload-reason: queue_full` or `wait_timeout`. It is one constant, so renaming it is a one-line change. [#165](https://github.com/pyowell/mokeql/issues/165) adds `connection_bound`. |
| CORS | `crates/engine/src/cors.rs` | `Retry-After` and the reason header are exposed to cross-origin clients, next to `Server-Timing`. |
| Metrics | `crates/admission/src/metrics.rs`, served at `GET /metrics` | Their own small module. They are served beside the verified-token cache's counters ([#166](https://github.com/pyowell/mokeql/issues/166)) in the Prometheus text format, under the same naming (`mokeql_<area>_<name>`, `_total` on counters, durations in seconds). Gauges: `mokeql_admission_in_flight`, `mokeql_admission_waiting` and `mokeql_admission_waiting_max`. Counters: `mokeql_admission_admitted_total`, `mokeql_admission_admitted_after_wait_total` and `mokeql_admission_shed_total` (label `reason`). A histogram: `mokeql_admission_wait_seconds`, with buckets 50 µs to 25 ms. They are relaxed atomics of the node's one `Admission`, which the layer and `/metrics` share. The uncontended admit path pays one relaxed increment. |
| The harness | `crates/latency-harness` (`open_loop.rs`, `fleet.rs`) | The open loop reads each `503`'s Retry-After, reason, `admission_wait` and `total`, and each admitted request's `admission_wait`. `fleet --overload-at <req/s>` runs only the overload steps (100, 150, 200 and 50 % of that rate) with no calibration. H4 (a), (b) and (c) are now judged from those readings (below). |

**Permits** are held until the routes return the response head. A streamed body does not hold one, and a WebSocket upgrade holds one only until its `101`.

**FIFO.** Among the requests already waiting, the order is strict (tokio's semaphore is fair). One gap is left: a request joins the semaphore's queue when its future is first polled, right after its fast path failed. A permit freed in that instant can go to the newcomer first.

**Coalescing (#120, held).** A request that joins another's flight keeps its own permit. When coalescing is built, its joined share is to be counted beside `mokeql_admission_admitted_total`. Only the comment is there now, since #120 is held.

### The limits

L = 256, Q = 512 and W = 10 ms: section 7's proposal, shipped as the constant `admission::LIMITS`. Paul decided (Dec 9, 2026) that they stay as constants here. A follow-up ticket tunes L and adds settings (ADR 0020 open question 5). The run below also built L = 32 as a tuning variant, to show the queue and the `503`s on a node that the load could not overload at L = 256.

### The header, the message and the JSON-RPC code

- **The header** `x-mokeql-overload-reason` is kept as named; Paul decided this on Dec 9, 2026 (ADR 0020 open question 4). Section 7 says "the build adds none" beside `Retry-After`; this build adds one because the ticket asked for it and Paul kept it. It is one constant in `mokeql-brand`.
- **The message** is "The server is overloaded: retry after 1 second", in the GraphQL error and the JSON-RPC error alike.
- **The JSON-RPC code** on `/mcp` is **-32001**, a server-defined code (JSON-RPC reserves -32000 to -32099 for these), as Paul decided on Dec 9, 2026. It is one named constant, `mcp::OVERLOADED`, sent by `mcp::overloaded_response`. JSON-RPC has no standard code for overload. The first build sent -32600 (`INVALID_REQUEST`), which `/mcp` uses for other errors raised before its handler runs.

## Tests

Unit tests, with a stub service that holds its permits until the test releases them:

- `crates/admission/src/lib.rs`: the limits equal the proposal; the reason strings; admission below L; **the queue bound** (Q + 1 gets `queue_full`); **the wait bound** (`wait_timeout` after W, on a paused clock); a released permit goes to the waiter, not to a newcomer; a dropped waiter frees its place; the wait counts from arrival, not from the first poll.
- `crates/admission/src/layer.rs`: **FIFO** order through the layer; the queue-full `503` with `Retry-After: 1`, the reason header and `total;dur=0.000`; the wait-timeout `503` with `admission_wait` near W; a waited request's `admission_wait` and longer `total`; **exempt** routes pass while the node is full; the permit comes back when the response is done; `admission_wait` goes in front of an existing `Server-Timing`.
- `crates/engine/src/admission_control.rs`, through a real `Router`: **the GraphQL `503`** (on `/graphql` and `/v1/rest`), **the JSON-RPC `503`** on `/mcp` (code -32001), **the reason header** and `Retry-After`, no header with the upstream prefix, `/health`, `/metrics`, `/metadata` and `/metadata-hash` answered while the node is full, and `/metrics` carrying the admission families.
- `crates/admission/src/metrics.rs`: the names follow the `/metrics` scheme; the histogram's `le` labels are its bounds in seconds; a snapshot renders as the exact Prometheus text expected.
- `crates/latency-harness`: the open loop reads a `503`'s readings and an admitted request's wait; the H4 (a) to (c) judge passes, fails and leaves "not measured" as it should.
- `crates/admission/benches/iai_admission.rs` (the instruction-count gate): one admit-and-release, and one request through the layer against the same request without it.

## The runs

| | |
|---|---|
| Command | `latency-harness fleet --overload-at <req/s>` through `.github/boat/run`, on a boat large sandbox (8 vCPU, Linux x86-64), with #135's workload (`workloads/fleet.json`) and layout. One node on core 0, HTTP/1.1, 50,000 sessions, 20 s steps. Postgres and ndc-postgres (pool of 50) share cores 2 to 5, and the load generator has cores 6 and 7. |
| Builds, in one batch per run | **before**: main at `a6650db`. **after (L = 256)**: this branch, as shipped. **after (L = 32)**: this branch with `in_flight: 32`, a tuning variant. Each variant ran its rounds before the next started. |
| Run 1 | 2026-12-09, 52 min. Two sets of bases: #135's C_rps of 1,011 req/s (steps 1,011, 1,517, 2,022 and 506; 3 rounds), and 1,685 req/s (steps up to 3,370, #135's stated rate; 2 rounds). |
| Run 2 | 2026-12-09, about 80 min. One base, 3,370 req/s (steps 3,370, 5,055, 6,740 and 1,685), with 3 rounds for each build except L = 32 (2). The local connection to the sandbox dropped midway; the run finished on the sandbox and its reports were copied off before it was deleted. |
| Infrastructure failures | None in either run |

**Why two runs.** Run 1 never overloaded its node. On that sandbox main served 3,365 req/s at 3,370 offered, with no error (p99 15.8 to 98.6 ms). That is where #135's node had collapsed, so #135's collapse did not reproduce. Nothing reached L = 256, and no H4 figure about admission could be read. Run 2 started at 3,370 req/s, the highest rate run 1 had shown to be safe. Its node was slower: the L = 256 build was already shedding at its first step, at 2,667 to 2,904 req/s of goodput. The two sandboxes are the same type on different hosts.

**The wait deadline.** Both runs measured a build whose wait counted W from the queued request's first poll. Since then it counts from the request's arrival (`timeout_at(since + W)`, with a test). On these runs the gap between the two is small next to the late wake-ups described under H4 (a) below. No run measured the change.

## Before and after, against #135

One node. Goodput and p99 are ranges over the rounds. "Failed" means timed out (30 s), reset or another status; "shed" means answered `503`. Main's p99 in run 2 counts from each request's scheduled start, while its queue built up across the run: that run took 55 minutes against 11 for L = 256.

| Offered | #135 (main) | before (main) | after, L = 256 | after, L = 32 |
|---|---|---|---|---|
| 2,022 req/s (run 1) | 60 % step: no error | 2,010 goodput, p99 5.1–6.0 ms, 0 failed | 2,010, p99 5.1–6.6 ms, 0 shed | 2,010, p99 4.2–5.2 ms, 0 shed |
| 2,528 req/s (run 1) | 70 % (2,353): p99 273 ms, 80,296 timeouts | 2,527, p99 7.3–10.5 ms, 0 failed | 2,527, p99 6.6–16.2 ms, 0 shed | 2,527, p99 8.7–10.7 ms, 2 shed |
| 3,370 req/s (run 1) | 80 to 100 %: collapse, goodput 269–776 | 3,365, p99 15.8–98.6 ms, 0 failed | 3,365, p99 8.5–9.0 ms, 0 shed | 3,365, p99 10.6–11.9 ms, 0 shed |
| 3,370 req/s (run 2) | (as above) | **124–212**, 62,472–64,228 failed, p99 755–944 s | **2,667–2,904**, 0 failed, 8,641–13,368 shed, p99 286–312 ms | 1,756–2,428, 0 failed, 18,161–31,595 shed, p99 52–87 ms |
| 5,055 req/s (run 2) | — | 310–416, 93,003–95,128 failed | **2,324–2,593**, 0 failed, 49,456–54,847 shed, p99 325–397 ms | 1,696–1,764, 0 failed, 66,035–67,407 shed, p99 77–96 ms |
| 6,740 req/s (run 2) | — | 543–746, 119,641–123,701 failed | **2,067–2,557**, 0 failed, 83,426–93,224 shed, p99 407–543 ms | 1,378–1,643, 0 failed, 101,701–106,996 shed, p99 94–112 ms |
| back to 1,685 req/s (run 2) | two of four rounds recovered | 197–254, 28,467–29,604 failed: no recovery | 1,667–1,672, 101–195 shed, p99 49–119 ms | 1,582–1,676, 9–1,907 shed, p99 28–81 ms |

Under overload, main stops serving: its goodput falls to 4 to 11 % of what is offered, the rest time out, and it does not recover when the load drops. With admission control, goodput holds at 2,067 to 2,904 req/s from 1× to 2× of 3,370, and every request it does not admit gets a `503` at once. When the load drops it serves the offered rate again.

## H4 on the overloaded run (run 2, L = 256 as shipped)

The harness judges against the `--overload-at` base (3,370 req/s) as C_rps, because `--overload-at` skips calibration. That base was above this node's capacity.

| Target (spec 02) | Result | Measured |
|---|---|---|
| (a) queue within Q and W | **fail** | Q held: `queue_full` sheds began as the 512 places filled (27,549 of them). W did not hold for the admitted. 286,298 requests were admitted after a wait, and the longest waited 184 to 256 ms per round, against W = 10 ms. A woken waiter is polled late on a saturated one-core runtime, and a permit it finds then admits it. L = 32 cut the longest wait to 71 to 82 ms. |
| (b) 503 with Retry-After | **pass** | 421,344 `503`s at 150 % and 200 %, none without `Retry-After`, and none failed in any other way. Reasons: 393,795 `wait_timeout` and 27,549 `queue_full`. Main had 646,364 failures and no `503`. |
| (c) 503 within 1 ms | **pass** | Once shed, a `503` took 4 to 5 µs at p99 inside the engine: its `Server-Timing` `total` minus its `admission_wait`. A `wait_timeout` `503` comes after its wait by design; with the wait, its p99 was 157 ms. |
| (d) admitted p99 within single-user + W | **backend-bound** (not met) | The admitted p99 at 150 % and 200 % was 325 to 543 ms, against single-user's 5.7 to 6.1 ms + 10 ms. The connector's p99 rose to 127 to 200 ms (single-user's: 3.3 to 3.9 ms), which by spec 02's rule makes it backend-bound. |
| (e) goodput ≥ 95 % of C_rps | **fail** against the base; met against #135's C_rps | Against the 3,370 req/s base: 68.6 % (61 to 76 %). Against #135's C_rps of 1,011 req/s: 204 to 256 %. Against this node's own goodput at the 100 % step: 78 to 89 %, so goodput falls as overload deepens. |
| (f) RSS within 110 % | pass | 102 % |
| (g) recovery within 5 s | **backend-bound** | Back at 1,685 req/s, goodput matched the offered rate, but p99 from 5 s into the step was 147 to 357 % of single-user, and 101 to 195 requests were still shed. |

Run 1 measured (d) and (e) only below overload. At 150 % and 200 % of #135's C_rps (1,517 and 2,022 req/s), L = 256 served 99 % of what was offered, with no shed, with p99 4.5 to 6.6 ms against single-user's 4.3 to 4.7 ms + 10 ms.

**What the run says about L.** W bounds only the wait before admission. With L = 256 on one core and a backend pool of 50, admitted requests queue inside the engine and in front of the connector pool instead, and their p99 reaches hundreds of milliseconds. L = 32 holds admitted p99 to 52 to 112 ms, but it lowers goodput to 1,378 to 2,428 req/s, below what the backend can serve. So the best L for this node lies between them, near the pool size. This build keeps section 7's proposal (L = 256), as Paul decided. Tuning L is a follow-up ticket; a run over L = 64, 96 and 128 on one node would show where (d) can be met without losing (e).

## Proposed wording (spec 02 and ADR 0020 left as they are)

- **H4 (c):** "A `503` is answered within 1 ms of the decision to shed it, server side (`Server-Timing` `total` minus `admission_wait`). A `wait_timeout` `503` is sent W after arrival by design."
- **H4 (e):** name the C_rps it is judged against: the same node's, calibrated in the same run. A base given by hand, as with `--overload-at`, can sit above the node's capacity, as it did here.
- **Section 7, "Rules":** "at most L requests in flight *per node, sized to its cores and its connector pool*". The run above shows that L larger than the pool moves the queue from the admission layer into the engine, where W does not bound it.

## Decided by Paul (Dec 9, 2026)

1. **The reason header** (ADR 0020 open question 4): `x-mokeql-overload-reason` is kept as named.
2. **L, Q and W** (open question 5): they stay at L = 256, Q = 512 and W = 10 ms, as constants, in this build. A follow-up ticket tunes L and adds settings.
3. **`/mcp`'s overload code:** the server-defined code -32001, not -32600. It is one named constant (`mcp::OVERLOADED`).
4. **H4 (d) and (e) under deep overload:** #164 closes as built, with the numbers above; tuning L is the follow-up.
