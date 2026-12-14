# 03 Request pipeline, stage by stage

Part of [MokeQL spec v0.8](README.md).

## Request pipeline, stage by stage

The upstream v3 GraphQL path as it runs today (`graphql/frontend/src/query.rs`, `execute_query_internal`). Code facts are verified; anything about cost is a hypothesis until phase 0 measures it.

### 1. Receive and authenticate

| Property | Value |
|---|---|
| Today | axum route with tracing, `authentication_middleware`, `resolve_session` and `plugins_middleware` layers (`engine/src/routes.rs`). Pre-parse and pre-route plugins are HTTP callouts. |
| Likely cost | Hypothesis: webhook auth and any plugin add a full HTTP round trip per request and dominate small queries. JWT is CPU only. |
| Optimize | Prefer JWT. Keep plugins off the hot path. Cache JWKS (whether upstream already does is unverified). Webhook result caching only with a short TTL keyed by token hash. |

**Phase 6** ([ADR 0031](../adr/0031-mandatory-entitlement-stage.md#where-the-stage-runs)). Validate credentials → identity → mandatory entitlement stage → Session → plan. Run immediately after validation, including verified-token cache hits, before any result lookup. Webhook and OAuth enter the same stage. Tokenless noAuth and stdio enter the same stage on each request. A dedicated configured identity for noAuth remains [proposed](../adr/0031-mandatory-entitlement-stage.md#where-the-stage-runs). Stdio has no verified principal and fails closed with a provider. Without a provider the only cost is a branch. [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898) limited working sets to HTTP `/mcp` and left a future stdio identity to a separate ticket.

### 2. Parse

| Property | Value |
|---|---|
| Today | `steps::parse_query` (`graphql/frontend/src/steps.rs` line 14) parses the full query text on every request; there is no parse cache. |
| Likely cost | Hypothesis: small for short queries, grows with document size. |
| Optimize | Persisted queries (id to prebuilt document); a parse cache keyed by query-text hash. |

> **Paul's decision (Dec 5, 2026, [#27](https://github.com/pyowell/mokeql/issues/27)):** persisted queries are optional and used for speed. They are not a required allowlist: clients may always send full query text.

### 3. Normalize and validate

| Property | Value |
|---|---|
| Today | `steps::normalize_request(schema, session, query, raw_request, ...)` (line 37) validates against the role's schema and takes the raw request, variables included. |
| Likely cost | Hypothesis: the heaviest pure-CPU front-end step, because it walks the whole document against the schema. |
| Optimize | Cache the normalized document by query hash, role and variables shape. That needs variable binding split out of normalization; effort unverified. |

### 4. IR and planning

| Property | Value |
|---|---|
| Today | `steps::build_ir` (line 92) builds a permission-aware IR; `steps::build_request_plan` (line 119) calls `graphql_ir::generate_request_plan` and clones the session into a new `Arc` per request. JSON:API skips the GraphQL IR and uses `plan::plan_query_request`, which only keeps a request-scoped `ConditionCache`. |
| Likely cost | Hypothesis: lots of small allocations; permission predicates rebuilt on every request. |
| Optimize | Plan cache keyed on normalized-query hash, role, session-variable shape and variables shape, with a plan template whose holes are filled per request. Avoid the session clone. Arena allocation for IR (hypothesis). |

### 5. Build the NDC request

| Property | Value |
|---|---|
| Today | `make_ndc_query_request` (`execute/src/execute/ndc_request.rs`) builds an `ndc_models` request that is serialized to JSON for HTTP. |
| Likely cost | Hypothesis: small, except for large foreach variable sets. |
| Optimize | Push filters, sorts, aggregates and same-connector relationships into one NDC query wherever the connector's capabilities allow (upstream appears to do this per capability; unverified). Cache serialized request templates with the plan. |

### 6. Execute against connectors

| Property | Value |
|---|---|
| Today | HTTP through the shared pooled `reqwest::Client` (`engine/src/state.rs` line 63). The body is fully buffered, then decoded with `response.json()` or `serde_json::from_slice` (`execute/src/ndc/client.rs`, around lines 740–775). Root fields run concurrently on one task with `join_all` (`graphql/frontend/src/execute.rs` lines 34–35). |
| Likely cost | Hypothesis: the connector round trip and the database are the largest share for most queries; JSON decode grows with rows. |
| Optimize | Tune HTTP/2 and keep-alive. Co-locate Rust connectors in-process behind a connector trait to skip HTTP and one JSON encode/decode pair (no upstream support; feasibility for ndc-postgres as a library unverified). Spawn CPU-heavy decodes across cores. |

> **Paul's decision (Dec 5, 2026, [#36](https://github.com/pyowell/mokeql/issues/36)):** connectors are modelled the same way as on the GraphQL side: the same NDC connector deployment model (connectors run as their own services, reached over NDC) and the same databases v3 GraphQL supports through NDC connectors. MCP adds no connector model of its own. Whether the in-process spike above is still worth doing is judged in phase 3 against this.

### 7. Remote joins across connectors

| Property | Value |
|---|---|
| Today | `execute_join_locations` (`execute/src/execute/remote_joins.rs` line 91) batches every left-side key into one right-side request with foreach variables, which is good. Sibling join nodes, though, run one after another in a `for` loop with `.await` (line 120), and nested ones recurse. |
| Likely cost | Verified sequential: a query with three independent remote relationships waits for the sum of three round trips, not the slowest. |
| Optimize | Run independent sibling joins concurrently; chunk huge foreach batches and send the chunks in parallel. Likely the cheapest big win for multi-source queries. |

### 8. Assemble the response

| Property | Value |
|---|---|
| Today | `graphql/frontend/src/process_response.rs` turns NDC rows into `IndexMap<Alias, serde_json::Value>` per row, with `serde_json::from_value` round trips for nested relationship results (lines 184, 209). |
| Likely cost | Hypothesis: allocation-heavy and proportional to rows × fields. |
| Optimize | Write straight from `RowSet` to the output; no intermediate `Value` tree. |

### 9. Serialize and send

| Property | Value |
|---|---|
| Today | `GraphQLResponse` goes out as `axum::Json` (`graphql/lang-graphql/src/http.rs` line 204). Data passes through three forms: connector bytes, `ndc_models::RowSet`, a `serde_json::Value` tree, and back to bytes. |
| Likely cost | Hypothesis: a visible share of engine overhead on large results. |
| Optimize | One-pass serializer from `RowSet` to bytes; `RawValue` passthrough for fields that need no renaming or joining; a streamed chunked body for large results; sonic-rs or simd-json only where benchmarks show a gain; compression only above a size threshold. |
