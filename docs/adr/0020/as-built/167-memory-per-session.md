# As built: memory per idle session, parked HTTP/1.1 connections and never-indexed HTTP/2 headers (#167)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), sections 4 ("Connections") and 8 (memory per session), and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s target H3. Ticket [#167](https://github.com/pyowell/mokeql/issues/167). It tunes [#165](https://github.com/pyowell/mokeql/issues/165)'s serve loop ([as-built note](165-connection-bound.md)) and is measured with [#135](https://github.com/pyowell/mokeql/issues/135)'s fleet harness ([as-built note](135-first-load-test.md)) and [#134](https://github.com/pyowell/mokeql/issues/134)'s H3 memory pass ([as-built note](134-harness-open-loop-and-sessions.md)). The paired run's figures are in [167-memory-per-session.json](167-memory-per-session.json), beside this note.

**Paul's decisions of Dec 9, 2026**, taken after a first run of this change:

- the HTTP/2 budget is **40 KiB**, not 32 KiB, and h2 is not patched;
- H3's growth is judged against the **budget**, not the measured figure;
- the idle timeout is made longer than the load test's longest gap between a session's requests (so the load test sees no errors);
- parking's own cost is measured.

The spec (02, H3) and ADR 0020 (sections 8 and its summary) are updated with the first two in this change.

## Result

One batched paired run on a boat large sandbox (8 cores): main (f7904210) against this change. The two builds differ only in `crates/engine/src/serve.rs` and use one harness. Fleet rounds ran in the order before, after, after, before, after, before, before, after. The last round (after, round 4) was lost: the connection from the machine that started the run dropped during it, and the sandbox was deleted with it. So the medians are of **4 rounds before and 3 after**. The run was not repeated (one run per the ticket).

| Target | Before (main) | After | Met? |
|---|---|---|---|
| HTTP/1.1: ≤ 16 KiB (16,384 B) of RSS per idle session | 30,556.5 B | **3,381.2 B** (3,308.7, 3,416.1, 3,381.2) | **Yes**, a ninth of main |
| HTTP/2: ≤ **40 KiB** (40,960 B) of RSS per idle session (restated) | 41,360.3 B, over | **40,631.5 B** (40,539.1, 40,658.1, 40,631.5) | **Yes**, every round; 329 B under at the median |
| HTTP/1.1 growth after the steps ≤ 10 % of the budget (1,638.4 B) | +326.7 B | +537.0 B (537.0, 412.0, 544.6) | **Yes** |
| HTTP/2 growth after the steps ≤ 10 % of the budget (4,096 B) | +1,562.2 B | **+1,083.2 B** (1,161.9, 1,069.5, 1,083.2) | **Yes**, a third less than main |
| Load-test errors and sheds | 0 and 0 | **0 and 0** in every step, every session connected (50,000) | **Yes** |
| Request latency at 10 % and 30 %, no worse than main | | HTTP/2 better at both steps; HTTP/1.1 within ±1 % | **Mostly**: HTTP/1.1 at 10 % is 0.9 % (p50) and 0.1 % (p99) higher at the median, within the spread of the rounds (below) |
| Heap per idle session (engine's own count, `tests/idle_connection_memory.rs`) | HTTP/1.1 28,468 B; HTTP/2 36,691 B, then 47,270 B after 20 more requests (**+28.8 %**) | HTTP/1.1 **1,708 B**; HTTP/2 37,304 B, then 37,304 B (**+0.0 %**) | HTTP/2 growth stopped |

### Latency, p50 / p99 in µs, per round

| HTTP | Step | Before r1 | Before r2 | Before r3 | Before r4 | **Before median** | After r1 | After r2 | After r3 | **After median** | Change |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1.1 | 10 % | 2,644 / 4,376 | 2,684 / 4,593 | 2,670 / 4,519 | 2,815 / 4,838 | **2,677 / 4,556** | 2,586 / 4,240 | 2,889 / 5,083 | 2,702 / 4,562 | **2,702 / 4,562** | **+0.9 % / +0.1 %** |
| 1.1 | 30 % | 2,603 / 4,711 | 2,536 / 4,589 | 2,572 / 4,838 | 2,610 / 4,772 | **2,587 / 4,741** | 2,548 / 4,636 | 2,803 / 5,425 | 2,573 / 4,733 | **2,573 / 4,733** | −0.6 % / −0.2 % |
| 2 | 10 % | 2,726 / 4,715 | 2,767 / 4,842 | 2,693 / 4,638 | 2,863 / 5,156 | **2,746 / 4,779** | 3,144 / 5,750 | 2,669 / 4,654 | 2,631 / 4,437 | **2,669 / 4,654** | −2.8 % / −2.6 % |
| 2 | 30 % | 2,819 / 5,262 | 2,710 / 5,233 | 2,691 / 5,240 | 2,806 / 5,471 | **2,758 / 5,251** | 2,887 / 5,924 | 2,623 / 4,833 | 2,571 / 4,889 | **2,623 / 4,889** | −4.9 % / −6.9 % |

**Reading them.** HTTP/2 is faster after the change at both steps, by 2.6 to 6.9 %. HTTP/1.1 at 30 % is level (−0.6 % and −0.2 %). HTTP/1.1 at 10 % is **24 µs (0.9 %) slower at p50 and 6 µs (0.1 %) slower at p99** at the median. That is inside the spread of the rounds: main's own four rounds span 171 µs at p50, and the after rounds 2,586 to 2,889 µs. Paired in time, after was faster in round 1 (−58 µs) and slower in rounds 2 and 3 (+205 µs and +32 µs). This run does not show HTTP/1.1 at 10 % worse than main, and it does not prove it no worse. The slowest figures after the change are single rounds (HTTP/2 r1, HTTP/1.1 r2), each slower than every round of main at the same step. Every 30 % step, before and after, had its connector p99 at 100 to 165 % of the 10 % step: the backend's own share of the tail moves with it. Unlike the first run, no step was backend-bound by hundreds of milliseconds, so these figures can be compared.

### Parking's own cost

`crates/engine/tests/parking_cost.rs` (new; ignored by default, as it is a measurement) serves a tiny route through `engine::serve` to 100 connections from a client that allocates nothing. It measures each request's latency on loopback, and the heap allocations made per request (the server's, with parking's own work during the gaps). It does that in two phases: **busy** (a connection's requests milliseconds apart, never parked) and **after 3 s idle** (each request the first after a park in this change, so it builds a new hyper connection; main never parks). Release builds, two passes of each build, alternating:

| | Before pass 1 | Before pass 2 | After pass 1 | After pass 2 |
|---|---|---|---|---|
| Busy: p50 / p99 (µs) | 29.7 / 53.2 | 28.9 / 55.2 | 29.8 / 49.2 | 36.4 / 50.8 |
| Busy: allocations, bytes per request | 15.0, 1,392 B | 15.0, 1,392 B | 16.0, 1,504 B | 16.0, 1,504 B |
| After 3 s idle: p50 / p99 (µs) | 35.0 / 198.6 | 37.6 / 230.7 | 36.0 / 217.3 | 37.9 / 241.1 |
| After 3 s idle: allocations, bytes per request | 15.0, 1,393 B | 15.0, 1,393 B | **28.0, 27,873 B** | **28.0, 27,873 B** |

**Parking costs the first request after an idle period about 0.3 to 1 µs at p50 and 10 to 19 µs at p99**, measured on loopback. That is measurable in the p99, at the microsecond scale (+4.5 to +9.4 % of a 200 to 240 µs tail), and 13 more allocations totalling 26.5 KB: the hyper connection and its read and write buffers, made again. Against a request of about 2.7 ms end to end in the load test it is under 0.04 % at p50 and under 1 % at p99, and the load test's HTTP/1.1 figures above do not separate it from noise. On a busy connection the change adds one allocation of 112 B per request: the in-flight guard in the response body. Busy latency is level in pass 1. Pass 2's busy p50 (36.4 µs) was noisy: its p99 was lower than main's.

## What was built

All in `crates/engine/src/serve.rs` (MokeQL's own file), under the connection bound and #164's `503`, which are unchanged.

| Part | What it does |
|---|---|
| Protocol by first bytes | A connection under the bound is read until its first bytes tell HTTP/2's 24-byte preface from anything else, as hyper-util's `auto::Builder` tells them. The bytes are kept and served first. HTTP/1.1 is then served by hyper's `http1` connection, HTTP/2 by its `http2` connection, each built once per server. Connections past the bound still use #165's path, unchanged. |
| **Parking idle HTTP/1.1 connections** | hyper keeps an HTTP/1.1 connection's 8 KiB read buffer (`INIT_BUFFER_SIZE`, also the smallest `max_buf_size` it accepts) and its 8 KiB header write buffer for as long as the connection is open. So once a connection has served a request and none has started for `PARK_AFTER` (1 s, checked once per period, so parked 1 to 2 s after its last request), with none in flight and its answer flushed, it is **parked**. `graceful_shutdown` ends hyper's idle connection. The socket wrapper (`Held`) ignores the shutdown while parking, so the socket stays open. `into_parts` gives back the socket, the service and any bytes hyper had read. The task then waits for the socket to be readable, holding only the socket, its slot and its counters. The next bytes start a new hyper connection, which serves the old one's unread bytes first. Upgrades (the GraphQL WebSocket) end the loop as before. No change to hyper. |
| **Keep-alive idle timeout: 600 s** | A connection with no request for 600 s is closed: HTTP/1.1 from its last request; HTTP/2 by GOAWAY once no stream has started for 4 checks of 150 s (600 to 750 s). Why 600 s, not section 4's 120 s: below. |
| Header-read timeout: 5 s | ADR 0020 section 4's, now also under the bound. A connection must send its first bytes within 5 s. Each HTTP/1.1 request head then has hyper's own 5 s timer, which starts when hyper waits for a head, so a first request has up to 10 s. #165 left this out under the bound because hyper's timer also runs while a keep-alive connection is idle. A parked connection has no hyper connection, so the timer no longer runs while it is idle. |
| **Never-indexed HTTP/2 headers** | The fix for HTTP/2's growth. HPACK's encoder adds each response header it has not seen to the connection's dynamic table, up to the 4,096 B the client allows. `server-timing` and `traceresponse` are new in every response and `date` every second, so each connection's table filled with headers sent once, and its memory grew with the requests it served. On HTTP/2 those three (`NEVER_INDEXED`) are marked sensitive, which HPACK sends as never indexed. Headers that repeat are still indexed. hyper adds `date` after the service, so `auto_date_header(false)` turns that off and the serve loop adds `date` itself (an IMF-fixdate, cached once a second in a thread-local). |
| HTTP/2 settings | Unchanged from #165: 100 concurrent streams per connection, a keep-alive ping every 30 s with a 10 s timeout. |
| Activity tracking | The hyper service counts requests started and in flight. The in-flight guard lives in the response body, so a streamed answer counts until its last byte, and the socket wrapper notes a write not yet flushed. One relaxed atomic increment and one decrement per request. |
| The harness | `crates/latency-harness`: `fleet --memory-at <req/s>` runs only the H3 pass: per round, one node over HTTP/1.1, then one over HTTP/2, at 10 % and 30 % of the rate, with no calibration or single-user pass. H3 now uses the 40 KiB HTTP/2 budget, and reports growth in bytes (`growth_bytes`) judged against 10 % of the budget (`memory::leak_bound_bytes`). The percentage of the first figure is still reported. |

### Why the idle timeout is 600 s

Section 4 proposed 120 s, reasoning from a session that sends every 10 s (the workload's rate per session at 100 %). The first run of this change kept 120 s and counted **1,233 errors** on HTTP/1.1 and 3 on HTTP/2: the engine closed connections idle for 120 s, and the harness's sessions sent on them without reconnecting.

The load test's longest gap between a session's requests:

- **A session's rate at a step.** It is the step's share of the stated rate over the sessions. At the one-node run's 10 % step that is 337 req/s over 50,000 sessions, one request every 148 s on average. Gaps are exponential, so long ones are common at light steps.
- **The one-node run (the longest pass).** It is the connect phase (38 to 116 s measured for 50,000 sessions), 5 s idle, ten steps of 20 s (10 to 100 %) and 5 s idle. The chance that a session sends nothing through all ten steps is e^−(0.00674 × 20 × 55) = 6 × 10^−4, about 30 sessions a pass. So some gaps last a whole pass, about **330 s** at most.
- **Other passes are shorter.** Overload is four steps after its connect phase. H6's over-bound pass is one or two steps after connecting 72,090 sessions. The memory pass is two steps.
- **600 s is 1.8 times the longest pass.** It also covers the open loop's own 60 s steps (`latency-harness open-loop` on `fleet.json`): there a session is still silent 600 s after connecting (at least 479 s of steps at 10, 20, 30 % ...) with probability about 5 × 10^−10, about 2 × 10^−5 sessions over 50,000.

The cost is small. A parked HTTP/1.1 connection holds about 1.7 KiB of heap and its socket for up to 600 s; an idle HTTP/2 one holds its 40 KiB. Both are within H3's budget, which already counts every connected session. The connection bound (65,536) still caps how many there are.

## Where the bytes are

From the engine's own heap count (a counting global allocator, 200 connections per protocol, the server's live heap divided by the connections, by size class). These are heap bytes asked for, not RSS. RSS adds mimalloc's overhead and pages; the kernel's socket buffers are outside both.

| Connection | Before | After | What the big blocks are |
|---|---|---|---|
| HTTP/1.1, idle | 28,468 B: one 16 KiB block, one 8 KiB, one 2,304 B, small ones | **1,708 B**: one 1,408 B block (the connection's task), 256 B, 40 B | The 16 KiB and 8 KiB blocks are hyper's read and header-write buffers. Both are dropped with hyper's connection when it is parked. |
| HTTP/1.1, just answered | 28,468 B | 28,500 B | Unchanged while busy: parking happens only between requests. |
| HTTP/2, idle after 1 request | 36,691 B | 37,304 B | One 16 KiB block (h2's `FramedWrite` buffer), one 8 KiB (`FramedRead`'s codec buffer), one 4 KiB (the HPACK decoder's buffer), and four of 1 to 2 KiB (stream store, HPACK tables, settings, the task). None of these sizes is a setting of hyper or h2. After the change it is about 0.6 KiB more: the serve loop's own state per connection. |
| HTTP/2, idle after 21 requests | 47,270 B (+28.8 %): small blocks for the table's entries, and a second 8 KiB block | **37,304 B (+0.0 %)** | The encoder's table no longer fills with headers sent once. |

### HTTP/2: why 40 KiB and not 32 KiB

About 28 KiB of an idle HTTP/2 session's 37.3 KiB of heap is three buffers h2 allocates for every connection and keeps while it is idle: 16 KiB to write, 8 KiB to read, 4 KiB for HPACK. Neither hyper nor h2 has a setting for their sizes. Getting under 32 KiB would mean a patched h2, which Paul decided against (Dec 9). Settings looked at and not taken:

- **SETTINGS_HEADER_TABLE_SIZE** (the decoder's table, filled by the client) would save at most 4 KiB, but the session's bearer token and `x-mokeql-*` headers would then be re-sent and re-decoded with every request. That is not speed-neutral.
- **`max_send_buf_size`, window sizes, `max_frame_size` and `max_header_list_size`** bound buffers that grow under load, not ones an idle connection holds.
- **Fewer concurrent streams** saves nothing: streams are not preallocated.

With the budget at 40 KiB, every round after the change is within it (40,539 to 40,658 B of RSS); main is over it (41,316 to 41,446 B).

### HTTP/1.1 growth

RSS per idle HTTP/1.1 session grows by about 0.4 to 0.5 KiB after the steps (main: about 0.3 KiB). The live heap does not grow (the heap test: 1,708 B idle before and after its requests). These are pages mimalloc keeps after the steps, when connections were unparked with their buffers. Against the budget's 10 % (1,638.4 B) that is a third of the bound. Against the old rule, 10 % of the figure itself (about 340 B of a 3.4 KiB figure), it failed. That is why Paul restated the rule against the budget.

## Measurement details

- **TIME_WAIT capped.** The run capped the sandbox's TIME_WAIT sockets (`net.ipv4.tcp_max_tw_buckets=4096`) for both builds alike. In the first run, the client ports of one pass were still in TIME_WAIT when the next pass bound them, and up to a quarter of a pass's sessions failed to connect. This time every pass connected all 50,000 sessions.
- **The heap figures and the parking cost** come from the same run, from the test binaries of each build.
- **The first run (Dec 9, before Paul's decisions)** had a 120 s idle timeout, no TIME_WAIT cap and three rounds. Its numbers are superseded by these: the same memory figures, errors from the idle timeout, and latency it could not settle, because several 30 % steps were backend-bound by hundreds of milliseconds.

## Provisional (ADR 0020, open question 5)

The values are constants in `serve.rs`, not operator settings:

- `KEEP_ALIVE_IDLE`: 600 s (Paul's decision above; section 4 still proposes 120 s);
- `HEADER_READ_TIMEOUT`: 5 s;
- `PARK_AFTER`: 1 s, this ticket's own choice: long enough that a session sending a burst keeps its hyper connection between requests, short enough that idle sessions hold no buffers;
- `NEVER_INDEXED`: `server-timing`, `traceresponse` and `date`.

Names, and whether any of them becomes a setting, wait for open question 5.

**Proposed wording for ADR 0020 section 4** (not edited here): "Keep-alive idle timeout: 600 s. Longer than the load test's longest gap between a session's requests (about 330 s at its lightest steps), so a quiet session keeps its connection; a parked HTTP/1.1 connection costs about 1.7 KiB meanwhile."

## Tests

- `crates/engine/tests/idle_connection_memory.rs` (new), through `engine::serve`, fails on main and passes here:
  - an idle HTTP/1.1 session holds at most 4,096 B of heap;
  - an idle HTTP/2 session grows by at most 10 % and at most 128 B with 20 more requests spread over four seconds.

  It prints the breakdowns above.
- `crates/engine/tests/parking_cost.rs` (new, ignored by default): the measurement above.
- `crates/engine/src/serve.rs`, through a real listener and the serve loop:
  - an idle HTTP/1.1 connection is parked, then serves its next request, several times;
  - a request head that arrives across a park is served whole;
  - an idle HTTP/1.1 connection is closed after the idle timeout, and an HTTP/2 one is sent GOAWAY;
  - a connection that sends nothing, or a head too slowly, is closed after the header-read timeout;
  - shutting down closes a parked connection at once;
  - on HTTP/2, only `server-timing`, `traceresponse` and `date` are sent never indexed, and every response has a `date`;
  - `http_date` gives IMF-fixdates;
  - the first bytes name the protocol and are kept.

  #165's tests pass unchanged.
- `crates/latency-harness`:
  - `--memory-at` runs one node over each HTTP version per round;
  - H3's growth is judged against 10 % of the budget (`growth_is_judged_against_the_budget`).

**Changed expectation:** `memory::tests::memory_per_session_is_the_idle_rise_over_the_sessions` now expects HTTP/2's budget to be 40,960 B, not 32,768 B (Paul's decision).
