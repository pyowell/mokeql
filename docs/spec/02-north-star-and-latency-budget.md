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
| tools/list size | ≤ 2 KB per tool on average | not a latency | Catalog snapshot test on the chinook metadata and the synthetic presets |
| Catalog build at metadata load (500 models, 10 roles) | ≤ 50 ms, and no longer than `engine::build_state` on the same preset | `build_state` 41 to 66 ms heavy, 32 ms light; resolve 1.67 to 2.0 s heavy, 454 ms light | criterion in `crates/mcp/benches` beside `synthetic-supergraph`'s `metadata_resolve`, on `supergraph-500m-10r.json` and `supergraph-500m-10r-light.json` (not built) |
| Cold start to first `/mcp` 200 (500 models) | ≤ 10 % over the stock engine's cold start to its first `/graphql` 200 on the same preset (1 and 10 roles, heavy and light) | Stock: 43 ms with 1 role; 516 ms light and about 1.9 s heavy with 10 roles | Cold-start harness starting both binaries on the same preset (not built) |
| Metadata hot reload (500 models, 10 roles) | ≤ 1 s on the light preset, ≤ 10 % over the stock build on the heavy one; zero failed requests on both | Reload not measured; stand-in: the stock engine's cold build of the preset, about 0.52 s light, about 1.9 s heavy | Reload under load (spec 14): `engine_serves`'s role-filtered query sent by the latency harness through a reload, on those presets (not built) |
| Added memory (500 models, 10 roles) | ≤ 50 MB RSS over the stock engine; unmeasured | none | RSS after the same warm-up of both engines (`engine_serves`'s role-filtered query on the heavy and light presets; not built) |
| Allocations per tools/call | fewer than the GraphQL path for the same query; unmeasured | none | dhat on the reference query's MCP and GraphQL twins (not built) |
| Context search, when enabled | p99 ≤ 200 µs; unmeasured | none | criterion; its workload is defined with the feature (phase 7), none yet |

> **Revised against the baseline** ([ADR 0017](../adr/0017-revised-latency-budgets.md), proposed; Paul can overrule it): budgets and targets with a baseline number are set from it; rows marked unmeasured keep their earlier proposal until their benchmark exists. The proposal these tables replaced is kept in the ADR.

MCP should beat GraphQL end to end, because it skips GraphQL parsing and validation and builds the OpenDD query directly.
