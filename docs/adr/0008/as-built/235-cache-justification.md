# As built: replaying MCP agent sessions to assess result caching

Under [ADR 0008](../../0008-caching-is-opt-in-and-guarded.md), ticket [#235](https://github.com/pyowell/mokeql/issues/235).

**Recommendation for Paul. Leave Invoice without a CachePolicy.** Even this
repeat-friendly sequence projects just 0.06, 0.29 and 0.41 ms saved per
session at 5, 30 and 60 seconds. The extra 30 seconds of staleness from
30 to 60 buys about 0.13 ms. A real trace showing frequent repeated invoice
lookups and an explicit tolerance for stale totals would justify revisiting
30 seconds first. Paul decides. Other Chinook models and production repeat
rates are unmeasured. No result cache or policy ships here. Opt-in, isolation
by role and all variables, leak tests and global and per-model kill switches
remain requirements.

## Result-cache opportunity

All 80 runs produced the same counts. Each had 1,656 requests including
786 tool calls. Triples below follow 5 / 30 / 60 seconds. Server engine and
connector costs are medians of the head runs' mean miss costs in µs.
Savings are medians of projected totals per 160 sessions in ms. Medians
are calculated independently, so rows need not sum to the total.

| Invoice tool | Calls | Recent repeats | Fixed-TTL hits | Engine / connector µs | Potential ms saved |
|---|---:|---:|---:|---:|---:|
| Get ID 1 | 328 | 33 / 147 / 168 | 33 / 119 / 168 | 55.4 / 292.0 | 10.30 / 37.06 / 52.40 |
| Query offset 0 | 188 | 0 / 28 / 28 | 0 / 28 / 28 | 54.3 / 294.4 | 0 / 8.86 / 8.86 |
| Query offset 5 | 93 | 0 / 0 / 0 | 0 / 0 / 0 | 55.3 / 291.6 | 0 / 0 / 0 |
| Aggregate count | 177 | 0 / 0 / 17 | 0 / 0 / 17 | 51.4 / 266.5 | 0 / 0 / 4.89 |
| All tools | 786 | 33 / 175 / 213 | 33 / 147 / 213 | 54.3 / 286.2 | 10.30 / 45.89 / 66.19 |

Recent tool repeats were 4.2% / 22.3% / 27.1%. Fixed TTLs would cover
4.2% / 18.7% / 27.1%, saving an optimistic 2.43% / 10.73% / 15.48%
of all measured client time. A lookup at second 53 can follow one at 24
by 29 seconds, yet miss a 30-second entry filled at second 4. The 70
reopened cards among 230 reads all repeated within 5 seconds and earned
zero hits. No other discovery or resource request repeated.

### Per-key evidence

Tenant is the complete additional variable set. Each label below fixes the
tool and arguments in the workload. Divide the three repeat counts by calls
for that key's ratios. The JSON report also emits those ratios directly.

| Role / tenant | Label | Calls | Repeats | Hits | Engine / connector µs | Potential ms saved |
|---|---|---:|---:|---:|---:|---:|
| admin / a | lookup | 82 | 6 / 39 / 44 | 6 / 30 / 44 | 55.4 / 287.5 | 1.9 / 9.2 / 13.6 |
| admin / a | first | 47 | 0 / 9 / 9 | 0 / 9 / 9 | 55.0 / 293.6 | 0 / 2.8 / 2.8 |
| admin / a | next | 23 | 0 / 0 / 0 | 0 / 0 / 0 | 55.9 / 290.9 | 0 / 0 / 0 |
| admin / a | count | 44 | 0 / 0 / 6 | 0 / 0 / 6 | 52.0 / 262.4 | 0 / 0 / 1.7 |
| admin / b | lookup | 95 | 14 / 42 / 52 | 14 / 34 / 52 | 56.0 / 287.5 | 4.4 / 10.7 / 16.2 |
| admin / b | first | 48 | 0 / 5 / 5 | 0 / 5 / 5 | 55.3 / 293.0 | 0 / 1.6 / 1.6 |
| admin / b | next | 26 | 0 / 0 / 0 | 0 / 0 / 0 | 56.6 / 289.0 | 0 / 0 / 0 |
| admin / b | count | 46 | 0 / 0 / 3 | 0 / 0 / 3 | 51.8 / 264.0 | 0 / 0 / 0.8 |
| user / a | lookup | 78 | 5 / 33 / 37 | 5 / 27 / 37 | 54.7 / 293.3 | 1.5 / 8.4 / 11.3 |
| user / a | first | 47 | 0 / 6 / 6 | 0 / 6 / 6 | 54.2 / 295.1 | 0 / 1.9 / 1.9 |
| user / a | next | 21 | 0 / 0 / 0 | 0 / 0 / 0 | 54.6 / 288.8 | 0 / 0 / 0 |
| user / a | count | 46 | 0 / 0 / 5 | 0 / 0 / 5 | 51.0 / 265.9 | 0 / 0 / 1.5 |
| user / b | lookup | 73 | 8 / 33 / 35 | 8 / 28 / 35 | 54.6 / 290.2 | 2.5 / 8.7 / 10.9 |
| user / b | first | 46 | 0 / 8 / 8 | 0 / 8 / 8 | 53.9 / 295.5 | 0 / 2.5 / 2.5 |
| user / b | next | 23 | 0 / 0 / 0 | 0 / 0 / 0 | 55.1 / 288.1 | 0 / 0 / 0 |
| user / b | count | 41 | 0 / 0 / 3 | 0 / 0 / 3 | 50.7 / 268.0 | 0 / 0 / 0.9 |

## Paired end-to-end latency

On Dec 13, 2026 one large boat sandbox ran Postgres and ndc-postgres
NDC v0.2 on Chinook, the release engine pinned to one core, concurrency
one. Each of 20 rounds ran main (`9d4d7e8e5`), head, control A and control B,
reversing that order every other round. Both controls used the saved main
binary. The same replay client drove all arms. All 132,480 measured calls
succeeded. Values are medians of each run's nearest-rank p50 / p99 in µs,
then medians of within-round ratios in percent. The last column shows the
range of single-round control p99 ratios.

| Path | Main µs | Head µs | Head/main % | B/A % | B/A p99 range % |
|---|---:|---:|---:|---:|---:|
| server/discover | 111.6 / 156.4 | 113.1 / 162.7 | 100.9 / 103.0 | 100.1 / 101.0 | 89.7–126.4 |
| tools/list | 95.8 / 141.8 | 98.0 / 151.3 | 101.1 / 105.9 | 100.3 / 97.0 | 77.9–113.5 |
| resources/list | 85.7 / 131.9 | 86.2 / 136.8 | 101.2 / 107.8 | 99.9 / 98.6 | 76.6–132.3 |
| Schema | 79.4 / 124.4 | 80.9 / 128.8 | 100.8 / 110.4 | 100.8 / 96.4 | 72.4–149.5 |
| Invoice card | 87.8 / 134.6 | 87.8 / 136.9 | 98.7 / 101.9 | 100.2 / 99.7 | 83.6–121.6 |
| Get | 425.1 / 581.0 | 428.3 / 571.5 | 99.9 / 101.1 | 99.7 / 100.7 | 68.9–129.2 |
| First page | 435.0 / 595.1 | 439.0 / 589.5 | 101.0 / 99.6 | 99.7 / 99.0 | 80.6–128.9 |
| Next page | 429.8 / 622.2 | 434.4 / 630.2 | 100.1 / 92.1 | 100.4 / 106.6 | 73.6–190.5 |
| Count | 402.0 / 540.8 | 405.4 / 555.0 | 100.7 / 101.1 | 100.4 / 96.4 | 57.4–121.2 |

The tail is noisy. With 93 next-page requests, p99 is the maximum.
Schema p99 was higher in both orders (111.6% with main first and 104.7%
with head first). A single-round range is not a confidence interval. The
direct check for hot-path changes was stronger here. The main and candidate
engine executables compared byte for byte equal (SHA-256
`cfeaf080139ba9b9c7255308e1a09c460ac11c756907157e91497367fa6568be`).
There is no engine speedup claim or gate change.

## What a client sends

The [mcpfs compatibility run](../../0016/as-built/107-mcpfs.md#the-client) saw
`server/discover` first, then `tools/list` and `resources/list` on a fresh
mount. The [test](../../../../crates/engine/tests/mcpfs.rs) checks that schema
and model files match `resources/read` and named options produce the same
results as `tools/call`. The [pinned mcpfs client][mount] can reuse resource
bytes for up to 30 s. Each tool invocation sends a request and clears that
server's resource cache on completion. Reopening a card after a lookup can
therefore cause a second read even within 5 s.

In VS Code, [tool discovery][tools] and [resource browsing][browse] are
separate. Opening a [resource][read] and [calling a tool][call] are distinct
requests. An agent can inspect a card before choosing a tool without fetching
every card in the catalog.

## Replay assumptions

The [workload](../../../../crates/latency-harness/workloads/replay/mcp_agent_sessions.json)
models 160 synthetic sessions. No production trace informed the frequencies.
Seed 235 draws a new JWT subject's profile uniformly from `admin` and `user`
crossed with `x-mokeql-tenant` values `a` and `b`. The [Invoice fixture][invoice]
restricts fields for the user role. Neither role filters by tenant. A tenant
still separates keys, even for identical results.

Each session starts with `server/discover`, tools and resources lists, schema
and one model card. The agent looks up invoice 1, reads the first five invoices
in ID order and counts invoices. Each optional step has an independent draw.
After the lookup, 50% reopen the card and 25% retry the lookup. Then 60% request
the next five rows, 50% repeat the lookup after a question, 20% revisit page
one, 25% check the lookup again and 10% repeat the count. The fixed invoice,
small catalog, short list and absence of a client tool-result cache favor reuse.

Times in the file are logical seconds from session start. Sessions are more
than 60 logical seconds apart. The client skips think time and sends one
request at a time over pooled loopback HTTP using MCP 2026-07-28. Every engine
warms each request for each profile and checks every tool against its GraphQL
twin before sampling. The timer runs through the last response byte. Any HTTP,
RPC, tool, twin or required timing failure aborts the run.

## Counting and cost

For each role, complete set of session variables, method and parameters,
a repeat has a previous identical request less than the window length ago.
Divide by all requests for that key, including first observations. JSON-RPC
IDs vary freely. A different offset is a different key. A fixed TTL starts
on a miss, expires at equality and never extends on a hit. The
[per-role catalog][catalog] can have repeats but earns no result hits.
The workload has fixed metadata, no forwarded headers, no writes and no
evictions. It models no fill or invalidation costs ([spec 05][cache]).

Every call actually misses. The [header](../../../../crates/utils/tracing-util/src/server_timing.rs)
reports milliseconds. Connector time includes the database and sums
`send_request` and `read_response_body` for this single connector call.
Server-side engine time is `total` less that sum. End-to-end engine overhead
also includes time outside the header. Each modeled hit saves at most
`max(0, total − authentication_middleware − 23.3 µs)`, keeping authentication
and all time outside the header. The 23.3 µs is the [decoded-call hit
proxy](../../0017/as-built/142-decoded-call-cache.md#the-paired-run) from
ADR 0021 at one core and concurrency one (reference p50, p99 39.7 µs).
It is a lower bound assumed for the hit path. The actual cost of isolating,
looking up and serving a cached result remains unmeasured.

[mount]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/README.md#mount-cache
[tools]: https://github.com/microsoft/vscode/blob/5a0880be80b0c885ec4905e00fb105cb5d88cc5b/src/vs/workbench/contrib/mcp/common/mcpServer.ts#L1174-L1191
[browse]: https://github.com/microsoft/vscode/blob/5a0880be80b0c885ec4905e00fb105cb5d88cc5b/src/vs/workbench/contrib/mcp/common/mcpServer.ts#L638-L651
[read]: https://github.com/microsoft/vscode/blob/5a0880be80b0c885ec4905e00fb105cb5d88cc5b/src/vs/workbench/contrib/mcp/common/mcpResourceFilesystem.ts#L293-L298
[call]: https://github.com/microsoft/vscode/blob/5a0880be80b0c885ec4905e00fb105cb5d88cc5b/src/vs/workbench/contrib/mcp/common/mcpServer.ts#L1362-L1372
[invoice]: ../../../../crates/engine/tests/execute/aggregates/root_field/filtering/metadata.json
[catalog]: ../../../spec/10-mcp-frontend.md#resources-and-prompts
[cache]: ../../../spec/05-caching.md#caching-strategy

## Reproduction and bounds

On one large boat sandbox, build the main engine in release mode and save
its binary in `target/base`. With this change in the worktree, run the
following on demand.

```sh
cargo xtask bench crates/latency-harness/workloads/replay/mcp_agent_sessions.json \
  --repeat 20 -- --agent-sessions \
  --variant main=target/base --variant head=target/release \
  --variant control_a=target/base --variant control_b=target/base
```

The report in `target/bench/mcp_agent_sessions.json` is an array in execution
order. Each entry has the round, variant, machine, seed, session count,
decode floor, per-request `report.latency_us` and per-key `report.keys`.
Divide each key's `miss_totals_ns` by its request count for means.
Each window gives recent repeats and their ratio, projected fixed-TTL hits
and total nanoseconds those hits could save.

The client admits 64 KiB of workload JSON, 16 identity profiles, 32 named
requests, 64 steps and 1,024 sessions at most. It generates one session at
a time. At most 512 keys each retain one previous observation and three
fill times with counters. One round's latency samples hold at most 65,536
integers (512 KiB of values), replies are limited to 1 MiB each and the
client writes one variant at a time. No results are retained between calls.

No engine code, connection handling or admission limits change. There is
no new per-session state on the server, no change to request routing and
no added instructions on the hot path. [Spec 02](../../../spec/02-north-star-and-latency-budget.md#high-concurrency)
H1–H6, including latency, capacity and memory at 500,000 sessions, remain
**unmeasured** here. No fleet run or `perf-full` was requested or launched.
