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
over WebSocket after the handshake is unaudited. A missing or invalid
upgrade on `GET /graphql` is `malformed`, even before a session exists.
Trace sampling has no bearing on whether a request produces an event.

**Identity** is the resolved role after authorization. A role requested by a
caller can be denied, or an emulating caller can supply an arbitrary role.
Neither supplies an audit identity. A null role means no reportable role.
The session interface does not carry a verified token subject, so there is
no principal field. A session variable is never a substitute.

On OAuth-protected `/mcp`, a missing scope produces HTTP 403 with outcome
`denied` and the resolved role. A rejection before session resolution has
a null role. The event never includes the token or its scopes.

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
before compression. When a synchronous pre-response plugin can replace
the result, the typed outcome travels with the original response. If the
plugin continues, the response keeps its outcome. If the plugin replaces
the response, the original outcome is discarded. Opaque HTTP 200
replacements and other unrecognized replies that bypass the handler are
`unclassified`. The audit log neither decodes nor stores bodies.

## Capacity and failure behavior

There is one writer thread and one bounded channel per enabled node. Each
request makes one nonwaiting send attempt. The writer drains ready events
into a reusable 512-byte line buffer and sleeps for 1 ms only after finding
the queue empty. It uses `try_recv` so the sending request never has to
wake a parked receiver. An enabled but idle node polls up to about 1,000
times per second. No session owns an audit queue, task or history.
The connection holds one shared node pointer in place of its shared router.
Only active covered requests allocate a guard, including requests waiting
for admission. The admission and connection limits are unchanged.

The queue can accept at most 256 events during that sleep. Further arrivals
before the next drain are dropped. Scheduling can extend the sleep. While
there is work, the writer keeps draining without a per-millisecond cap.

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

## Paired latency on boat

The comparison uses [the workspace harness](adr/0013-latency-harness-is-our-own-rust-load-generator.md)
and its default 5% gate. Both sides were built on the same large sandbox
with `cargo build --release --locked -p engine --bin mokeql -p latency-harness --bin latency-harness`.
Main is `85149aeaf` including #225 and #228. The **control** runs the exact
same main executable a second time. Off and on are one candidate binary.
Only the on launcher sets `MOKEQL_AUDIT_LOG=on` before executing it.
All variants used the same warmed HTTP/1.1 workload, default caches,
unsampled tracing and stdout redirected to a regular file.

`latency-harness bench` starts a fresh server for every variant and rotates
the order every round. Each block starts with main and one of the six
permutations of control, off and on. Each variant appears in every position
equally often. The first loopback block uses directories containing a
`mokeql` executable or the on launcher described above.

```sh
taskset -c 0,1 latency-harness bench --workload loopback.json --repeat 40 \
  --variant main=main-bin --variant control=main-bin \
  --variant off=branch-bin --variant on=enabled-bin --out block-1.json
```

Give each block a fresh output filename. Compare all six reports together.

```sh
latency-harness compare --reference main --candidate off \
  --report block-1.json --report block-2.json --report block-3.json \
  --report block-4.json --report block-5.json --report block-6.json \
  --out off.json --summary off.md
```

Repeat with `control` and `on` as the candidate, changing the output filenames.
The gate uses the median of the within-round ratios for each profile.
Dividing two standalone medians can give a different answer.

### Workloads

- **Loopback** isolates the HTTP path. Use the two shared one-core profiles
  from [the twins workload](../crates/latency-harness/workloads/mcp_twins.json)
  with no Compose stack. Use the engine's `tests/mokeql_names` metadata and
  auth fixtures, a synthetic JWT under `claims` for role `user` and shuffled
  requests for GraphQL `{ __typename }` and MCP `tools/list` in both eras.
  Set `mcp-method` to `tools/list` and use the same version in
  `mcp-protocol-version` and the request's `_meta` (2025-11-25 or 2026-07-28).
  Use `taskset -c 0,1` for the harness so the server including its writer
  has CPU 0 and the client CPU 1. Each block uses `--repeat 40`, 2,048
  warm-ups and 16,384 measured requests per run. Across both profiles and
  all four variants that is 31,457,280 measured requests over 240 rounds.
- **Postgres** uses the same two profiles and the eight shuffled requests
  in the twins workload. The stack uses noAuth with the `admin` role,
  Chinook and the Postgres connector.
  The harness checks that each GraphQL query and its MCP tool call return
  the same rows. The server runs on CPU 0, with the client and dependencies
  on CPUs 1–7. Each block uses `--repeat 12`, 1,024 warm-ups and 4,096
  measured requests per run. That gives 2,359,296 measured requests over
  72 rounds, excluding the eight twin checks per server.

### Results against main

C1 and C8 mean one and eight concurrent clients at fixed concurrency.
The first table gives paired **p50 / p99 as percentages of main**. Over
105% fails the profile. The control, off and on comparisons each use
the same main run in every round.

| Profile | Control | Off | On |
| --- | ---: | ---: | ---: |
| JWT loopback × 1 | 99.73 / 97.93 | 100.27 / 98.14 | 104.61 / 105.38 |
| JWT loopback × 8 | 99.60 / 100.10 | 101.38 / 100.89 | 105.48 / 133.46 |
| Postgres twins × 1 | 94.38 / 93.82 | 94.75 / 92.65 | 99.92 / 106.64 |
| Postgres twins × 8 | 100.28 / 101.21 | 97.19 / 95.92 | 105.04 / 108.38 |

Median round **p50 / p99 in µs**.

| Profile | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| JWT loopback × 1 | 39.2 / 140.1 | 39.0 / 135.3 | 39.3 / 140.8 | 41.0 / 147.1 |
| JWT loopback × 8 | 157.4 / 284.9 | 155.6 / 283.5 | 158.3 / 286.1 | 166.3 / 387.0 |
| Postgres twins × 1 | 756.8 / 2235.5 | 708.0 / 2159.0 | 801.3 / 2144.5 | 771.4 / 2007.7 |
| Postgres twins × 8 | 938.9 / 2499.3 | 956.1 / 2593.6 | 902.4 / 2244.4 | 990.3 / 2638.5 |

Median round **p95 / p99.9 in µs**.

| Profile | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| JWT loopback × 1 | 97.40 / 236.95 | 94.05 / 227.80 | 96.80 / 236.00 | 101.05 / 260.10 |
| JWT loopback × 8 | 227.15 / 513.80 | 221.25 / 501.20 | 225.45 / 501.30 | 270.05 / 661.45 |
| Postgres twins × 1 | 1626.85 / 3571.70 | 1550.35 / 3208.80 | 1639.15 / 3222.60 | 1528.60 / 3240.95 |
| Postgres twins × 8 | 1839.85 / 3746.80 | 1842.40 / 3597.25 | 1766.95 / 3101.35 | 1951.00 / 4035.80 |

### Resolution of the loopback comparison

The **off** verdict passed for both profiles and all three individual
request shapes were below 105% at p50 and p99. The control's largest
absolute departure from 100% was 2.07 percentage points. Individual rounds
were noisy. For example, only 51 of 240 control p99s at concurrency eight
were within ±5% of main. The comparison depends on repeated pairs.

As a sensitivity check, the table shows the 105th through 136th ordered
paired percentages. These bound a 95.48% two-sided sign interval for
the median if rounds are independent. Scheduling may correlate rounds.
These intervals do not replace the harness verdict.

| Profile | Control p50 | Control p99 | Off p50 | Off p99 |
| --- | ---: | ---: | ---: | ---: |
| C1 | 98.65–100.58 | 95.43–100.73 | 98.85–101.40 | 95.56–100.65 |
| C8 | 98.79–100.34 | 97.20–103.46 | 100.53–101.93 | 97.92–104.95 |

**On** exceeded the threshold at C1 p99 and both C8 percentiles. C8
median round p99 rose from 284.9 to 387.0 µs (+102.1 µs). The median
paired ratio was 133.46%. Removing the wakeup did not remove the cost of
writing one line per request.

At C1 every one of 4,423,680 expected loopback IDs was present. At C8
4,421,641 of 4,423,680 were present. Two runs had internal gaps of 9 and
2,030 IDs respectively (0.0461% missing overall at C8). No duplicates,
partial lines or missing suffixes were found. These runs stayed in the
comparison. The harness does not take a final metrics scrape. The
counts describe output gaps. The sink tests check the loss counters.

The three loopback operations were compared under the same paired
schedule. The rows are diagnostic p50 / p99 percentages. The harness
judges the mixed profile above.

| Request | C1 control | C1 off | C1 on | C8 control | C8 off | C8 on |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 99.74 / 98.43 | 100.75 / 100.50 | 105.76 / 106.64 | 99.64 / 101.07 | 101.31 / 100.17 | 105.69 / 133.80 |
| Legacy `tools/list` | 99.43 / 97.41 | 99.59 / 98.06 | 104.34 / 105.42 | 99.66 / 100.69 | 101.49 / 100.60 | 105.35 / 133.38 |
| Modern `tools/list` | 99.51 / 96.98 | 99.38 / 98.27 | 103.68 / 105.75 | 99.66 / 99.99 | 101.20 / 100.84 | 105.28 / 134.41 |

### Postgres twins

The two mixed profiles passed with auditing off. With auditing on, C1 p99
and both C8 percentiles exceeded 105%. The main-vs-main C1 p99 control
was 93.82%, and only three of its 72 rounds were within ±5%. This is
insufficient to distinguish a 5% change on that profile. The lower off
ratios do not establish a speedup. The 28th–45th ordered off p99 ratios
were 85.45–103.05% at C1 and 93.04–104.52% at C8.

Both the loopback and Postgres runs had zero HTTP or protocol errors.
All 738,432 expected Postgres IDs were present once, including warm-ups
and twin checks. Per-request figures below give paired p50 / p99
percentages, with GraphQL first for each pair.

| Request | C1 control | C1 off | C1 on | C8 control | C8 off | C8 on |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Album by ID | 94.08 / 95.56 | 93.67 / 98.04 | 99.59 / 111.52 | 101.20 / 102.57 | 97.69 / 95.42 | 106.79 / 108.03 |
| Album by ID via MCP | 94.40 / 96.83 | 95.20 / 98.61 | 99.32 / 110.75 | 101.11 / 103.24 | 97.81 / 100.40 | 106.20 / 104.53 |
| 50 tracks | 94.28 / 95.54 | 94.82 / 96.14 | 99.37 / 110.37 | 100.46 / 107.55 | 97.35 / 97.96 | 106.19 / 109.76 |
| 50 tracks via MCP | 94.82 / 90.52 | 95.13 / 94.50 | 98.56 / 105.80 | 100.41 / 101.74 | 97.72 / 101.38 | 106.37 / 108.07 |
| 50 albums with artist | 95.24 / 96.64 | 95.05 / 94.14 | 98.52 / 102.40 | 100.77 / 102.50 | 96.67 / 97.62 | 105.46 / 105.21 |
| 50 albums with artist via MCP | 96.00 / 101.80 | 94.64 / 91.95 | 97.49 / 105.19 | 102.32 / 102.33 | 97.77 / 96.12 | 106.10 / 103.39 |
| Tracks by album | 94.57 / 98.46 | 96.33 / 93.77 | 100.08 / 109.56 | 99.53 / 100.91 | 98.04 / 94.79 | 106.70 / 103.32 |
| Tracks by album via MCP | 93.03 / 91.39 | 95.07 / 97.74 | 100.17 / 110.17 | 99.47 / 103.52 | 96.80 / 96.71 | 105.69 / 107.56 |

### Writer on another CPU

In a separate 72-round loopback comparison, the server and client
remained on CPUs 0 and 1. A test-only launcher moved just the writer
to CPU 4 before measured traffic. It verified both affinity masks on
all 144 split-CPU launches. This gives the enabled server an additional
CPU. Production does not pin threads.

| Profile | Main µs | On, shared µs | On, separate µs | Shared % | Separate % |
| --- | ---: | ---: | ---: | ---: | ---: |
| C1 | 48.8 / 174.4 | 55.6 / 210.6 | 48.7 / 181.5 | 111.33 / 118.42 | 103.86 / 105.09 |
| C8 | 178.8 / 344.2 | 192.1 / 512.1 | 183.8 / 353.9 | 109.01 / 145.69 | 104.80 / 101.48 |

Each cell gives p50 / p99. Percentages are paired against this experiment's
main. Giving the writer its own CPU reduced tail latency in both profiles.
C1 p99 still exceeded 105%. No HTTP errors occurred. Of 1,327,104 expected
records per profile and placement, 655 IDs were missing over three
separate-CPU C1 runs. All other IDs were present with no duplicates.

### Writer wakeup check and exploratory runs

On Linux, 100 MCP pings at 50 per second with tracing unsampled produced
100 lines, no drops and no write failures. With the old blocking receiver,
`strace` counted 101 writer futex waits and 101 matching wakes, including
shutdown. On the new build there were zero of either. Waiting now happens
on the writer's timer. This check ran separately from the latency tests.

The earlier five-round pipe experiment reached 236% of main at p99 with
auditing off. Moving the writer to another CPU still left enabled p99 up
to 137%. An initial ten-round harness run on the earlier base also showed
108.55% for a main-vs-main p99 control. These runs could not resolve 5%.
The final comparison fixes client placement, balances the order and uses
more rounds. No rounds from the final experiment were discarded.

A 200 µs active poll raised p50 in early testing. Skipping the readiness
check for regular files gave no consistent benefit. Yielding the writer
after eight lines appeared to improve concurrency-eight latency, but
only 1,444 of 18,432 expected events reached one run's log. Request IDs
showed gaps throughout the run. A sixteen-line burst also lost records.
Neither policy ships. The selected writer drains until empty.

For the final comparison the on launcher renamed each already-open
stdout file before executing the server. This preserved each run for
checking the IDs, including warm-up calls. The harness kills the process
after the client finishes. A missing suffix could include records still
in the queue at that point.

### Intentional errors and a full pipe

The main harness rejects response errors and owns the server's stdout.
For this separate diagnostic `http_audit::paired_latency` drives an actual
pipe and checks expected HTTP statuses. Run the optimized test from the
engine crate on Linux with `--ignored --exact paired_latency --nocapture`.
Set `AUDIT_BASELINE_BIN` and `AUDIT_CANDIDATE_BIN` to the same two release
binaries. Use `taskset -c 6` for the client, `AUDIT_SERVER_CPU=2`,
`AUDIT_WRITER_CPU=4` and `AUDIT_READER_CPU=5`. Only tests set affinity.

Each of 100 rounds measures 3,000 calls per case and variant after
1,000 warm-ups. Every five rounds, the four non-reference variants
rotate around main. Over each 20-round cycle, each variant appears
equally often at each position and each distance from main.
The client times the prepared request through the last response byte
on one warm connection using the synthetic JWT. The stalled run stops
reading stdout and waits for drops before timing.
Each `sample` line contains the round, variant, case and raw nanoseconds.
Use `latency_harness::stats::Summary::from_samples` on each vector, then
`stats::median` on the per-round percentiles and paired percentages.
The diagnostic has a separate main-vs-main control.

In an exploratory ten-round run with 10,000 samples per case the control
p99 ratio fell to 84.74%, off reached 105.67% and on reached 133.38%.
The 100-round comparison below balances the order more often. The
largest paired p99 ratios were 103.06% off, 104.60% on and 103.19% with
the pipe stalled. The validation-error control p99 was still 92.98%, so
that individual case cannot resolve a 5% change. All healthy-pipe runs
reported zero drops. All stalled runs reported drops and completed.

Median round **p50 / p99 in µs**.

| Request | Main | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 44.7 / 85.2 | 45.4 / 85.6 | 45.0 / 84.3 | 44.8 / 84.4 | 46.7 / 87.0 |
| GraphQL validation error | 43.4 / 81.0 | 42.9 / 77.5 | 42.2 / 78.5 | 42.0 / 80.6 | 41.1 / 77.0 |
| Persisted-query miss | 39.0 / 74.3 | 40.7 / 74.3 | 39.1 / 74.0 | 40.1 / 73.3 | 40.7 / 73.8 |
| Legacy `tools/list` | 38.0 / 67.3 | 36.3 / 65.8 | 35.2 / 61.3 | 35.6 / 63.2 | 36.1 / 65.6 |
| Modern `tools/list` | 37.8 / 67.4 | 37.3 / 68.3 | 37.3 / 66.5 | 39.2 / 70.9 | 38.1 / 68.4 |
| Modern unknown tool | 37.5 / 68.0 | 36.4 / 67.3 | 37.4 / 67.3 | 36.9 / 67.0 | 37.1 / 67.3 |
| Legacy tool argument error | 37.8 / 68.8 | 35.4 / 67.2 | 37.1 / 67.0 | 37.4 / 70.2 | 37.6 / 69.3 |
| MCP role denied | 32.8 / 56.8 | 31.6 / 56.5 | 31.8 / 56.6 | 31.8 / 58.6 | 32.5 / 57.4 |
| Malformed GraphQL body | 37.0 / 65.8 | 37.7 / 67.1 | 38.1 / 67.6 | 38.8 / 71.6 | 37.6 / 69.8 |

Paired **p50 / p99 as percentages of main**.

| Request | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: |
| GraphQL root | 99.56 / 98.70 | 101.26 / 102.88 | 100.44 / 103.65 | 102.47 / 102.29 |
| GraphQL validation error | 100.19 / 92.98 | 99.78 / 95.59 | 99.91 / 100.06 | 101.07 / 98.04 |
| Persisted-query miss | 98.82 / 97.14 | 101.20 / 96.81 | 100.95 / 98.30 | 102.16 / 100.22 |
| Legacy `tools/list` | 99.41 / 99.55 | 99.85 / 97.17 | 101.24 / 94.39 | 101.25 / 102.21 |
| Modern `tools/list` | 100.08 / 99.66 | 101.93 / 100.46 | 101.54 / 100.68 | 101.71 / 102.26 |
| Modern unknown tool | 99.43 / 99.31 | 101.63 / 103.06 | 102.02 / 99.30 | 102.12 / 100.46 |
| Legacy tool argument error | 97.26 / 97.37 | 101.40 / 101.06 | 103.37 / 100.80 | 100.09 / 101.14 |
| MCP role denied | 99.36 / 99.65 | 100.85 / 100.98 | 102.47 / 104.60 | 101.06 / 103.19 |
| Malformed GraphQL body | 97.04 / 99.49 | 99.84 / 102.74 | 102.38 / 104.43 | 100.20 / 100.34 |

Median round **p95 / p99.9 in µs**.

| Request | Main | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 65.3 / 193.4 | 65.7 / 160.1 | 64.3 / 163.6 | 66.5 / 132.8 | 67.3 / 148.6 |
| GraphQL validation error | 60.9 / 129.5 | 60.3 / 126.6 | 58.8 / 129.2 | 62.9 / 121.0 | 60.7 / 120.1 |
| Persisted-query miss | 59.2 / 122.7 | 57.8 / 110.5 | 57.2 / 122.3 | 58.2 / 97.6 | 58.5 / 122.2 |
| Legacy `tools/list` | 53.5 / 107.7 | 52.0 / 107.9 | 50.6 / 93.8 | 49.7 / 88.0 | 51.6 / 93.9 |
| Modern `tools/list` | 54.6 / 102.0 | 54.8 / 98.5 | 53.2 / 91.1 | 56.6 / 102.2 | 54.1 / 103.0 |
| Modern unknown tool | 54.0 / 100.4 | 53.8 / 97.5 | 54.9 / 95.0 | 51.9 / 92.5 | 53.5 / 98.5 |
| Legacy tool argument error | 53.7 / 102.8 | 51.8 / 96.0 | 52.5 / 88.8 | 53.7 / 98.0 | 54.4 / 98.5 |
| MCP role denied | 46.1 / 77.4 | 45.0 / 82.0 | 45.6 / 77.4 | 47.0 / 76.9 | 46.5 / 75.3 |
| Malformed GraphQL body | 54.3 / 97.4 | 53.0 / 101.7 | 54.7 / 99.0 | 56.2 / 92.5 | 55.3 / 105.0 |

### Scope

An earlier idle-connection test with auditing on measured 1,708 bytes of
live heap per parked HTTP/1.1 connection and 37,312 per HTTP/2 connection
after both one and 21 requests. This predates the rebase and measures heap
allocations only. Even at the proposed 50,000 connections per node the
writer and queue are shared and no session history accumulates.

The 500,000-session fleet target, RSS, cache-stratified latency, overload,
disconnect and coalesced-request latency remain **unmeasured** here.
The 3% instruction gate is unchanged. The harness stops the engine between
runs, so these latency results cannot establish shutdown delivery. Separate
tests verify event counts, drops, write failures and bounded drain.
