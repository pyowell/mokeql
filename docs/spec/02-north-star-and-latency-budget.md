# 02 North-star metric and latency budget

Part of [MokeQL spec v0.8](README.md).

## North-star metric

| Property | Value |
|---|---|
| Metric | Client-observed wall-clock time from sending the first request byte to receiving the last response byte |
| Percentiles | p50, p95, p99 (p99.9 tracked, not targeted) |
| Sliced by | Endpoint (`/graphql`, `/mcp`), operation (persisted query id or tool name), role, cache hit or miss |
| Includes | Network, TLS, auth, every engine stage, connector round trips, database time, serialization, transfer |
| Excludes | An agent's own LLM thinking time, which is tracked separately as tool-description tokens |

1. **Measure at the client.** The oha and goose harnesses record wall clock per request. In production, clients report OpenTelemetry client spans, and every response carries a `Server-Timing` header with stage durations (new).
2. **Break it down on the server.** A root span runs from the first byte read to the last byte written. Upstream already has spans named `execute_query`, `plan`, `execute`, `execute_query_field_plan`, `collect_arguments`, `execute_remote_join_query` and `response_join` (`graphql/frontend/src/query.rs`, `steps.rs`, `execute/src/execute/remote_joins.rs`).
3. **Add the missing spans.** Connector network time apart from JSON decode, response assembly, serialization and body write, cache lookup. None of these has its own span today (hypothesis from reading the span list; check in Jaeger).
4. **Report engine overhead.** Engine overhead is end-to-end minus connector and database time. That is the part MokeQL owns outright; pushdown and caching shrink the rest.

## Latency budget per stage

Reference query: `albums_artist_50` of the benchmark workload, `crates/latency-harness/workloads/chinook.json` (ndc-postgres on the Chinook data; one model, 50 rows, one same-connector object relationship), result cache miss, tier 1 caches warm unless a row says miss, engine pinned to one core at concurrency 1 (profile `one-core-c1`), on a boat `large` sandbox.

**Stage run** (the benchmark of every row unless it names another): `cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- --variant base=<baseline build> --variant head=<candidate> --stages base --stages head --stages-one-in 10`, where the baseline build is `726c7b8`; each figure is the median of 5 runs. When the baseline build's figures on the sandbox differ from the baseline column by more than their run-to-run spread, compare as ratios: head ÷ base ≤ budget ÷ baseline. "Off" is a build with the tier 1 caches compiled out (`tier1-cache/off`, [ADR 0015](../adr/0015-tier-1-caches.md)).

The baseline is [#9's](../adr/0005/as-built/9-upstream-baseline.md): stage figures from stock upstream's code with MokeQL's stage spans added (`726c7b8`), since stock upstream has none; end-to-end figures from stock upstream itself. Budgets are set from it in [ADR 0017](../adr/0017-revised-latency-budgets.md) (proposed), which keeps the old proposal.

| Stage | Budget p50 / p99 | Baseline p50 / p99 | Span | Measured with |
|---|---|---|---|---|
| Auth, noAuth | 5 µs / 20 µs | 4.4 / 10.1 µs | `authentication_middleware` | Stage run |
| Auth, JWT | 10 µs / 50 µs, unmeasured | none | `authentication_middleware` | Stage run of a JWT variant of chinook (not built) |
| Parse, tier 1 miss | 10 µs / 30 µs | 8.8 / 21.1 µs | `parse` | Stage run, off |
| Normalize and validate, tier 1 miss | 30 µs / 80 µs | 26.7 / 60.8 µs | `normalize` | Stage run, off |
| Parse and normalize, normalized-query cache hit or persisted query | 5 µs / 15 µs together | 35.5 µs p50, uncached | `parse`, `normalize` | Stage run; persisted queries: stage run of a chinook variant that sends them by id (not built) |
| IR and plan, plan-cache miss | 70 µs / 150 µs | 69.6 / 145 µs | `generate_ir` + `plan` | Stage run, off |
| IR and plan, plan-cache hit | 45 µs / 100 µs | 69.6 / 145 µs, uncached | `generate_ir` + `plan` | Stage run |
| NDC request build | 15 µs / 40 µs | 10.8 / 25.9 µs | `build_ndc_request` | Stage run |
| Connector round trip, with DB | no slower than upstream | 2,295 / 3,749 µs | `send_request` + `read_response_body` | Stage run |
| Connector round trip, minus DB (phase 3) | 300 µs / 1 ms over HTTP; near 0 in-process; unmeasured | none | the connector's own spans | Stage run with ndc-postgres's spans collected (not built) |
| Decode connector response | 60 µs / 120 µs (after [ADR 0014](../adr/0014-serialize-straight-from-rowset.md) step 2; the baseline until then) | 116 / 203 µs | `deserialize_response` | Stage run |
| Remote joins | slowest branch, not the sum; unmeasured | none in chinook | `execute_remote_join_query` | Stage run of `remote_join` in `crates/latency-harness/workloads/smoke.json` |
| Assemble and serialize | 60 µs / 120 µs (after [ADR 0014](../adr/0014-serialize-straight-from-rowset.md) step 1; the baseline until then) | 193 / 371 µs | `process_response` + `assemble_response` + `serialize_response` + `write_response` | Stage run |
| MCP layer, its own time (MCP only) | 20 µs / 60 µs, unmeasured | none | `mcp` minus its plan, execute and write children | Stage run of the reference query's MCP twin (phase 2, not built) |
| Engine overhead, server side | ≤ 380 µs / ≤ 650 µs | 617 / 1,029 µs | root minus connector round trip | Stage run |
| Engine overhead | ≤ 680 µs / ≤ 1,050 µs | 922 / 1,416 µs | end to end minus connector round trip | Stage run |

The two engine-overhead rows assume tier 1 cache hits, as in a steady run of the workload, which repeats each query's text, and ADR 0014 steps 1 and 2.

### Other system targets

"Paired" means variants run back to back in each round of `cargo xtask bench`; a target holds when the median of the per-round ratios meets it and at least 4 of 5 rounds are under 100 %. Synthetic presets are those of `cargo xtask supergraphs` (heavy, and light with `--permissions light`).

| Metric | Target | Baseline it is set from | Measured with |
|---|---|---|---|
| `/graphql` end to end vs stock upstream | All five chinook queries together: p50 and p99 ≤ 95 % of upstream's; `albums_artist_50`: p50 ≤ 92 %, p99 ≤ 95 %; no query above 100 %; paired, on `one-core-c1` and `one-core-c8` | Upstream, one core, c1: 1,970 / 3,632 µs all, 2,959 / 3,960 µs reference; c8: 3,321 / 5,883 and 3,973 / 6,276 µs | `cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- --variant upstream=<stock build> --variant mokeql=<candidate>` |
| `/graphql` throughput per core | At least upstream's, paired | 2,322 req/s, upstream, one core, c8 | The same run, `one-core-c8` |
| End-to-end tools/call vs the same query on `/graphql` | p50 and p99 no slower than GraphQL, per query, paired | The GraphQL twins (row 1) | Chinook queries and their MCP twins in one workload (needs a per-request endpoint in the harness; phase 2, not built), `one-core-c1` and `one-core-c8` |
| Throughput per core, tools/call | at least the GraphQL req/s for the same query | No per-query figure yet; the five queries together on `/graphql`, upstream, one core, c8: 2,322 req/s | The same workload, `one-core-c8` |
| tools/list time in the `/mcp` root span | p50 ≤ 20 µs on `one-core-c8`, flat as model count grows in compact mode (50, 500 and 2,000 models within 10 %); unmeasured | No counterpart; the cheapest `/graphql` request spends 162 µs in the root besides the connector, 69 of it in named stages | `/mcp` root span of a tools/list workload with stages on the light presets with 10 roles, and `iai_mcp_tools_list` (not built) |
| Throughput per core, tools/list | ≥ 50,000 req/s; unmeasured | none | The same tools/list workload, one core at concurrency 64 (concurrency 8 caps near 27,000 req/s at ~300 µs per request outside the root) |
| tools/list size | ≤ 2.5 KB (2,560 bytes) per tool on average | not a latency | Catalog snapshot test on the chinook metadata and the synthetic presets |
| Catalog build at metadata load (500 models, 10 roles) | ≤ 50 ms, and no longer than `engine::build_state` on the same preset | `build_state` 41 to 66 ms heavy, 32 ms light; resolve 1.67 to 2.0 s heavy, 454 ms light | criterion in `crates/mcp/benches` beside `synthetic-supergraph`'s `metadata_resolve`, on `supergraph-500m-10r.json` and `supergraph-500m-10r-light.json` (not built) |
| Cold start to first `/mcp` 200 (500 models) | ≤ 10 % over the stock engine's cold start to its first `/graphql` 200 on the same preset (1 and 10 roles, heavy and light) | Stock: 43 ms with 1 role; 516 ms light and about 1.9 s heavy with 10 roles | Cold-start harness starting both binaries on the same preset (not built) |
| Metadata hot reload (500 models, 10 roles) | ≤ 1 s on the light preset, ≤ 10 % over the stock build on the heavy one; zero failed requests on both | Reload not measured; stand-in: the stock engine's cold build of the preset, about 0.52 s light, about 1.9 s heavy | Reload under load (spec 14): `engine_serves`'s role-filtered query sent by the latency harness through a reload, on those presets (not built) |
| Added memory (500 models, 10 roles) | ≤ 50 MB RSS over the stock engine; unmeasured | none | RSS after the same warm-up of both engines (`engine_serves`'s role-filtered query on the heavy and light presets; not built) |
| Allocations per tools/call | fewer than the GraphQL path for the same query; unmeasured | none | dhat on the reference query's MCP and GraphQL twins (not built) |
| Context search, when enabled | p99 ≤ 200 µs; unmeasured | none | criterion; its workload is defined with the feature (phase 7), none yet |

> **Revised against the baseline** ([ADR 0017](../adr/0017-revised-latency-budgets.md), proposed; Paul can overrule it): budgets and targets with a baseline number are set from it; rows marked unmeasured keep their earlier proposal until their benchmark exists. The proposal these tables replaced is kept in the ADR.

MCP should beat GraphQL end to end, because it skips GraphQL parsing and validation and builds the OpenDD query directly.

## High concurrency

> **Paul's goal (Dec 7, 2026):** "no degradation across 500k concurrent user sessions... if a lot of users connect and are requesting, make sure we can serve them quickly. Caching helps."

This section turns that goal into targets a load test can check. Every number in it is **proposed, to be measured**: it was set before any run at this scale, and the first run of the fleet workload revises it, as [ADR 0017](../adr/0017-revised-latency-budgets.md) did for the budgets above. How the engine is built to meet it is [ADR 0020](../adr/0020-session-and-cache-model-for-high-concurrency.md) (proposed). The load test ([#134](https://github.com/pyowell/mokeql/issues/134), [#135](https://github.com/pyowell/mokeql/issues/135)) runs only on demand: on a pull request labelled `perf-full`, by manual dispatch, or before a release, never on every pull request.

### Terms

| Term | Meaning, as the load test measures it |
|---|---|
| Session | One client identity: one JWT with its own `sub` and session-variable values. MokeQL keeps no server state for it ([ADR 0020](../adr/0020-session-and-cache-model-for-high-concurrency.md)); it exists for the engine only as the token on each request and the connection it arrives on. |
| Connected session | A session that holds one open TCP connection to a node (HTTP/1.1 keep-alive or HTTP/2), has sent at least one successful request on it, and has not closed it. Idle connected sessions count. |
| Node | One `mokeql` process on one machine of a named type (for the load test, a boat sandbox type, recorded in the result), with its own connector and database capacity sized so they are not the bottleneck (see "Backend-bound" below). |
| Single-user p50 / p99 | The fleet workload's request mix sent by one session at concurrency 1 to one node of the same build and type, with the same warm-up. Measured in the same round as the loaded run it is compared with. |
| Offered load | Requests per second the load generator starts on a fixed schedule (open loop), whether or not earlier ones have answered. Latency is timed from each request's scheduled start, so a stalled engine shows up in the tail (no coordinated omission). |

### The fleet workload

The workload that every target below is judged on. Its file, `fleet.json`, lives with the others in `crates/latency-harness/workloads/` once [#134](https://github.com/pyowell/mokeql/issues/134) builds it.

| Property | Value |
|---|---|
| Data and connector | The chinook data on ndc-postgres, as the benchmark workload ([14](14-benchmarking-plan.md)). |
| Sessions | 500,000 distinct JWTs across the fleet, signed as the auth config expects; on one node, that node's connection capacity (below). |
| Roles | 10 roles; sessions spread over them with a Zipf exponent of 1 (the largest role about a third of the sessions). Each role filters rows on at least one session variable whose value differs between sessions, so session-variable values really vary. |
| Requests | The five chinook queries and, once their twins exist ([#104](https://github.com/pyowell/mokeql/issues/104)), their `/mcp` `tools/call` twins: 80 % `/graphql`, 20 % `/mcp`. Until the twins exist, 100 % `/graphql`, and the result says so. |
| Rate per session | Each session sends on average one request every 10 s (0.1 req/s), with exponential gaps; 500,000 sessions offer 50,000 req/s to the fleet. |
| Cache mix | 90 % of requests repeat a query text, role and variable values that the node has already served (tier 1 hits); 10 % carry a fresh variable value that was never sent before (tier 1 misses). The result reports the measured hit ratio of each tier 1 cache, and of the plan cache and coalescing where they are built. No result cache (phase 5) is on. |
| Warm-up | Every session connects and sends one request before measuring starts; then 60 s of steady load; then at least 300 s measured. |

### Targets

| # | Target (proposed, to measure) | Checked by |
|---|---|---|
| H1 | **Fleet tail.** With about 500,000 connected sessions spread over N nodes, each node at or below its rated capacity (H2), end-to-end p99 over all requests is **at most 105 %** of single-user p99, and p50 at most 105 % of single-user p50. Pass when the median of the per-round ratios meets it and at least 4 of 5 rounds are at or under it, as "Paired" above. | A run of N nodes, or, if the sandbox limits (`boat limits`) do not allow N nodes plus the load generators, H5 on as many nodes as they allow plus H2 on one node, from which N follows. |
| H2 | **Flat to a rated capacity per node.** A node's rated capacity is three figures measured together: **connected sessions** (C_conn), **requests per second** (C_rps) and **memory per session** (H3). At C_conn connected sessions, at every offered load step of 10 %, 20 % ... 100 % of C_rps, p50 and p99 stay at most 105 % of single-user, with zero errors and zero shed requests. C_rps is the highest step that passes; C_conn the most sessions at which C_rps still passes. | A step test on one node: open C_conn connections, then raise the offered load in 10 % steps of 60 s each and report every step's p50, p99, errors and shed count. |
| H2a | **Capacity floor.** On the node type the run names, C_conn is at least **50,000** and C_rps at least **5,000 req/s** (50,000 sessions × 0.1 req/s), so 500,000 sessions need at most 10 nodes. | H2's result. A node below the floor fails H2a even if it is flat below its own capacity. |
| H3 | **Memory per session.** (RSS at C_conn idle connected sessions − RSS at zero connections, both after the same warm-up) ÷ C_conn is at most **16 KiB** for a session on HTTP/1.1 keep-alive and at most **40 KiB** for one on HTTP/2 (its own connection with its own stream and header-table state; 40 KiB, not 32 KiB, by Paul's decision of Dec 9, 2026, [#167](https://github.com/pyowell/mokeql/issues/167): about 28 KiB of it is the HTTP/2 library's fixed buffers per connection, and the library is not patched), each measured and reported apart. Kernel socket memory is reported beside it (from `/proc/net/sockstat`) but not counted, since it is not the engine's. Per-session memory does not grow with time: the same figure after the 300 s measured phase exceeds the one before it by at most 10 % of its budget (1.6 KiB on HTTP/1.1, 4 KiB on HTTP/2), and the engine's live heap per idle session does not grow with the requests its connection has served (Paul, Dec 9, 2026, #167: judged against the budget, so the bound does not tighten as the figure falls). | RSS from `/proc/<pid>/smaps_rollup`, sampled after all sessions have sent one request and been idle for at least 5 s. |
| H4 | **Bounded overload.** Above C_rps, at offered loads of 1.5 × and 2 × C_rps for 60 s each: (a) the requests waiting for admission on a node never exceed the queue bound Q, and none waits longer than the wait bound W (both from [ADR 0020](../adr/0020-session-and-cache-model-for-high-concurrency.md)); (b) every request that is not admitted gets an explicit overload response, HTTP `503` with `Retry-After`, never a timeout, a reset connection or a `200` with errors; (c) a `503` is answered in at most 1 ms at p99, server side; (d) admitted requests' p99 is at most single-user p99 + W; (e) goodput (successful responses per second) stays at least 95 % of C_rps; (f) RSS stays within 110 % of RSS at C_rps; (g) within 5 s of the offered load dropping back to 50 % of C_rps, p99 is back within H2's 105 %. | The step test continued past 100 %: the result reports, per step, queue depth (maximum), wait (maximum and p99), shed count, `503` latency, goodput, RSS and the recovery time. |
| H5 | **Horizontal scaling.** The fleet adds nodes, not per-node state: with 2 nodes behind one round-robin balancer, C_rps of the pair is at least 1.9 × one node's, and H1 holds at that load. No request depends on which node served a session before. | The same step test on 2 nodes (more where the limits allow), with sessions spread round robin per request, not per session. |
| H6 | **Connections above capacity.** A node accepts new connections up to a connection bound (ADR 0020); past it, a new connection's first request gets the same `503` as H4 and the connection is closed, while the sessions already connected keep H2's latency. | The step test opens 10 % more connections than the bound; the sessions refused keep sending at their rate, each request on a new connection, so the node turns connections away throughout the steps. It reports how each was answered, and the connected sessions' p99 against the same node at the bound with no extra sessions, paired within rounds. Beside the connected sessions' p99, the report gives the load generator's send lag, the engine's root span less the connector round trip, and the connector round trip, each paired the same way. A step whose send lag rose past 105 % of the run at the bound's is **not measured**: the load generator, not the node, fell behind. A step is backend-bound only when the connector's p99 rose and the send lag did not. |

**Backend-bound runs.** The targets are about the engine. If, in a run, the connector round trip (`send_request` + `read_response_body`, from the stage spans) rises above 105 % of its single-user p99, the run is reported as backend-bound, neither pass nor fail, and is repeated with more connector or database capacity. The result records the connector and database resources used.

**What these targets leave out.** TLS termination and the load balancer's own latency (the test runs plain HTTP, as every benchmark here does). Webhook authentication, which adds a network round trip per request. The phase 5 result cache. The workload creates no working sets. Their separate budget follows. Open, decided later and not settled here: the per-session plan cache's switch and bounds ([#86](https://github.com/pyowell/mokeql/issues/86)), whether request coalescing stays on at high concurrency ([#120](https://github.com/pyowell/mokeql/pull/120), [ADR 0018](../adr/0018-request-coalescing-at-the-connector-client.md)), and which MCP protocol era `/mcp` serves ([#94](https://github.com/pyowell/mokeql/issues/94)); the fleet workload measures whatever is on `main` and reports each one's hit or joined share.

### Working-set budget

At 500,000 connected sessions, MCP protocol state remains zero bytes per
session ([ADR 0020](../adr/0020-session-and-cache-model-for-high-concurrency.md)).
Opening a connection or issuing an ordinary query allocates no working-set
state. H3 stays at 16 KiB per idle HTTP/1.1 session and 40 KiB per idle
HTTP/2 session. Keep H1–H6 and the reference workload unchanged.

Budget [explicit working sets](10-mcp-frontend.md#working-sets-phase-6)
separately. At rated load, peak non-set memory plus the node cap and
measured safety margin must fit the node memory envelope. Charge the cap
for all resident costs, including in-flight reservations, page buffers,
temp-table leases and delayed reclamation. Enforce row and byte limits
per set and aggregate count, row and byte limits per principal across
stores. Refuse new sets over a limit. Never evict a live set.

Limits and the memory-to-temp-table threshold are **TBD by measurement**.
Repeat the single-node checks with the cap occupied, reporting incremental
RSS, headroom and non-user latency alongside the no-set control. Keep
deliberate quota probes separate from H2's zero-error workload. Label
any projection to 500,000 sessions as an extrapolation ([ADR 0029](../adr/0029-mcp-working-sets.md#size-measurement-plan)).
