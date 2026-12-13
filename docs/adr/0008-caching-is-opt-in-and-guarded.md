---
status: accepted
---

# Result caching is opt-in per model and guarded; only caches of metadata and query text are always on

Caches that are pure functions of metadata and query text (parsed queries, normalized queries, plan templates, per-role schemas and MCP tool lists) are always on, keyed by metadata version, and cannot go stale. Caching data is a leak and staleness risk, so result caching is off unless a model has a `CachePolicy`, and a client's `@cached` directive works only within that policy's limits. The guards are part of the decision: role and every session variable are always in the key (blake3), errors and partial results are never cached, `Cache-Control` is `private`, a kill switch (`MOKEQL_CACHE=off`, per-model off by reload) bypasses everything, leak tests prove two sessions never share an entry, and a cache only stays if benchmarks show its lookup beats the query. Request coalescing (singleflight) is on by default because it only joins queries already in flight. The store starts in-process (moka); a shared Redis-compatible tier is optional and later. The built-in cache is the default, while upstream's plugin hooks keep working so the stock caching plugin can still be used.

Paul's rule (Dec 5, 2026, [#35](https://github.com/pyowell/mokeql/issues/35)): mirror what the GraphQL side of the v3 engine does for caching, and where there is nothing to copy, make it configurable per model. v3 GraphQL has no engine-side response, query or plan cache, no cache headers and no cache settings in metadata; caching there is done by plugins through the pre-parse, pre-response and pre-NDC-request hooks (the ticket has the file paths). So the hooks stay as they are, and result caching, and with it how stale each model's data may be, is configured per model by its CachePolicy, never by one global rule.

Decided Nov 9, 2026 (spec v0.3 and v0.4); the per-model rule by Paul on Dec 5, 2026. Spec: [05 Caching](../spec/05-caching.md).

## Consequences

- Which models are cached, and how stale each may be, is set per model by whoever writes the metadata; MokeQL ships no default policy.

## Notes as built

- [As built: replaying MCP agent sessions to assess result caching (#235)](0008/as-built/235-cache-justification.md)
- [As built: MCP result cache (#236)](0008/as-built/236-mcp-result-cache.md)
- [As built: GraphQL result cache (#237)](0008/as-built/237-graphql-result-cache.md)
