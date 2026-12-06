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

Reference query: one model, 50 rows, one same-connector relationship, cache miss, engine and connector on the same host.

| Stage | Budget p50 / p99 | Span |
|---|---|---|
| Auth (JWT) | 10 µs / 50 µs | `authentication_middleware` |
| Parse | 10 µs / 30 µs; 0 for persisted queries | parse (new) |
| Normalize and validate | 20 µs / 80 µs; 0 on cache hit | normalize (new) |
| IR and plan | 30 µs / 120 µs; 5 µs on plan-cache hit | `plan` |
| NDC request build | 10 µs / 40 µs | new |
| Connector round trip, minus DB | 300 µs / 1 ms over HTTP; near 0 in-process | `execute_query_field_plan` |
| Decode connector response | 20 µs / 100 µs | new |
| Remote joins | slowest branch, not the sum | `execute_remote_join_query` |
| Assemble and serialize | 20 µs / 80 µs | new |
| MCP layer (MCP only) | 50 µs / 250 µs | mcp (new) |
| Engine overhead, total | ≤ 200 µs / ≤ 1 ms | root minus connector |

### Other system targets

| Metric | Proposed target | Measured with |
|---|---|---|
| End-to-end tools/call vs the same query on `/graphql` | p50 and p99 no slower than GraphQL | oha, in-process custom connector |
| tools/list server time | p50 ≤ 20 µs, flat as model count grows | criterion and oha |
| tools/list size | ≤ 2 KB per tool on average | catalog snapshot test |
| Catalog build at metadata load (500 models, 10 roles) | ≤ 50 ms and ≤ 10% of metadata resolve time | criterion beside `metadata-resolve/benches` |
| Cold start to first `/mcp` 200 (500 models) | ≤ 500 ms and ≤ 10% over the stock engine | startup harness |
| Metadata hot reload (500 models) | ≤ 1 s with zero failed requests | goose, reload under load |
| Throughput per core, tools/call | at least the GraphQL req/s for the same query | oha, one pinned core |
| Throughput per core, tools/list | ≥ 50,000 req/s | oha, one pinned core |
| Added memory (500 models, 10 roles) | ≤ 50 MB RSS over the stock engine | RSS after warm-up |
| Allocations per tools/call | fewer than the GraphQL path for the same query | dhat |
| Context search, when enabled | p99 ≤ 200 µs | criterion |

> **Proposed, not measured**: None of these numbers has been measured. Phase 0 benchmarks upstream v3 GraphQL on the same metadata and hardware, and the targets get revised against that baseline before any MCP code lands.

MCP should beat GraphQL end to end, because it skips GraphQL parsing and validation and builds the OpenDD query directly.
