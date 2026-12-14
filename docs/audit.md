# HTTP audit log and MCP write journal

## HTTP audit log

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
- `mokeql_audit_write_failures_total` counts failed records. The writer
  continues short writes and retries interrupted ones. After a terminal
  error it never replays the record. A partial line can remain in stdout.
- `mokeql_audit_drain_timeouts_total` counts expired shutdown waits.

After connections finish, shutdown waits up to 250 ms for the writer.
At timeout the node counts and abandons the queued records immediately.
One write in progress can still finish or be lost on process exit. The
listener has already closed. No scrape can see counter increments made
during this final drain. A process-level shutdown report would need a
separate output path that cannot block on the stalled sink.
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
and its default 5% gate. The primary runs and supplemental probes used
the same `large` boat sandbox. Both binaries were built there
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
This probe ran on the same `large` sandbox against `92adfc920`. Set
`AUDIT_BASELINE_BIN` and `AUDIT_CANDIDATE_BIN` to the two release binaries. Use `taskset -c 6` for the client,
`AUDIT_SERVER_CPU=2`,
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
below 105%. The highest p50 / p99 ratios were 101.37% / 103.91% off,
103.76% / 103.97% on and 100.29% / 100.55% with the pipe stalled.
The control ranged from 96.66% to 100.65%. The 100 healthy-pipe runs
recorded no drops. Every stalled run observed drops and continued to
serve requests. These measurements used a separate CPU for the writer.
They cannot establish its cost on a shared CPU.

Median round **p50 / p99 in µs**.

| Request | Main | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 134.3 / 198.6 | 133.2 / 198.4 | 133.3 / 200.7 | 136.9 / 202.0 | 133.1 / 199.0 |
| GraphQL validation error | 131.5 / 196.4 | 131.3 / 195.1 | 128.3 / 189.2 | 133.1 / 198.9 | 128.6 / 191.2 |
| Persisted-query miss | 126.1 / 189.6 | 120.1 / 185.8 | 122.6 / 188.7 | 123.3 / 189.1 | 119.7 / 181.8 |
| Legacy `tools/list` | 116.5 / 181.4 | 113.4 / 178.3 | 114.2 / 174.7 | 117.5 / 179.4 | 111.7 / 179.1 |
| Modern `tools/list` | 121.3 / 188.0 | 116.5 / 179.8 | 116.2 / 180.6 | 122.3 / 190.4 | 117.2 / 180.4 |
| Modern unknown tool | 114.9 / 178.6 | 111.5 / 175.8 | 113.3 / 176.0 | 119.7 / 181.8 | 112.8 / 177.6 |
| Legacy tool argument error | 117.3 / 179.2 | 116.8 / 181.6 | 119.1 / 182.9 | 121.2 / 185.2 | 116.4 / 177.3 |
| MCP role denied | 92.9 / 155.3 | 96.2 / 156.5 | 95.3 / 153.8 | 97.5 / 159.0 | 94.0 / 154.3 |
| Malformed GraphQL body | 113.4 / 175.6 | 114.7 / 174.4 | 113.9 / 176.6 | 115.2 / 179.3 | 112.8 / 173.0 |

Paired **p50 / p99 as percentages of main**.

| Request | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: |
| GraphQL root | 98.68 / 99.96 | 100.03 / 102.02 | 102.21 / 102.67 | 100.29 / 99.03 |
| GraphQL validation error | 97.74 / 98.82 | 97.13 / 96.51 | 99.81 / 100.28 | 96.18 / 97.60 |
| Persisted-query miss | 97.17 / 97.71 | 98.42 / 100.45 | 99.97 / 103.88 | 96.35 / 96.74 |
| Legacy `tools/list` | 96.66 / 98.22 | 98.21 / 99.92 | 101.93 / 100.78 | 98.29 / 97.37 |
| Modern `tools/list` | 97.76 / 98.34 | 100.52 / 99.79 | 101.74 / 102.84 | 97.39 / 95.64 |
| Modern unknown tool | 98.66 / 97.81 | 100.56 / 98.34 | 103.76 / 101.14 | 99.51 / 97.86 |
| Legacy tool argument error | 98.18 / 98.96 | 99.80 / 101.92 | 103.00 / 103.97 | 99.21 / 97.12 |
| MCP role denied | 100.30 / 100.65 | 99.56 / 101.09 | 102.30 / 101.69 | 100.20 / 98.80 |
| Malformed GraphQL body | 99.91 / 99.48 | 101.37 / 103.91 | 102.61 / 103.14 | 99.61 / 100.55 |

Median round **p95 / p99.9 in µs**.

| Request | Main | Control | Off | On | Stalled |
| --- | ---: | ---: | ---: | ---: | ---: |
| GraphQL root | 179.3 / 225.3 | 177.6 / 224.2 | 181.7 / 225.8 | 179.4 / 231.3 | 179.6 / 226.7 |
| GraphQL validation error | 177.4 / 221.6 | 174.8 / 222.2 | 170.8 / 220.3 | 180.6 / 229.5 | 170.8 / 216.8 |
| Persisted-query miss | 169.8 / 213.9 | 166.3 / 211.8 | 168.2 / 214.9 | 168.2 / 217.5 | 161.4 / 209.8 |
| Legacy `tools/list` | 161.9 / 206.6 | 159.3 / 205.8 | 156.2 / 200.4 | 159.6 / 205.1 | 157.9 / 204.3 |
| Modern `tools/list` | 166.4 / 211.3 | 162.1 / 207.9 | 160.4 / 207.0 | 171.0 / 212.5 | 159.9 / 205.0 |
| Modern unknown tool | 161.3 / 204.6 | 155.6 / 199.5 | 154.8 / 201.2 | 161.8 / 206.2 | 156.9 / 202.8 |
| Legacy tool argument error | 161.2 / 205.4 | 163.3 / 203.8 | 161.9 / 210.0 | 165.9 / 206.9 | 156.6 / 199.9 |
| MCP role denied | 135.7 / 180.1 | 137.7 / 179.5 | 134.3 / 176.1 | 140.6 / 183.6 | 133.9 / 176.7 |
| Malformed GraphQL body | 156.7 / 201.5 | 155.7 / 198.2 | 156.4 / 203.0 | 159.7 / 205.4 | 152.5 / 198.6 |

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

### Verified-token cache hits and misses

A supplemental run enabled the verified-token cache in the synthetic
JWT fixture, leaving all other settings unchanged. It used one client on CPU 1, server and writer on CPU 0,
stdout drained on CPU 5, and the same two release binaries. Each of
120 rounds rotated the four variants and the order of five cases. Each
case sent 200 warm-ups and 1,000 timed requests. The client checked
every response after timing, using the same harness percentiles as the
pipe probe. The role was always `user`.

- For a hit, repeat the warmed token. For a miss, change the synthetic
  subject on every request, keeping its length and role fixed. Deltas
  of `mokeql_jwt_verified_token_cache_hits_total` and
  `mokeql_jwt_verified_token_cache_misses_total` had to confirm exactly
  1,000 hits or 1,000 misses in every measured batch.
- For the GraphQL root query, repeat the same comment or supply a fresh
  fixed-width counter in it. This changes the normalized-query cache key
  without changing the response. The labels describe the text sent.
  The server does not report actual normalized-query hits per request.
  The MCP operation was modern `tools/list`.

The counters confirmed all 2,400 measured batches. The highest paired
ratios with auditing off were 101.49% for p50 and 101.08% for p99.
The control ranged from 97.40% to 101.40%. Enabled p50 stayed under
105% while p99 ranged from 107.78% to 109.88%. The fresh-text GraphQL
case had the largest p99 increase. No enabled run reported drops.

Median round **p50 / p99 in µs**.

| Request | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| GraphQL, repeated text, token hit | 135.1 / 201.3 | 132.6 / 192.7 | 133.3 / 197.4 | 141.2 / 216.5 |
| GraphQL, fresh text, token hit | 147.4 / 211.5 | 146.8 / 208.9 | 145.9 / 208.9 | 150.3 / 231.6 |
| GraphQL, repeated text, token miss | 154.6 / 220.7 | 156.6 / 222.4 | 155.6 / 220.8 | 162.8 / 240.5 |
| Modern MCP list, token hit | 119.2 / 183.4 | 120.7 / 181.5 | 118.9 / 185.3 | 123.8 / 196.9 |
| Modern MCP list, token miss | 141.8 / 208.0 | 140.2 / 204.2 | 139.4 / 200.0 | 146.7 / 222.0 |

Paired **p50 / p99 as percentages of main**.

| Request | Control | Off | On |
| --- | ---: | ---: | ---: |
| GraphQL, repeated text, token hit | 98.50 / 97.40 | 98.05 / 98.45 | 104.71 / 108.03 |
| GraphQL, fresh text, token hit | 100.43 / 99.43 | 100.11 / 100.08 | 104.58 / 109.88 |
| GraphQL, repeated text, token miss | 98.20 / 101.40 | 101.49 / 100.64 | 104.33 / 107.99 |
| Modern MCP list, token hit | 100.21 / 100.62 | 100.03 / 101.08 | 104.14 / 109.35 |
| Modern MCP list, token miss | 99.42 / 100.36 | 99.73 / 99.07 | 103.84 / 107.78 |

Median round **p95 / p99.9 in µs**.

| Request | Main | Control | Off | On |
| --- | ---: | ---: | ---: | ---: |
| GraphQL, repeated text, token hit | 181.0 / 220.3 | 173.8 / 214.3 | 178.8 / 217.6 | 190.0 / 241.9 |
| GraphQL, fresh text, token hit | 191.2 / 233.8 | 189.5 / 234.7 | 190.6 / 238.7 | 203.3 / 269.4 |
| GraphQL, repeated text, token miss | 200.1 / 249.1 | 200.3 / 247.8 | 199.2 / 242.0 | 210.7 / 272.6 |
| Modern MCP list, token hit | 164.0 / 202.1 | 163.0 / 204.1 | 165.1 / 204.9 | 172.2 / 223.5 |
| Modern MCP list, token miss | 187.0 / 229.6 | 184.5 / 228.0 | 181.7 / 231.0 | 194.8 / 253.1 |

### Comparison before MCP dispatch changed

The same `large` sandbox hosted these earlier measurements. The
reference `9c02aeb0f` included metadata reload, before the MCP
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

On that same base the 100-round error and stalled-pipe comparison had
maximum p99 ratios of 102.30% off, 102.16% on and 101.27% stalled.
All nine cases ran again against `92adfc920` as shown above.

### Earlier comparisons

Main gained a new HTTP dispatcher during this work. The following results
use `85149aeaf` on `large` boat sandboxes, before that change. They are separate from the comparison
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

The earlier five-round pipe experiment on a `large` boat sandbox reached
236% of main at p99 with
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

The 500,000-session fleet target, RSS, latency by observed normalized-query
cache outcome and disconnect latency remain **unmeasured** here. A disconnected caller
has no last response byte. Tests check that it leaves one cancellation
record, including when the node refuses a connection.
The 3% instruction gate is unchanged. The harness stops the engine between
runs, so these latency results cannot establish shutdown delivery. Separate
tests verify event counts, drops, write failures and bounded drain.

## Durable MCP write journal

MCP v1 remains read-only. [Selective writes](adr/0030-selective-mcp-writes.md)
require a separate journal even with `MOKEQL_AUDIT_LOG=off`. The
[journal interface](adr/0030/as-built/258-principal-and-journal.md) is
available for integration. No connector is eligible yet. Setting file paths
does not enable writes or start a writer on a read-only node.

Before installing a write grant, provision two empty, durable, private
regular files. Set `MOKEQL_WRITE_JOURNAL` to the JSON Lines file and
`MOKEQL_WRITE_CHECKPOINT` to the binary checkpoint file. This file adapter requires
Unix file identity checks. Both files must belong to the process's
effective user. Use mode 0600, no links and private parent directories.
Protect the checkpoint on
separate storage with independent access controls. Restrict both retention
and read access separately from HTTP logs. Give each process its own pair.
A node and a stdio child cannot share one because the writer locks both files.
Each checkpoint is the 32-byte BLAKE3 digest of the corresponding complete
line including its newline. A party able to replace both files can rewrite
history.

The journal records the issuer and opaque subject, resolved role, qualified
Command, destructive flag, model tags, metadata revision, transport, phase,
confirmation, outcome, operation and attempt UUIDs, UTC Unix milliseconds
and elapsed microseconds. Null marks unresolved identity, role or Command
and prevents work. Arguments, credentials, rows and free-form errors are
excluded. Each line is limited to 16 KiB. Names are bounded to 512 bytes
per part. Allow up to 128 model tags with an 8 KiB budget, counting each
JSON-encoded tag plus one separator byte. Exceeding either limit produces
a denial with null tags. No control characters are accepted.

### Deadlines and failures

Opening a pair scans its full history. Verification takes longer as the
journal grows, but the deadline stays at 30 seconds. Monitor file growth,
disk space and restart time. There is no automatic rotation or supported
live rotation. Never replace or truncate an active pair.

The writer syncs each line and then its checkpoint before acknowledging
the append. A failed or timed-out append disables that writer. The first
fault in the process triggers a best-effort stderr alert. The unlabelled
`mokeql_write_audit_failures_total` counter on `/metrics` counts the fault
and each subsequent refused append.

The two-second append deadline bounds the wait for acknowledgement.
A stalled system call can finish later, while the worker still holds both
locks. A timed-out outcome is indeterminate to the caller even if it
becomes durable afterward. Once the worker exits, reopening can therefore
show a complete outcome with no pending intent. Check the verified history
and connector receipt before deciding what happened. Never retry a
possibly committed operation.

### Recovery after an interrupted append

1. Stop the writer, wait for both locks to be released and preserve both
   files unchanged for investigation. Work on private copies.
2. Verify each complete line against its checkpoint in order. If an append
   tore before its checkpoint and no earlier intent is open, opening
   fails. With an open intent, the last verified intent may be available
   for inspection, but the damaged pair refuses appends.
3. For a confirmed incomplete final append, restore the last verified
   prefix of **both** files on the copies. Keep the newline of the last
   verified record and exactly 32 checkpoint bytes per retained record.
   Preserve the unverified tail separately. If a complete digest disagrees,
   the damage is unexplained or the prefix cannot be established, keep
   writes disabled and recover from independently verified backups.
4. Restore ownership and permissions, install the repaired pair while
   stopped and reopen it. An open intent blocks new work. Match its
   operation ID against the connector's transactional receipt and rule
   out a late commit before recording a negative resolution. A missing
   receipt or reply alone cannot establish rollback.
