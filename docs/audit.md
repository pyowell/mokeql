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
times per second. Metadata reloads keep the same writer and counters.
No session owns an audit queue, task or history.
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

**Auditing off passed the 105% gate on all four profiles.** Auditing on
exceeded the gate on three profiles. The largest increase was on loopback
with eight clients, where the HTTP server and writer shared a single CPU.
Over all 480 pairs, enabled p99 was 113.23% of main. See the
[confirmation](#eight-client-confirmation) for the control and uncertainty.

The comparison uses [the workspace harness](adr/0013-latency-harness-is-our-own-rust-load-generator.md)
and its default 5% gate. Both sides were built on the same large sandbox
with `cargo build --release --locked -p engine --bin mokeql -p latency-harness --bin latency-harness`.
The reference is main at `92adfc920` including #229 and #230.
The **control** runs the exact same executable a second time. Off and on
are the same candidate binary, built from the sources in `3867c2118`.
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

Give each block a fresh output filename. Compare all six reports for
each workload together.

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
  auth fixtures, a synthetic JWT under `claims` for role `user` with
  `x-mokeql-user-id` set to `synthetic` and shuffled requests for GraphQL
  `{ __typename }` and MCP `tools/list` in both eras.
  Set `mcp-method` to `tools/list` and use the same version in
  `mcp-protocol-version` and the request's `_meta` (2025-11-25 or 2026-07-28).
  Use the twins workload’s engine environment and `taskset -c 0,1` for
  the harness so the server and its writer have CPU 0 and the client CPU 1.
  Each block uses `--repeat 40`, 1,024 warm-ups and 8,192 measured
  requests per run. Across both profiles and all four variants that is
  15,728,640 measured requests over 240 rounds.
- **Postgres** uses the same two profiles and the eight shuffled requests
  in the twins workload. The stack uses noAuth with the `admin` role,
  Chinook and the Postgres connector.
  The harness checks that each GraphQL query and its MCP tool call return
  the same rows. The server runs on CPU 0, with the client and dependencies
  on CPUs 1–7. Use `taskset -c 0-7`, 512 warm-ups and 2,048 measured
  requests per run. Each block uses `--repeat 40`. All 240 rounds give
  3,932,160 measured requests, excluding the eight twin checks per server.

### Results against main

C1 and C8 mean one and eight concurrent clients at fixed concurrency.
The first table gives paired **p50 / p99 as percentages of main**. Over
105% fails the profile. The control, off and on comparisons each use
the same main run in every round.

| Profile | Control | Off | On |
| --- | ---: | ---: | ---: |
| JWT loopback × 1 | 100.18 / 101.26 | 99.65 / 100.18 | 105.01 / 103.60 |
| JWT loopback × 8 | 100.44 / 101.14 | 102.97 / 102.64 | 113.20 / 113.57 |
| Postgres twins × 1 | 99.59 / 101.55 | 99.51 / 100.02 | 100.97 / 101.92 |
| Postgres twins × 8 | 99.99 / 99.46 | 99.69 / 100.01 | 105.22 / 103.23 |

Median round **p50 / p99 in µs**.

| Profile | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| JWT loopback × 1 | 140.3 / 333.7 | 140.6 / 335.7 | 139.3 / 331.1 | 148.9 / 356.1 |
| JWT loopback × 8 | 527.5 / 874.4 | 517.4 / 882.7 | 540.0 / 876.8 | 589.7 / 965.4 |
| Postgres twins × 1 | 744.6 / 1727.8 | 744.1 / 1732.8 | 745.8 / 1723.2 | 749.6 / 1734.7 |
| Postgres twins × 8 | 1300.7 / 2650.6 | 1290.1 / 2626.0 | 1300.6 / 2650.3 | 1369.4 / 2742.6 |

Median round **p95 / p99.9 in µs**.

| Profile | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| JWT loopback × 1 | 294.65 / 397.90 | 294.30 / 391.85 | 292.60 / 395.55 | 307.95 / 433.10 |
| JWT loopback × 8 | 774.95 / 1067.95 | 773.40 / 1086.15 | 771.90 / 1088.85 | 860.55 / 1203.10 |
| Postgres twins × 1 | 1453.75 / 2053.50 | 1465.75 / 2071.45 | 1458.05 / 2091.95 | 1463.85 / 2035.00 |
| Postgres twins × 8 | 2243.40 / 3034.95 | 2217.75 / 3027.15 | 2253.30 / 3059.00 | 2323.15 / 3135.55 |

### How much variation did the control show?

**Off passed both loopback profiles.** All three individual request
shapes were below 105% at p50 and p99. The control medians ranged from
100.18% to 101.26%. Single rounds were noisy. For example, only 73 of
240 C8 control p99s were within ±5% of main.

As a sensitivity check, the table shows the 105th through 136th ordered
paired percentages for each profile. These bound two-sided sign intervals
for the median with 95.48% coverage if rounds are independent. Scheduling
can correlate adjacent rounds. The harness judges the median ratios above.

| Profile | Control p50 | Control p99 | Off p50 | Off p99 |
| --- | ---: | ---: | ---: | ---: |
| JWT loopback × 1 | 98.65–102.03 | 98.98–102.78 | 97.57–101.12 | 98.31–102.14 |
| JWT loopback × 8 | 98.79–102.93 | 99.07–103.24 | 100.84–105.85 | 100.20–105.43 |
| Postgres twins × 1 | 98.49–100.80 | 99.49–102.69 | 98.33–101.22 | 98.65–101.54 |
| Postgres twins × 8 | 99.02–101.38 | 98.44–100.76 | 98.62–100.94 | 99.33–101.18 |

The highest upper bound for the loopback control was 103.24%. The C8
off intervals crossed 105%, which prompted the confirmation below.

With auditing **on**, C1 p50 was just over the line at 105.013% and
C1 p99 passed at 103.60%. Both C8 percentiles exceeded 105%. C8 median
round p50 rose by 62.2 µs and p99 by 91.0 µs. The paired ratios were
113.20% and 113.57%, with sign intervals of 110.60–115.18% and
110.39–116.46% respectively.

All 2,211,840 expected loopback IDs per profile were present once,
including warm-ups. There were no partial records. This checks the files
the harness captured. The harness does not scrape final counters.
The controlled sink tests check loss accounting.

The three loopback operations were compared under the same paired
schedule. The rows are diagnostic p50 / p99 percentages. The harness
judges the mixed profile above.

| Request | C1 control | C1 off | C1 on | C8 control | C8 off | C8 on |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 99.91 / 101.30 | 99.58 / 99.32 | 104.48 / 102.83 | 100.36 / 101.39 | 102.74 / 102.45 | 113.25 / 113.40 |
| Legacy `tools/list` | 100.45 / 101.08 | 99.52 / 100.37 | 104.97 / 103.89 | 100.94 / 101.04 | 102.99 / 102.27 | 112.64 / 112.76 |
| Modern `tools/list` | 100.49 / 101.20 | 99.56 / 99.88 | 104.89 / 104.55 | 100.66 / 101.60 | 103.00 / 101.89 | 113.13 / 112.63 |

#### Eight-client confirmation

Because the original off intervals included 105%, a second set of
240 C8 rounds used the identical loopback workload, server binaries,
placements and six orders. This added 7,864,320 measured requests.
The second set had no protocol errors. All 2,211,840 expected IDs were
present exactly once. Absolute latency changed over time. The comparisons
use the main run in each round.

For the combined result, give `latency-harness compare` the C8 profiles
of the first six reports and all six C8-only reports. Keep every run of
each variant. The paired p50 / p99 percentages were as follows.

| C8 rounds | Control | Off | On |
| --- | ---: | ---: | ---: |
| First 240 | 100.44 / 101.14 | 102.97 / 102.64 | 113.20 / 113.57 |
| Next 240 | 101.16 / 100.70 | 101.28 / 99.70 | 112.40 / 112.91 |
| All 480 | 100.93 / 101.00 | 101.87 / 101.03 | 112.49 / 113.23 |

Over all 480 rounds, median p50 / p99 in µs was 412.8 / 766.6 on main,
416.8 / 771.4 on control, 420.3 / 769.7 off and 469.7 / 862.2 on.
The 219th and 262nd ordered percentages give 95.04% sign intervals
under the same independence assumption.

| Mode | C8 p50 interval | C8 p99 interval |
| --- | ---: | ---: |
| Control | 99.76–101.53% | 99.29–102.61% |
| Off | 100.84–102.89% | 99.40–102.80% |
| On | 111.51–113.70% | 111.77–115.16% |

### Postgres twins

**Off passed both profiles.** Every individual off request shape was
below 105% for both percentiles, including the C1 50-track MCP call at
99.30% p99. On passed C1. On C8, p50 rose from 1,300.7 to 1,369.4 µs
(105.22% paired) and p99 from 2,650.6 to 2,742.6 µs (103.23% paired).
The p50 interval of 104.06–106.37% straddles the threshold.

Across the two primary workloads the harness reported zero HTTP or
protocol errors. All 7,680 row comparisons passed. All 1,232,640 expected
Postgres IDs were present once, including warm-ups and twin checks.
The following rows give paired p50 / p99 percentages, with GraphQL first
for each pair.

| Request | C1 control | C1 off | C1 on | C8 control | C8 off | C8 on |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Album by ID | 99.35 / 99.04 | 99.86 / 98.44 | 101.27 / 99.95 | 100.13 / 99.74 | 100.51 / 100.52 | 105.77 / 103.87 |
| Album by ID via MCP | 99.16 / 101.60 | 99.49 / 99.91 | 100.93 / 102.71 | 99.64 / 100.35 | 100.21 / 100.70 | 105.28 / 104.29 |
| 50 tracks | 99.41 / 101.59 | 99.52 / 100.16 | 101.27 / 100.09 | 100.61 / 100.69 | 100.20 / 99.26 | 105.15 / 102.82 |
| 50 tracks via MCP | 99.38 / 99.02 | 99.77 / 99.30 | 100.74 / 100.77 | 99.98 / 98.34 | 99.56 / 98.97 | 105.02 / 102.78 |
| 50 albums with artist | 99.69 / 100.82 | 99.99 / 100.71 | 100.72 / 100.02 | 100.75 / 99.67 | 98.88 / 100.00 | 102.97 / 103.90 |
| 50 albums with artist via MCP | 99.56 / 100.58 | 99.73 / 99.17 | 100.41 / 101.03 | 99.78 / 99.69 | 99.81 / 99.89 | 103.29 / 104.29 |
| Tracks by album | 99.46 / 100.72 | 99.89 / 99.29 | 101.10 / 100.77 | 100.26 / 100.20 | 99.93 / 99.80 | 105.57 / 104.49 |
| Tracks by album via MCP | 99.21 / 100.06 | 99.63 / 99.43 | 101.16 / 101.04 | 100.05 / 99.76 | 99.68 / 99.51 | 104.64 / 102.35 |

### Intentional errors and a full pipe

The main harness rejects response errors and owns the server's stdout.
For this separate diagnostic `http_audit::paired_latency` drives an actual
pipe and checks expected HTTP statuses and the bodies of 200 responses
after the timer stops. Run the optimized test from the
engine crate on Linux with `--ignored --exact paired_latency --nocapture`.
The diagnostic used `9c02aeb0f` before #230 and the audit changes built
on that base. Set `AUDIT_BASELINE_BIN` and `AUDIT_CANDIDATE_BIN` to the
two release binaries. Use `taskset -c 6` for the client, `AUDIT_SERVER_CPU=2`,
`AUDIT_WRITER_CPU=4` and `AUDIT_READER_CPU=5`. Only tests set affinity.

Each of 100 rounds measures 3,000 calls per case and variant after
1,000 warm-ups. Every five rounds, the four non-reference variants
rotate around main. Over each 20-round cycle, each variant appears
equally often at each position and each distance from main.
The client times the prepared request through the last response byte
on one warm connection using the synthetic JWT. The stalled run stops
reading stdout and waits for a timed-out write and a queue drop before
timing. On Linux each `sample` line contains the round, variant, case and
`latency_harness::stats::Summary` p50, p95, p99 and p99.9 in nanoseconds.
Use `stats::median` on the per-round percentiles and paired percentages.
The diagnostic has a separate main-vs-main control.

All nine cases and all three configurations had paired p50 and p99
below 105%. The highest p50 / p99 ratios were 100.28% / 102.30% off,
101.73% / 102.16% on and 100.20% / 101.27% with the pipe stalled.
The control stayed within two percentage points of 100%. The 100
healthy-pipe runs recorded no drops. Every stalled run observed drops
and continued to serve requests. These measurements used a separate
CPU for the writer. They cannot establish its cost on a shared CPU.

Median round **p50 / p99 in µs**.

| Request | Main | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 145.5 / 211.9 | 145.2 / 215.2 | 137.9 / 207.2 | 146.9 / 211.0 | 142.7 / 211.3 |
| GraphQL validation error | 142.0 / 210.4 | 138.7 / 203.3 | 138.3 / 203.1 | 142.7 / 207.6 | 144.4 / 209.8 |
| Persisted-query miss | 132.7 / 199.5 | 137.3 / 201.5 | 128.3 / 199.7 | 133.6 / 197.6 | 131.8 / 196.8 |
| Legacy `tools/list` | 121.8 / 191.8 | 127.3 / 192.9 | 125.0 / 191.6 | 123.4 / 189.4 | 125.9 / 189.2 |
| Modern `tools/list` | 127.1 / 197.8 | 127.3 / 196.3 | 127.2 / 193.7 | 128.9 / 193.5 | 124.2 / 191.4 |
| Modern unknown tool | 120.9 / 185.4 | 124.0 / 192.4 | 121.7 / 186.4 | 123.5 / 190.8 | 122.1 / 184.9 |
| Legacy tool argument error | 127.2 / 189.2 | 128.9 / 194.3 | 128.5 / 195.3 | 131.8 / 196.8 | 128.0 / 190.7 |
| MCP role denied | 105.6 / 171.9 | 103.3 / 168.8 | 104.1 / 168.6 | 102.6 / 169.8 | 100.9 / 166.0 |
| Malformed GraphQL body | 120.4 / 188.5 | 124.3 / 191.2 | 124.3 / 189.8 | 125.4 / 191.0 | 125.6 / 189.3 |

Paired **p50 / p99 as percentages of main**.

| Request | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: |
| GraphQL root | 101.09 / 101.69 | 97.24 / 99.15 | 99.88 / 98.78 | 100.20 / 100.58 |
| GraphQL validation error | 101.05 / 101.02 | 97.09 / 98.35 | 100.12 / 101.36 | 99.76 / 99.25 |
| Persisted-query miss | 101.32 / 99.53 | 96.22 / 96.23 | 97.93 / 95.24 | 98.97 / 98.30 |
| Legacy `tools/list` | 99.66 / 99.16 | 99.75 / 98.34 | 98.20 / 99.88 | 99.66 / 96.62 |
| Modern `tools/list` | 100.68 / 100.88 | 98.41 / 95.13 | 100.26 / 98.46 | 97.61 / 96.97 |
| Modern unknown tool | 100.50 / 100.96 | 100.28 / 100.11 | 101.51 / 102.16 | 98.23 / 99.05 |
| Legacy tool argument error | 101.24 / 100.13 | 97.55 / 102.30 | 101.73 / 101.58 | 97.92 / 101.27 |
| MCP role denied | 100.38 / 98.72 | 98.00 / 99.19 | 97.98 / 100.63 | 98.23 / 96.11 |
| Malformed GraphQL body | 98.00 / 99.59 | 98.63 / 97.82 | 98.14 / 100.23 | 97.85 / 99.07 |

Median round **p95 / p99.9 in µs**.

| Request | Main | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 192.9 / 243.9 | 195.9 / 248.7 | 187.9 / 235.3 | 193.0 / 242.1 | 191.0 / 246.3 |
| GraphQL validation error | 189.8 / 235.8 | 184.8 / 233.8 | 184.8 / 231.7 | 187.5 / 245.4 | 189.1 / 235.3 |
| Persisted-query miss | 178.3 / 228.1 | 182.0 / 229.6 | 178.8 / 223.1 | 181.0 / 227.4 | 179.4 / 226.3 |
| Legacy `tools/list` | 171.2 / 217.3 | 174.0 / 231.1 | 171.3 / 220.5 | 169.4 / 219.6 | 169.7 / 214.7 |
| Modern `tools/list` | 175.2 / 224.2 | 178.8 / 224.7 | 172.7 / 220.3 | 175.3 / 216.5 | 171.0 / 215.5 |
| Modern unknown tool | 164.5 / 214.9 | 171.7 / 214.8 | 167.7 / 210.7 | 171.2 / 221.0 | 166.0 / 211.7 |
| Legacy tool argument error | 169.6 / 214.9 | 174.9 / 222.6 | 177.6 / 218.0 | 178.5 / 220.2 | 173.4 / 215.7 |
| MCP role denied | 152.8 / 195.1 | 148.1 / 191.9 | 150.3 / 189.6 | 148.4 / 196.8 | 147.3 / 193.4 |
| Malformed GraphQL body | 167.7 / 219.5 | 173.1 / 216.3 | 170.3 / 215.4 | 171.2 / 214.0 | 170.3 / 216.8 |

### Overload and coalesced requests

A separate probe against `92adfc920` used a synthetic local connector
and the same test JWT for 120 paired rounds. The server and writer
shared CPU 0. CPU 1 drove traffic and CPU 5 drained stdout. Each case
used 200 warm-ups, then 1,000 samples per role per variant. These timings
also use the harness's percentile calculation.

- For admission, one unfinished GraphQL upload occupied the only permit
  and an MCP request occupied the only queue slot. A warmed connection
  measured MCP rejection with `queue_full`. New connections measured
  GraphQL rejection with `connection_bound` at the three-connection limit.
  Both had to return 503 with the expected reason and a body.
- For coalescing, `user` and `editor` each sent the same notes query.
  The synthetic connector answered only after the metrics route confirmed
  the join. Each pair contributed two client times, including coordination
  with the metrics route. Both responses had to contain the expected row.
  That coordination adds latency to both builds.

All off p50 and p99 ratios were within 105% of main. Enabled p99
exceeded it for queue-full rejections (113.39%) and coalesced requests
(106.55%). The connection-bound case measured 104.11%. No enabled run
reported dropped events. The HTTP rejection counts and audit queue drops
measure different things.

Median round **p50 / p99 in µs**.

| Request | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| MCP queue full | 83.9 / 137.1 | 82.6 / 136.6 | 84.2 / 138.6 | 85.2 / 154.6 |
| GraphQL connection bound | 186.2 / 270.5 | 188.1 / 267.8 | 189.7 / 270.3 | 189.7 / 274.9 |
| Joined GraphQL pair | 614.8 / 783.1 | 620.7 / 789.4 | 628.2 / 803.1 | 643.8 / 830.2 |

Paired **p50 / p99 as percentages of main**.

| Request | Control | Off | On |
| --- | ---: | ---: | ---: |
| MCP queue full | 99.07 / 100.77 | 100.76 / 102.00 | 103.32 / 113.39 |
| GraphQL connection bound | 100.22 / 99.17 | 101.60 / 100.06 | 101.70 / 104.11 |
| Joined GraphQL pair | 98.90 / 99.69 | 101.67 / 102.72 | 104.46 / 106.55 |

Median round **p95 / p99.9 in µs**.

| Request | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| MCP queue full | 118.7 / 163.4 | 117.9 / 163.4 | 120.7 / 164.4 | 127.5 / 185.7 |
| GraphQL connection bound | 237.7 / 313.7 | 237.2 / 304.2 | 241.8 / 303.8 | 241.4 / 312.6 |
| Joined GraphQL pair | 737.2 / 855.5 | 735.0 / 847.3 | 750.4 / 878.3 | 772.4 / 905.7 |

### Comparison before MCP dispatch changed

The reference `9c02aeb0f` included metadata reload, before the MCP
dispatch changes in #230. The same comparison ran for 240 loopback
rounds and an initial 72 Postgres rounds. These are separate paired
p50 / p99 percentages, with no pooling across versions of main.

| Profile | Control | Off | On |
| --- | ---: | ---: | ---: |
| JWT loopback × 1 | 101.82 / 101.48 | 98.20 / 97.99 | 103.22 / 101.68 |
| JWT loopback × 8 | 99.61 / 101.28 | 97.41 / 96.75 | 109.23 / 108.57 |
| Postgres twins × 1 | 99.10 / 97.62 | 102.02 / 103.35 | 100.74 / 96.74 |
| Postgres twins × 8 | 98.46 / 98.99 | 99.18 / 100.67 | 101.55 / 100.21 |

The highest upper bound of the loopback sign intervals was 103.45%
for the control and 100.44% for off. The enabled C8 median round p99
was 852.4 µs against 786.8 µs for main. The 50-track MCP call reached
106.11% of main at p99 with auditing off at C1 on Postgres. Only nine
of the 72 control p99s for that profile were within ±5%. The control's
p99 interval was 91.96–109.79%. This uncertainty prompted the longer
Postgres comparison on the new base. Both sets had zero request errors.
All 4,423,680 expected loopback IDs and 369,792 Postgres IDs were present
exactly once.

### Earlier comparisons

Main gained a new HTTP dispatcher during this work. The following results
use `85149aeaf`, before that change. They are separate from the comparison
above. The first build used the same non-waking writer, before corrections
to plugin and upgrade outcomes. Across 240 loopback rounds with 16,384
measured calls per run, off p99 was 98.14% / 100.89% at C1 / C8. On p99
was 105.38% / 133.46%. Of 4,423,680 expected IDs at C8, 2,039 were
missing in two runs. No C1 IDs were missing. On Postgres, 72 rounds of
4,096 requests gave off p99 of 92.65% / 95.92% and on p99 of
106.64% / 108.38%. The C1 control was 93.82%, outside ±5%.

After the outcome fixes, another 120 loopback rounds on the old base
gave off p50 / p99 of 103.36% / 101.74% at C1 and 103.37% / 104.06%
at C8. On measured 104.57% / 102.88% and 115.35% / 114.83%. The
control's largest deviation was 2.50 percentage points. All 4,423,680
expected IDs were present exactly once. No further blocks were started
on that base after #229 landed.

A 24-round overload and coalescing trial had off p99 ratios of 98.20%,
106.80% and 114.80% for queue, connection and joined requests. On p99
was 136.49%, 182.91% and 214.31%, respectively. There were no queue
drops. These short trials prompted the longer comparison above.

#### Writer on another CPU before #229

In a separate 72-round loopback comparison against the same earlier
base, the server and client remained on CPUs 0 and 1. A test-only
launcher moved just the writer to CPU 4 before measured traffic. It verified both affinity masks on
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
to 137%. An initial ten-round harness run on an earlier base also showed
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

### Scope

An earlier idle-connection test with auditing on measured 1,708 bytes of
live heap per parked HTTP/1.1 connection and 37,312 per HTTP/2 connection
after both one and 21 requests. This predates the rebase and measures heap
allocations only. Even at the proposed 50,000 connections per node the
writer and queue are shared and no session history accumulates.

The 500,000-session fleet target, RSS, latency by cache outcome and
disconnect latency remain **unmeasured** here. A disconnected caller
has no last response byte. Tests check that it leaves one cancellation
record, including when the node refuses a connection.
The 3% instruction gate is unchanged. The harness stops the engine between
runs, so these latency results cannot establish shutdown delivery. Separate
tests verify event counts, drops, write failures and bounded drain.
