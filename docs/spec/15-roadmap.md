# 15 Roadmap

Part of [MokeQL spec v0.8](README.md).

## Roadmap

| Phase | Scope | Done when |
|---|---|---|
| 0. Strip and measure | Subtree split, Rust-only CI, client-side end-to-end harness, missing spans, `Server-Timing`, upstream GraphQL baseline | Per-stage breakdown published; budgets revised against it |
| 1. Biggest likely wins | Parallel sibling remote joins, one-pass serialization from `RowSet`, tier 1 parse and plan caches, persisted queries, request coalescing | Each change shows a measured p50 and p99 drop |
| 2. Fast read-only MCP | Our own `/mcp` layer, prebuilt per-role tools/list, query/get/aggregate tools, compact mode as the large-graph default, context resources, structured output, mcpfs compatibility test | tools/call no slower than GraphQL end to end |
| 3. Connector path | HTTP/2 and pool tuning, spike on in-process Rust connectors, chunked parallel fan-out | Connector overhead minus DB measured and reduced |
| 4. Metadata, commands, hardening | McpConfig, AgentContext, Glossary; commands, `mcp-stdio`, `ArcSwap` reload; OAuth, guardrails, async audit | No regression against phase 1 to 3 numbers |
| 5. Opt-in result caching | CachePolicy, moka, stale-while-revalidate, kill switch, hit-ratio metrics | Hit-path latency and leak tests pass |
| 6. Advanced workflows | [Revised map](https://github.com/pyowell/mokeql/issues/1), [MCP working sets](../adr/0029-mcp-working-sets.md), [selective MCP write procedures](../adr/0030-selective-mcp-writes.md) and [mandatory entitlements](../adr/0031-mandatory-entitlement-stage.md) | Verify private paging on the owner node, immediate revocation and measured limits without eviction. Writes default off. Verify role isolation, mandatory previews, destructive confirmation, durable audit and local invalidation on both frontends. Verify entitlement refresh and isolation on every auth path. Keep cache hits within the 3% `iai_tier1` instruction gate. |
| 7. Later, each benchmark-gated | CDC invalidation, offline AI analysis and learned cost model, connector-bytes passthrough, shared L2 cache, context search, AgentPrompt | Lands only with numbers showing it keeps the budgets |

Paul's decisions of Dec 5, 2026 that bear on the phases ([16](16-open-questions.md)):

- **Phase 0:** the benchmark workload is Postgres with a small sample schema. The one-time Hasura metadata converter is in scope and is built with the phase A renames.
- **Phase 1:** persisted queries are optional and used for speed, not a required allowlist.
- **Phase 2:** MCP v1 is read-only (no procedures or mutations), for Paul's own agents and IDE first.
- **Phase 3:** connectors follow the GraphQL side's NDC deployment model and databases; the in-process spike is judged against that.
- **Phase 4:** OAuth matters once outside agents connect over the internet, which comes after the first, local users.
- **Phase 5:** v3 GraphQL has no engine-side result cache to mirror, so result caching and staleness are configured per model by CachePolicy.
- **Working sets** are approved in memory and as temp tables ([ADR 0029](../adr/0029-mcp-working-sets.md)).
