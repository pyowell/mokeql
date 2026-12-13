# As built: MCP result cache

Under [ADR 0008](../../0008-caching-is-opt-in-and-guarded.md).

## Research

[Moka 0.12.16’s synchronous cache](https://docs.rs/moka/0.12.16/moka/sync/struct.Cache.html)
applies `max_capacity` to the sum of entry weights on a best-effort basis.
The cache can temporarily exceed that target. [`weighted_size()`](https://docs.rs/moka/0.12.16/moka/sync/struct.Cache.html#method.weighted_size)
is an estimate. A strict byte limit requires separate accounting.

For a fixed TTL per fill, return the new value’s TTL from both
`expire_after_create` and `expire_after_update`. The [default expiry callbacks](https://docs.rs/moka/0.12.16/moka/policy/trait.Expiry.html)
preserve the existing deadline on replacement and on reads.

[`RemovalCause::was_evicted()`](https://docs.rs/moka/0.12.16/src/moka/notification.rs.html#29-47)
counts `Expired` and `Size` and excludes `Explicit` and `Replaced`.
Report size pressure and TTL expiration separately. Explicit removal here
means write invalidation. Replacements do not increment any of these counters.

[Moka invalidation](https://docs.rs/moka/0.12.16/moka/sync/struct.Cache.html#method.invalidate_all)
makes entries inaccessible immediately and removes them during maintenance.
In a quota test, maintenance reported zero entries and one invalidation
while the old entry still reserved 16,000,520 bytes. The listener now
takes the payload, releasing its bytes and reservations together. The
payload's destructor also covers shutdown.

[BLAKE3 1.8.5’s `Hasher::update`](https://docs.rs/blake3/1.8.5/blake3/struct.Hasher.html)
hashes concatenated bytes. Separate calls for `("ab", "c")` and `("a", "bc")`
both feed `abc`. Prefix each variable-length field with a fixed-width byte
length and each list with its element count to preserve key boundaries.

## Scope and integration

[Opt-in result cache for MCP](https://github.com/pyowell/mokeql/issues/236)
adds the result store and its MCP adapter. No shipped metadata opts in.
Startup and reload pass the resolved policies through
`EngineState::build_mcp_catalog`. The engine reads `MOKEQL_CACHE` once
at startup, with `--cache` taking precedence. Only `off` suppresses
installation. The loader still validates metadata and emits its own
plugin warning. Each catalog exposes one shareable runtime handle,
including a store and generation for namespaced keys. GraphQL does
not use this cache. The [TCP test](../../../../crates/engine/tests/mcp_result_cache.rs)
checks the real routes, including per-model metrics.

## What can share a result

A **key** identifies one frontend operation in one catalog generation and
write epoch. It includes era, tool, decoded query with selection order,
canonical argument values, role, every typed session variable and all
values of each required header. Request ids and source whitespace do
not participate. The key pairs a private BLAKE3 digest with the write epoch. No raw headers or session objects
are stored in entries. A completed local write advances the connector
epoch, making older keys unreachable. Without that epoch the call
bypasses the store. External writes still rely on TTL.

The planner still checks permissions on every call. The adapter walks
local relationship targets, nested remote joins and both children and
queries of remote predicates, including those from authorization filters.
It takes the union of policy, connector preset and pre-NDC hook headers.
It declines an ambiguous connector/collection mapping, a command or any
missing policy. Jitter uses the largest requested percentage to shorten
the smallest TTL. The smallest byte limit wins. A single `coalesce: false`
disables sharing the result fill. [Connector flights](../../0018-request-coalescing-at-the-connector-client.md)
are independent.

An **entry** holds shared serialized result bytes and a fixed expiry.
The current id and cache metadata are added around the bytes on every
reply. Only a successful write of all roots can fill an entry. A **bypass
reason** explains a covered request that could not read or retain a result.
An uncovered request has no cache status. A joined flight counts toward
the status returned to that caller and the separate coalesced count.
The hit ratio is hits divided by hits plus misses. By default, `/metrics`
sums counters across roles at scrape time. It reports
`mokeql_result_cache_total{model,event}` for hits, misses, coalesced calls
and bypasses, and `mokeql_result_cache_evictions_total{model,cause}` for
`expired`, `size` and `write`. Enable [per-role labels](../../0020/as-built/236-metrics-role-labels.md)
with `--metrics-role-labels on` or `MOKEQL_METRICS_ROLE_LABELS=on` only
when a network allow list or authentication protects `/metrics`. Reload
keeps the setting and creates a fresh catalog, counters and cache.
Outstanding fills can only write into their original cache.

## Memory at high concurrency

The first admission in a newer epoch invalidates previous entries and
runs maintenance before reserving space. Concurrent fills in the same
epoch take a shared guard only during admission. A late fill from an older
epoch bypasses admission. Hits skip the epoch guard. A full model quota
can still refuse a fill in the same epoch until space becomes available.

Each model has a 24 MiB quota across its roles in a catalog. A multi-model
entry charges each model the whole weight and the process only once.
The weighted target is 32 MiB per active catalog. Before insert, a process-wide
atomic reservation caps all overlapping generations at 48 MiB together.
Each charge includes the exact-sized result buffer, 512 bytes for the key
and bookkeeping, and the references to model counters. This bounds charged
bytes, not RSS. Allocator overhead, moka indexes and in-flight responses
are separate. Counters scale with configured roles and models. Flights
last only for active requests. There is no session map, sticky routing or
allocation per idle session. Unique users can reduce the hit rate.
[Spec 02](../../../spec/02-north-star-and-latency-budget.md) H1–H6,
including latency and RSS at 500,000 sessions, remain unmeasured.

## Invoice measurement

The [replay recommendation](235-cache-justification.md) remains advisory.
Leave Invoice off. Paul decides which models tolerate stale results.
The replay projections exclude reuse across sessions and are not an
upper bound. This experiment isolates the cost of an individual operation.
Production repeat rates and cross-session savings remain unmeasured.

One large sandbox ran release binaries from main `0df06ce21` and this branch
against the same synthetic Chinook Postgres and connector. The server
used one core, the client and containers used the remaining cores.
`latency-harness run` drove concurrency one, seed 235, shuffled requests
from the [Invoice replay](../../../../crates/latency-harness/workloads/replay/mcp_agent_sessions.json)
with its JWT roles and tenants. Each arm started a fresh server and
warmed up for 320 requests. The normal latency mode measures from the
client even when a hit has no connector span.

Main, control A and control B used one unchanged binary. The candidate
had no policies. For the two covered arms only, a temporary harness build
installed a 30-second Invoice policy at catalog construction with zero
jitter, a 1,000,000-byte limit and coalescing on. Forced misses advance
the connector write epoch once per request. This measures a cold key
including that increment. No policy or benchmark switch ships.

### Initial comparison

Twenty rounds each ran main, candidate, hit, miss, control A and control B,
reversing the entire order on even rounds. All 480,000 measured calls
succeeded. The paired candidate/main p50 and p99 ratios were 111.1% and
105.5%. Within the same binary, control B/A p99 ranged from 58.9% to
136.5%. Main at the ends of the sequence had a median p50 of 1,028.6 µs,
versus 1,193.5 and 1,247.8 µs in the control positions. This confounds
position and binary. The early build predated final input normalization
and the borrowed root policy check. Its harness used a copy of the metadata
and omitted the identity check on that copy.

### Balanced comparisons

Two further series rotated the initial order one position left after each
pair of rounds and reversed it for even rounds. Each arm ran four times
in every position per series. The harness passed the same metadata instance
to the catalog and the call, checked each measured hit or miss in the server
and checked that the arm reached the final request. Each series completed
24 rounds of 2,000 requests per arm without errors.

Before review, paired no-policy/main was 100.4% / 104.7%, with control p99
ratios of 64.4%–154.6%. The table shows the reviewed implementation,
including the model quota, epoch guard, canonical filters and standalone
result writer. The [trimmed report](236-mcp-result-cache.json) retains
per-tool results for this series and combined results for both earlier
series. All 1,056,000 measured requests across the three series succeeded.

Each cell shows p50 / p99. Times in µs are medians of per-run client
percentiles. Percentages are medians of within-round ratios. The first
and next pages use offsets 0 and 5. A and B are the main controls.

| Invoice | Main µs | No policy µs | Hit µs | Miss µs | No policy/main % | Hit/miss % | Hit/main % | B/A % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| all | 1229.4 / 1803.0 | 1310.3 / 1847.0 | 147.3 / 222.3 | 1514.8 / 2025.9 | 102.4 / 102.1 | 10.0 / 11.2 | 12.0 / 12.6 | 91.9 / 93.8 |
| lookup | 1243.8 / 1824.7 | 1315.6 / 1875.0 | 150.4 / 225.4 | 1524.0 / 2031.0 | 102.3 / 104.0 | 10.2 / 11.9 | 12.1 / 13.2 | 92.2 / 93.1 |
| first | 1267.2 / 1829.4 | 1336.5 / 1883.0 | 147.2 / 220.1 | 1549.6 / 2026.0 | 102.0 / 102.9 | 9.8 / 11.1 | 11.6 / 12.4 | 92.3 / 95.0 |
| next | 1260.8 / 1797.0 | 1335.9 / 1862.2 | 147.8 / 224.3 | 1551.9 / 2000.0 | 102.3 / 103.0 | 9.8 / 11.2 | 11.8 / 12.6 | 91.7 / 91.9 |
| count | 1177.8 / 1729.7 | 1249.8 / 1746.3 | 139.5 / 212.6 | 1429.3 / 1930.8 | 101.8 / 100.2 | 10.1 / 11.3 | 11.9 / 12.3 | 92.0 / 94.4 |

Hits beat both main and misses in every round for the combined workload.
The paired miss/main ratio was 110.5% / 110.4%. A cold key pays for
planning, key construction, execution and admission. The measured miss
overhead reinforces the recommendation to leave Invoice off.

Without a policy, p50 was higher in 13 of 24 rounds and p99 in 15.
The p99 ratio was 103.9% in forward order and 102.1% in reverse order.
The same-binary B/A p99 ratios ranged from 69.3% to 107.9%.
These measurements do not establish zero latency regression. None of
the runs exercised a fleet, a production trace or 500,000 concurrent sessions.

### Integrated engine

One large sandbox ran main `a5d39769f` and the integrated release build
on the same Postgres and connector. The fixture, seed, pinning and
320 warmups followed the earlier balanced runs. The four Invoice
requests ran in shuffled order at concurrency one. Each of 24 rounds
ran six arms, reversing order on even rounds and rotating by one after
each pair. The [trimmed report](236-mcp-result-cache.json) includes
the integrated series, binary SHA-256 digests, per-tool percentiles and
counter totals. The subsequent review grouped the metric families on
scrape and added tests. It did not change MCP request handling. All
288,000 measured requests succeeded.

Main and both controls used the identical main executable. The candidate
used one unmodified executable for all three arms. A temporary metadata
fixture enabled Invoice for 30 seconds with `x-mokeql-sample` in the key.
A sandbox-only latency-harness client sent a fixed-width header on every
arm, varying its value only for forced misses. Each hit arm reported
16 misses and 2,304 hits including warmup. Each forced-miss arm reported
2,320 misses. No arm reported a bypass. These are a new paired comparison,
not directly comparable to the earlier epoch-increment experiment.

Medians of run p50 / p99 in µs and paired ratios in percent follow.

| Invoice | Main µs | No policy µs | Hit µs | Miss µs | No policy/main % | Hit/miss % | Hit/main % | B/A % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| all | 236.6 / 449.1 | 236.7 / 458.1 | 38.8 / 75.8 | 269.3 / 510.4 | 96.5 / 97.1 | 14.3 / 15.0 | 16.1 / 16.2 | 102.8 / 100.8 |
| lookup | 237.9 / 440.7 | 238.1 / 453.5 | 39.8 / 78.8 | 270.8 / 519.5 | 96.6 / 97.1 | 14.7 / 15.1 | 16.4 / 15.9 | 103.1 / 98.6 |
| first | 243.2 / 468.3 | 243.2 / 474.9 | 38.9 / 77.1 | 278.1 / 529.3 | 96.9 / 99.0 | 14.1 / 15.0 | 15.7 / 15.7 | 103.5 / 99.8 |
| next | 242.9 / 455.6 | 238.3 / 464.1 | 39.2 / 77.8 | 275.9 / 511.9 | 96.0 / 101.7 | 14.2 / 14.3 | 15.9 / 16.2 | 102.2 / 99.8 |
| count | 225.1 / 412.5 | 225.7 / 437.5 | 36.5 / 70.3 | 253.1 / 488.9 | 97.3 / 97.1 | 14.3 / 14.9 | 15.9 / 17.0 | 103.2 / 100.1 |

Hits beat misses and main in every combined round. Miss/main was
112.1% / 109.9%. The same-binary control A measured 241.3 / 476.0 µs,
B 248.8 / 485.2 µs. B/A p99 ranged from 53.5% to 138.7%. No-policy
p99 exceeded main in 10 rounds. This spread prevents a claim of zero
latency regression. Production reuse and high-concurrency targets remain
unmeasured. No fleet or perf-full run.

### Instruction counts

[The final CI gate for the initial cache](https://github.com/pyowell/mokeql/actions/runs/49140355232/job/151163645792)
passed with a 3% limit. The maximum increases in tier 1 and MCP
tools/list were 0.10% and 0.06% respectively. Modern list measured
8,186 to 8,191 and legacy 4,924 to 4,869. All five MCP decode cases
fell. The follow-up adds `iai_mcp_uncovered` for a model read without
a policy. It counts a warmed `tools/call` through to serialized bytes
and checks that the request reaches the connector.

On a large sandbox the new case measured 238,517–238,815 instructions
in five runs. A paired build measured 238,719 on main `a5d39769f` and
238,637 on the integrated build before metric grouping (−0.03%). For
this comparison only, main received the new benchmark, manifest entry
and header constant. Both sides used the gate's linker flag and separate
build directories. The case runs a loopback connector with a fixed empty
row set on the same current-thread runtime as the handler. The 3% gate
will have a native baseline for this case once it lands on main.
