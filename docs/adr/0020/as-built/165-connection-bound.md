# As built: a connection bound per node, 65,536 by default, and the same 503 past it (#165)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 4 ("Connections"), and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H6. Ticket [#165](https://github.com/pyowell/mokeql/issues/165). It reuses [#164](https://github.com/pyowell/mokeql/issues/164)'s `503` ([as-built note](164-admission-control.md)) and is measured with [#135](https://github.com/pyowell/mokeql/issues/135)'s fleet harness ([as-built note](135-first-load-test.md)). The run's reports are summed up in [165-connection-bound.json](165-connection-bound.json), beside this note.

## What was built

| Part | Where | What it does |
|---|---|---|
| The serve loop | `crates/engine/src/serve.rs` (new, MokeQL's own), called from `bin/engine/main.rs` | Replaces `axum::serve`, which exposes no connection setting. Each accepted connection is served as `axum::serve` served it: hyper-util's `auto::Builder` (HTTP/1.1 with keep-alive and HTTP/2 with prior knowledge on one port), upgrades on for the GraphQL WebSocket, the peer's address as `ConnectInfo`, the same accept-error handling (a connection error is skipped; any other error waits 1 s) and the same graceful shutdown (stop accepting, `graceful_shutdown` on every connection, wait for them). `TCP_NODELAY` stays unset, as before. |
| The bound | `crates/admission/src/connections.rs` (new) | `ConnectionBound`: at most `max` connections hold a `Slot`. One compare-and-swap per accepted connection, no lock. The slot lives in the connection's socket wrapper (`Held` in `serve.rs`), so it is given back when the socket is dropped: for a GraphQL WebSocket, when the WebSocket closes, not at its `101`, when hyper hands the socket on. |
| Past the bound | `serve.rs`, `crates/admission/src/layer.rs` | The connection is accepted and its first request is read: its head, and its body up to 64 KiB (`REFUSED_BODY_READ`), since closing a socket with unread bytes resets it and can lose the answer. The request is marked `admission::ConnectionRefused` and routed, and the admission layer answers it with **the same `503` as its own**: #164's builder (the GraphQL error body, or the JSON-RPC error with code -32001 on `/mcp`), `Retry-After: 1`, `x-mokeql-overload-reason: connection_bound` (a new `admission::Shed::ConnectionBound`) and `Server-Timing` `total`. Answered inside the router, it passes CORS and compression like every other answer, and a CORS preflight is answered by the CORS layer. HTTP/1.1 is served with keep-alive off, so the connection closes after the answer; HTTP/2 is shut down gracefully (GOAWAY) once its first request has come. Nothing waits for a slot. A connection past the bound that sends nothing is dropped after 5 s (section 4's header-read timeout). The marker costs the admission layer one extensions lookup per request. |
| Exempt paths past the bound | the admission layer's `classify` | `/health`, `/metrics`, `/metadata` and `/metadata-hash`, #164's exempt paths, are served on a connection past the bound, which is then closed, so a node can be probed and read while it refuses connections. |
| The setting | `bin/engine/main.rs`, one block at the end of `ServerOptions` | `--max-connections <COUNT>`, or `MOKEQL_MAX_CONNECTIONS`, default **65,536** (`engine::DEFAULT_MAX_CONNECTIONS`). `0` is rejected at startup with exit status 2 ("0 is not allowed: it does not mean unlimited ..."). |
| Metrics | `admission::connections::render`, served at `GET /metrics` | Under #164's naming: gauges `mokeql_connections_open` (connections holding a slot) and `mokeql_connections_max` (the bound), and the counter `mokeql_connections_refused_total` (connections accepted past the bound; an exempt request on one is served and still counted). They are served after admission's, once the server has made its bound. |
| HTTP/2 settings | `serve.rs` | Section 4's proposals, as constants: 100 concurrent streams per connection (hyper's default is 200), a keep-alive ping every 30 s, closing the connection after a 10 s timeout. |
| The harness | `crates/latency-harness` (`open_loop.rs`, `fleet.rs`) | A `503` with the reason `connection_bound` is counted as **refused**, apart from admission's sheds, and its session's connection is dropped (the engine has closed it): at connect time (`connect.refused`) and in the steps (`refused`, each request of a refused session opens a connection of its own and is refused again). `fleet --over-bound-at <req/s>` runs only H6: each round one node with `--h6-sessions` sessions (72,090 by default) and the steps 10 % and 100 % of that rate, judged against its own 10 % step. H6 is now judged over every run over the bound (below). |

### Raising the bound

Pass a larger `--max-connections` (or `MOKEQL_MAX_CONNECTIONS`). Each connection is a file descriptor, so the process's open-files limit (`ulimit -n`, or the container's `nofile`) must be raised with it; past that limit, accepts fail and the server waits 1 s before trying again, as `axum::serve` did.

### Settings left out

- **Keep-alive idle timeout (120 s) and header-read timeout (5 s)** on connections under the bound: not set. hyper 1.10's header-read timeout starts whenever the connection waits for a request head, including while a keep-alive connection is idle, so 5 s of it would close every session that sends less often than every 5 s (the fleet workload's sessions send every 10 s on average). hyper has no idle timeout of its own. Both need a timer around the connection's reads, so they are left for the memory work (H3, ADR 0020 section 8's levers). The 5 s applies only to connections past the bound, as their whole lifetime.

### Known limits, for the memory work

- **Idle connections hold their slots.** With no idle or header-read timeout under the bound (above), a client that opens connections and sends nothing, or a byte now and then, keeps its slots until it closes them; 65,536 such connections would refuse every new one. Before the bound they cost file descriptors without limit. The idle timeout of section 4 is what frees them.
- **Refusals have no bound of their own.** Each connection past the bound is a task and a socket for at most 5 s. A flood of silent connections holds about its rate times 5 s of sockets, so the open-files limit should leave room above the bound.

### Provisional (ADR 0020, open question 5)

The setting's names, `--max-connections` and `MOKEQL_MAX_CONNECTIONS`, are provisional until operator settings are named (open question 5, Paul's). They are defined once, in the `ServerOptions` block "Connection settings" of `bin/engine/main.rs`. #173 adds L, Q and W beside it.

## Tests

- `crates/admission/src/connections.rs`: slots up to the bound, then none (counted as refused); a dropped slot frees its place; the metrics' Prometheus text.
- `crates/engine/src/serve.rs`, through a real listener and the serve loop: **connections up to the bound are served** and kept open; **past the bound, the first request gets the `503`** (status, `Retry-After: 1`, the reason header, the GraphQL body, and the JSON-RPC body with -32001 on `/mcp`) **and the connection is closed**, while the held connection is still served; **closing a connection frees a slot**; an exempt path past the bound is served, then closed; an HTTP/2 connection past the bound gets the `503` and is ended; **a WebSocket holds its slot after its `101`** until it closes; the `503` past the bound carries the CORS headers; a refused request with a 32 KiB body gets its `503`, not a reset; `0`, negative and non-numeric bounds are rejected.
- `crates/engine/src/admission_control.rs`, through a real `Router`: a request marked `ConnectionRefused` gets the `503` with `connection_bound` in its route's shape (GraphQL, and JSON-RPC on `/mcp`), and `/health` is served.
- `crates/engine/tests/connection_bound.rs`, the `mokeql` binary: **the bound is read from `--max-connections` and from `MOKEQL_MAX_CONNECTIONS`** (a bound of 1: the first connection is served, the second gets the `503` and is closed), and **`0` is rejected** from either, with exit status 2.
- `crates/latency-harness/src/fleet.rs`: H6 passes only when no run connected past the bound, every other session was refused with the bound's `503`, none failed, and the connected sessions' last step passed; it fails for a build with no bound and for a session that timed out.

## The run

| | |
|---|---|
| Command | `latency-harness fleet --workload crates/latency-harness/workloads/fleet.json --over-bound-at 1011 --rounds 3`, through `.github/boat/run`, on a boat large sandbox (8 vCPU, Linux x86-64), with #135's workload and layout: one node on core 0, HTTP/1.1, Postgres and ndc-postgres (pool of 50) on cores 2 to 5, the load generator on cores 6 and 7. |
| Load | 72,090 sessions (the bound of 65,536 plus 10 %), the steps 10 % and 100 % of 1,011 req/s (#135's C_rps and its H6 rate), 20 s each. The offered rate counts the refused sessions' requests too: at 100 %, about 919 req/s come from the connected sessions and 92 from the refused ones. |
| Builds, in one batch | **before**: `main` at `b4c06368`, the engine with no bound. **after**: this branch. The same harness (this branch's) measured both; each build ran its 3 rounds before the next started, each on a freshly started stack. |
| Date and length | 2026-12-09, 30 min (both builds and both measurements) |
| Infrastructure failures | None |
| What was measured | The build before the review fixes: the `503` past the bound was built in `serve.rs`, outside the router, from the request's head alone, and a slot was given back when hyper's connection future ended. The fleet workload opens no WebSocket and sends small bodies with no `Origin`, so the fixes (routing through the admission layer, the socket holding the slot, reading up to 64 KiB) change no measured path but the refusal's, which now takes one router call. The run was not repeated (one batched run per ticket). |

## Before and after

One node, 3 rounds each. Ratios are each round's step over the same round's 10 % step (#168), in round order.

| | #135 (main, once) | before (main) | after (this branch) |
|---|---|---|---|
| Sessions connected | 72,090 of 72,090 | 72,090 of 72,090, every round | **65,536** of 72,090, every round: exactly the bound |
| Refused with the `503` at connect | 0 | 0 | **6,554 per round, every extra session** (19,662 in all), each with `Retry-After: 1` and `connection_bound`, and closed |
| Failed or timed out at connect | 0 | 0 | **0** |
| Refused in the steps (the refused sessions trying again) | — | 0 | 175 to 177 at 10 %, 1,864 to 1,877 at 100 %, all the `503`, none failed |
| Connect phase | 129.5 s | 95, 139 and 133 s | 222, 192 and 147 s |
| 100 % step: goodput of the connected sessions | 998 req/s | 1,015 req/s | 852, 921 and 922 req/s (of about 919 offered to them) |
| 100 % step: p99 of the connected sessions | 11.4 ms | 49.5, 7.4 and 38.3 ms | 3,507, 54.3 and 21.6 ms |
| ... against the 10 % step | 172 % (of single-user) | 531, 110 and 178 % (median 178 %) | 7,047, 395 and 150 % (median 395 %) |
| ... connector p99 against the 10 % step | 188 % | 824, 164 and 315 % | 2,332, 376 and 169 % |
| Errors and admission sheds at 100 % | 0 | 0 | 0 errors; 1,406 `wait_timeout` sheds in round 1, none in rounds 2 and 3 |
| H6 as judged | fail | **fail** (no bound) | **backend-bound** |

**Round 1 of each build ran on a cold backend.** Each build's stack was started afresh, and each build's worst round is its first. On the after build, the connector was slow from the start of round 1: its p50 was 5.8 ms at the 10 % step, against 1.9 to 2.0 ms in rounds 2 and 3, and 51 ms at the 100 % step. Behind it, admitted requests queued, admission shed 1,406 of them (`wait_timeout`, the longest wait 388 ms), and p99 reached 3.5 s. Rounds 2 and 3 had no error and no shed.

## H6 against the ticket's "Done when"

- **10 % more connections than the bound, every extra one answered with the `503`, none timed out: met.** In each of the 3 rounds, 65,536 sessions connected and all 6,554 others got the `503` (`Retry-After: 1`, `connection_bound`) and were closed, with no error and no timeout. During the steps, another 2,039 to 2,054 requests per round from refused sessions got the same `503`; none failed. `main` accepted all 72,090 in every round.
- **The existing sessions' p99 within H2's 105 %: not met, backend-bound.** At the 100 % step, the connected sessions' p99 was 150 to 7,047 % of the 10 % step (median 395 %), and the connector's p99 rose with it (169 to 2,332 %). By spec 02's rule that is backend-bound, as #135's H6 was (172 %, connector 188 %) and as main's was in this run (110 to 531 %, connector 164 to 824 %). The two builds' spreads overlap, and round 1 of each was the cold-backend round. This run cannot tell whether turning connections away costs the connected sessions anything: about 93 refusals a second, each a TCP handshake and a `503`, cost far less than the backend's swings. As the ticket's limits ask, the numbers are reported and the run was not repeated.

## Proposed wording (spec 02 and ADR 0020 left as they are)

- **H6, "Checked by":** "The step test opens 10 % more connections than the bound; the sessions refused keep sending at their rate, each request on a new connection, so the node turns connections away throughout the steps. It reports how each was answered, and the connected sessions' p99 against **the same node at the bound with no extra sessions, paired within rounds**." Judging against the run's own 10 % step mixes H2's flatness at C_rps, which the backend did not hold here, with the bound's own cost.
- **ADR 0020 section 4:** "The header-read timeout applies to connections past the bound. On connections under it, it waits for the idle timeout's timer: hyper's header-read timeout also runs while a keep-alive connection is idle."

## Open for Paul

- **The setting's names** (`--max-connections`, `MOKEQL_MAX_CONNECTIONS`): provisional, ADR 0020 open question 5.
- **Exempt paths past the bound:** `/health`, `/metrics` and the metadata routes are served on a connection past the bound, then it is closed, following #164's exemptions; every other route gets the `503`. A balancer whose health check opens a new connection therefore still sees the node as healthy while it refuses connections. Answering `503` there too would take the node out of rotation for new connections instead.
