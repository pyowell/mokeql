# HTTP audit log

Set `MOKEQL_AUDIT_LOG=on` before starting a node. The server reads the setting
once. Unset or `off` leaves auditing disabled, with no writer or request
record. Unrecognized values (including `true`, `1` and `ON`) keep auditing
disabled and cause one startup warning without echoing the value.
Collect JSON lines from stdout separately from the server's ordinary
startup messages. Keep stdout trace export off when collecting audit records.

## What a record means

An **audit event** describes one HTTP request to `/graphql` or `/mcp`. A joined
request has its own event even when it shares a connector flight. The event
does not describe a connection, a WebSocket message, or a stdio exchange.
An OPTIONS preflight returning 200 and a WebSocket upgrade returning 101
count as successful HTTP exchanges. Neither means a query ran. GraphQL
over WebSocket after the handshake is unaudited.
Trace sampling has no bearing on whether a request produces an event.

**Identity** is the resolved role after authorization. A role requested by a
caller can be denied, or an emulating caller can supply an arbitrary role.
Neither supplies an audit identity. A null role means no reportable role.
The session interface does not carry a verified token subject, so there is
no principal field. A session variable is never a substitute.

**Outcome** describes the request separately from HTTP status. For example,
a GraphQL validation error, a persisted-query miss and a successful query
can all have status 200. A cancellation means the server stopped processing
a request before completing its response body. Finishing a body does not
prove that the peer received the bytes.

| JSON field | Meaning |
| --- | --- |
| `timestamp_ms` | Completion time in Unix milliseconds |
| `request_id` | Process-local sequence number allocated at HTTP dispatch. Independent of inbound headers, trace IDs and JSON-RPC IDs. Restarts reset it. |
| `endpoint` | `/graphql` or `/mcp` |
| `operation` | GraphQL `query`, `mutation` or `subscription` from execution. MCP `rpc` after session resolution, or `tools/call` when the typed tool error confirms it. Otherwise `unknown`. |
| `role` | Authorized role of 1–64 UTF-8 bytes without control characters, otherwise null. Long roles are never truncated. |
| `status` | HTTP status if available, otherwise null |
| `outcome` | `success`, `denied`, `malformed`, `rejected`, `overloaded`, `server_error`, `cancelled`, `graphql_error`, `persisted_query_miss`, `json_rpc_error`, `tool_error` or `unclassified` |
| `latency_us` | Monotonic elapsed microseconds from HTTP dispatch through body completion or cancellation. Client measurements include additional transport time. |

Protocol errors can have a non-200 status. A failed upload counts as
`cancelled` even if middleware created a 500 response. For GraphQL, the
handler reports its typed outcome. With plugins, a persisted-query miss can
also precede the handler. Only the exact constant rejection frame is recognized
before compression. Other authorized HTTP 200 replies that bypass the handler
are `unclassified`. A plugin that replaces an executed result does not rewrite
the execution outcome. The audit log neither decodes nor stores bodies.

## Capacity and failure behavior

There is one writer thread and one bounded channel per enabled node. The
writer sleeps for 1 ms after waking on an idle queue to let a burst arrive,
then drains directly into a reusable 512-byte line buffer. A request makes
one nonwaiting send attempt. No session owns an audit queue, task or history.
The connection holds one shared node pointer in place of its shared router.
Only active covered requests allocate a guard, including requests waiting
for admission. The admission and connection limits are unchanged.

During that 1 ms sleep the writer holds the first event and the queue
can accept at most 256 more. Any further arrivals before draining starts
are dropped. Scheduling can extend the sleep. This burst limit is not a
throughput guarantee or a fixed cap per millisecond while actively draining.

The compile-time bound is 104 bytes per event, or **26,624 bytes for 256
slots** plus one event with the writer, channel bookkeeping and the thread
stack. Only the validated role can contribute variable text. No header,
credential, session map, token subject, query, argument, result, error text
or span is part of the event. The writer never prints sink errors.

The node exports four unlabelled counters at `/metrics`.

- `mokeql_audit_written_total` counts completed writes.
- `mokeql_audit_dropped_total` counts events refused by a full or closed
  channel and queued events abandoned at the shutdown deadline.
- `mokeql_audit_write_failures_total` counts failed records. No retry follows
  a failed or partial write.
- `mokeql_audit_drain_timeouts_total` counts expired shutdown waits.

After connections finish, shutdown waits up to 250 ms for the writer.
At timeout the node counts and abandons the queued records immediately.
One write in progress can still finish. The listener has already closed,
so a final scrape cannot be relied upon to see the shutdown counters.
This is a best-effort log. Consumers must tolerate gaps and incomplete lines.

## Measurement requirements and limits

[Spec 13](spec/13-observability.md) puts audit writes behind a bounded queue with a
background writer. For #214, compare three candidate configurations against `main`
on boat. Run with auditing off, then with auditing on under both healthy and
stalled sink conditions. Follow [spec 14](spec/14-benchmarking-plan.md) with matching
`/graphql` and `/mcp` workloads on the same machine, metadata and connector.
Record the sandbox type and keep the 3% instruction regression gate.
Full latency runs and memory profiling are [on demand](spec/14-benchmarking-plan.md#expensive-checks-run-on-demand).

Measure [client wall time](spec/02-north-star-and-latency-budget.md#north-star-metric)
from the first request byte sent through the last response byte received. Report
p50, p95 and p99 by endpoint, operation, role and cache outcome. Track p99.9
separately. The [500,000-session targets](spec/02-north-star-and-latency-budget.md#high-concurrency)
remain **unmeasured** here. A fixed queue per node alone cannot establish fleet
latency or memory per idle session.

**Queue.** Rust’s [bounded channel](https://doc.rust-lang.org/std/sync/mpsc/fn.sync_channel.html)
limits the number of events. For inline events, the queued payload occupies at most
`capacity × size_of::<Event>()` bytes. Account separately for channel bookkeeping,
heap allocations and writer buffers ([`size_of`](https://doc.rust-lang.org/std/mem/fn.size_of.html)).
[`try_send`](https://doc.rust-lang.org/std/sync/mpsc/struct.SyncSender.html#method.try_send)
returns immediately on a full queue or disconnected receiver. Successful enqueue
does not guarantee delivery.

**Standard output.** Rust’s [stdout handles](https://doc.rust-lang.org/std/io/fn.stdout.html)
share a lock. The writer uses a duplicate descriptor on Unix. On Linux and
macOS it waits up to 500 ms for a writable descriptor before each write.
A timeout counts as a failed write. This leaves room on a Linux pipe for
ordinary shutdown diagnostics. Other producers, including stdout trace
export, can still fill the [pipe](https://doc.rust-lang.org/std/io/fn.pipe.html#behavior)
themselves. The audit deadline only bounds the wait for the audit writer.

**Shutdown.** Dropping all senders leaves [buffered events available to drain](https://doc.rust-lang.org/std/sync/mpsc/struct.Receiver.html#method.recv).
A deadline can bound how long the server waits. It cannot guarantee a complete
drain. [Joining the writer](https://doc.rust-lang.org/std/thread/struct.JoinHandle.html)
waits for it to finish. Dropping the handle detaches the thread, so a blocked
write can still complete after the deadline.

## Loopback comparison for #214

After the OAuth, connector and self-hosting changes, the on-demand
`paired_latency` test compared the branch with `main` at `cbfaf987a`.
Both binaries were release builds with 16 codegen units on one large boat
sandbox. Each comparison rotated four configurations over five rounds,
using one warm HTTP/1.1 connection at concurrency one, a synthetic JWT for
`user`, default caches and no external connector. Each case repeated the
same request 3,000 times after 100 warm-ups. The persisted id always missed.
The denial requested a disallowed role. Other cache hits were not stratified.
The stalled pipe filled before measurement. Healthy stdout had no drops.

The client timed each prepared request through reading the last response
byte. Each placement used the same binaries. The server ran on CPU 2 and
the client on CPU 6. In the control the writer inherited the server CPU
and the stdout reader shared the client CPU. The second run moved only
the writer to CPU 4. The third also moved the reader to CPU 5. The test
verifies the requested thread masks on Linux.
CPU pinning is for measurement only. Production does not set affinity.

To repeat on boat, set `AUDIT_BASELINE_BIN` and `AUDIT_CANDIDATE_BIN`
to absolute release binary paths, set `AUDIT_SERVER_CPU=2` and run the
optimized HTTP audit test binary from the engine crate with
`taskset -c 6` and `--ignored --exact paired_latency --nocapture`. Add
`AUDIT_WRITER_CPU=4`, then also `AUDIT_READER_CPU=5`, for the other runs.
Choose distinct CPUs available to the sandbox.

### Separate server, writer, client and reader CPUs

Cells show median round p50 / median round p99 in µs.

| Request | main | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: |
| GraphQL query root | 206.0 / 278.6 | 197.5 / 259.1 | 202.0 / 337.6 | 187.5 / 279.6 |
| GraphQL validation error | 188.3 / 292.6 | 193.2 / 251.4 | 196.9 / 344.2 | 185.1 / 313.7 |
| Persisted-query miss | 163.1 / 270.5 | 188.3 / 287.1 | 190.4 / 374.4 | 171.7 / 238.8 |
| Legacy tools/list | 168.2 / 232.6 | 166.4 / 258.3 | 157.1 / 258.8 | 158.6 / 281.9 |
| Modern tools/list | 160.2 / 240.1 | 166.3 / 526.2 | 178.2 / 308.4 | 175.6 / 224.9 |
| Modern unknown tool | 172.6 / 240.9 | 168.8 / 352.0 | 172.9 / 267.3 | 156.1 / 237.1 |
| Legacy tool argument error | 150.0 / 224.5 | 169.6 / 263.3 | 179.5 / 246.3 | 165.6 / 234.5 |
| MCP role denied | 127.4 / 198.2 | 133.9 / 248.3 | 148.4 / 248.1 | 125.1 / 201.2 |
| Malformed GraphQL body | 159.0 / 216.9 | 164.5 / 234.5 | 173.7 / 332.9 | 148.8 / 231.2 |

With all four CPUs separate, median round enabled p99 was higher on all
nine paths. The largest increase was malformed GraphQL (+116.0 µs).
The paired enabled p99 ratios ranged from 0.99 to 1.34. Treat the elevated
tails as an observed cost of opting in. Even with auditing off, modern
tools/list reached 526.2 µs p99 versus 240.1 µs on main, with a paired
ratio of 2.36. This comparison cannot separate all sources of variation
or establish regression-free latency in either configuration.

### Paired ratios

Median of each round's p50 / p99 ratios to that round's main binary.
Above 1 means slower. These can differ from ratios of the medians above.

| Request | Off | On | Stalled |
| --- | ---: | ---: | ---: |
| GraphQL query root | 0.92 / 0.93 | 0.97 / 1.11 | 1.03 / 1.00 |
| GraphQL validation error | 0.99 / 0.81 | 1.10 / 1.34 | 1.01 / 0.96 |
| Persisted-query miss | 1.10 / 0.85 | 1.11 / 1.25 | 0.98 / 0.77 |
| Legacy tools/list | 1.05 / 1.22 | 1.02 / 1.21 | 0.94 / 1.21 |
| Modern tools/list | 1.14 / 2.36 | 1.11 / 1.28 | 1.10 / 0.97 |
| Modern unknown tool | 1.11 / 1.66 | 1.05 / 0.99 | 0.95 / 0.96 |
| Legacy tool argument error | 1.07 / 1.19 | 1.22 / 1.02 | 1.03 / 1.01 |
| MCP role denied | 1.02 / 1.18 | 1.08 / 1.28 | 0.85 / 1.02 |
| Malformed GraphQL body | 1.02 / 1.10 | 1.10 / 1.27 | 0.95 / 0.99 |

### Additional percentiles

Median round p95 / p99.9 in µs for the same samples.

| Request | main | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: |
| GraphQL query root | 258.0 / 341.8 | 231.0 / 346.4 | 258.3 / 758.9 | 251.0 / 597.5 |
| GraphQL validation error | 242.6 / 496.8 | 223.7 / 513.2 | 270.1 / 799.2 | 241.6 / 693.8 |
| Persisted-query miss | 217.9 / 546.2 | 236.7 / 416.2 | 272.3 / 785.7 | 218.4 / 335.1 |
| Legacy tools/list | 209.3 / 269.5 | 207.8 / 614.7 | 216.7 / 391.0 | 215.4 / 638.8 |
| Modern tools/list | 206.7 / 312.8 | 238.9 / 728.8 | 237.1 / 500.6 | 204.0 / 304.5 |
| Modern unknown tool | 218.3 / 318.2 | 222.3 / 735.0 | 223.0 / 370.2 | 205.2 / 422.5 |
| Legacy tool argument error | 203.5 / 325.8 | 221.3 / 535.7 | 225.2 / 326.3 | 203.8 / 287.4 |
| MCP role denied | 180.1 / 368.3 | 200.6 / 859.1 | 191.6 / 396.1 | 175.2 / 318.7 |
| Malformed GraphQL body | 201.9 / 292.0 | 209.2 / 315.8 | 254.2 / 919.4 | 192.6 / 356.4 |

### CPU placement controls

Median round p50 / p99 in µs. The reader shared the client CPU in both runs.
Each comparison has its own baseline because the runs were consecutive.
The original pre-rebase run had higher enabled p99 on seven of nine paths.

| Request | Shared main | Shared on | Writer separate main | Writer separate on |
| --- | ---: | ---: | ---: | ---: |
| GraphQL query root | 183.2 / 246.1 | 157.2 / 246.9 | 183.0 / 245.0 | 219.0 / 293.4 |
| GraphQL validation error | 176.2 / 228.1 | 168.6 / 267.3 | 156.6 / 232.2 | 171.2 / 276.6 |
| Persisted-query miss | 150.6 / 210.3 | 175.4 / 257.4 | 155.8 / 232.6 | 191.9 / 296.7 |
| Legacy tools/list | 131.7 / 207.6 | 141.5 / 247.9 | 145.3 / 221.9 | 170.1 / 258.1 |
| Modern tools/list | 141.5 / 206.8 | 157.4 / 239.9 | 143.7 / 222.1 | 175.6 / 252.6 |
| Modern unknown tool | 145.9 / 234.3 | 164.6 / 287.6 | 141.0 / 217.6 | 166.8 / 258.8 |
| Legacy tool argument error | 157.9 / 223.0 | 164.9 / 279.1 | 144.3 / 218.3 | 164.7 / 275.9 |
| MCP role denied | 138.2 / 217.3 | 132.1 / 230.0 | 116.1 / 197.3 | 124.2 / 205.3 |
| Malformed GraphQL body | 162.5 / 252.2 | 146.0 / 242.4 | 146.4 / 219.4 | 162.1 / 243.2 |

With the writer on the server CPU, enabled p99 rose on eight of nine paths.
Moving the writer alone left higher enabled p99 on all nine. The largest
paired p99 ratio was 1.37 in both runs, on the modern unknown tool and
persisted-query miss respectively. Writer contention on the server CPU
alone cannot explain the observed difference.

### Scope

The pre-rebase idle-connection test with auditing on measured 1,708 bytes of live heap
per parked HTTP/1.1 connection and 37,312 per HTTP/2 connection after both
one and 21 requests. These are heap allocations, not RSS. The queue and
writer are shared at node scope even at the proposed 50,000 connections per
node. No session history accumulates. Postgres twins, overload and disconnect
latency, concurrent and coalesced latency, RSS, instruction counts and
500,000-session fleet targets remain unmeasured in this comparison.
