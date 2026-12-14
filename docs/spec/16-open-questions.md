# 16 Open questions for Paul

Part of [MokeQL spec v0.8](README.md).

## Open questions for Paul

Paul answered these on Dec 5 and Dec 12, 2026. Each question is kept as v0.7 asked it, with the answer and its ticket below it. Only the NOTICE copyright holder remains open from that round.

For Phase 6, [ADR 0031 lists the entitlement defaults for Paul to confirm](../adr/0031-mandatory-entitlement-stage.md#for-paul-to-confirm), including failure behavior, freshness, sources, limits, the cache exception, token changes and UI scope.

1. Which domain does MokeQL own for the JWT claims namespace and JSON Schema `$id` URLs? Both are user-visible and costly to change later.
   **Resolved (Dec 12, 2026)**. Paul chose `mokeql.com` for `claims.jwt.mokeql.com` and `https://mokeql.com/jsonschemas/metadata/` ([#33](https://github.com/pyowell/mokeql/issues/33)).
2. Should MokeQL ship a one-time Rust `mokeql migrate` command that rewrites `x-hasura-*` session variables and claim settings in existing metadata, or is migrating from Hasura not a use case?
   **Resolved (Dec 5, 2026):** yes. A one-time converter (`mokeql migrate` or similar) rewrites `x-hasura-*` session variables, claim settings and the other Hasura names in existing metadata ([#34](https://github.com/pyowell/mokeql/issues/34); [ADR 0011](../adr/0011-one-time-hasura-metadata-converter.md); [08](08-rebranding.md)).
3. How stale can each kind of data be (none, seconds, minutes)? This decides which models get a CachePolicy and whether event-driven invalidation is needed early.
   **Resolved (Dec 5, 2026):** mirror what the GraphQL side of the v3 engine does; where there is nothing to copy, make it configurable per model. v3 GraphQL has no engine-side result cache and no cache settings, only plugin hooks, so result caching and staleness are set per model by CachePolicy, and the plugin hooks stay as they are ([#35](https://github.com/pyowell/mokeql/issues/35); [05](05-caching.md); [ADR 0008](../adr/0008-caching-is-opt-in-and-guarded.md)).
4. Where will connectors run relative to the engine (same host, same process, other region), and which databases besides Postgres? This decides whether in-process connectors are worth the effort.
   **Resolved (Dec 5, 2026):** the same way as on the GraphQL side: the same NDC connector deployment model and the same databases v3 GraphQL supports ([#36](https://github.com/pyowell/mokeql/issues/36); [03](03-request-pipeline.md), stage 6).
5. What is the benchmark workload: which connector and database (ndc-postgres on Chinook as a stand-in?), how many models and roles, and what hardware?
   **Resolved (Dec 5, 2026):** Postgres with a small sample schema ([#37](https://github.com/pyowell/mokeql/issues/37); [14](14-benchmarking-plan.md)).
6. Resolved (Dec 5, 2026): new repo or replace the default branch? A new standalone, non-fork `pyowell/mokeql`; the old fork becomes `pyowell/mokeql-hasura-fork` (see Open-source repository).
7. Who connects first: your own agents and IDE (stdio plus a fixed role is fine) or third-party agents over the internet (OAuth needed early)?
   **Resolved (Dec 5, 2026):** Paul's own agents and IDE first, local and trusted. Outside agents over the internet, and OAuth with them, come later ([#38](https://github.com/pyowell/mokeql/issues/38); [10](10-mcp-frontend.md), "Auth and roles").
8. Read-only MVP, or do Commands and mutations need to be in v1?
   **Resolved (Dec 5, 2026):** MCP v1 is read-only ([#39](https://github.com/pyowell/mokeql/issues/39); [ADR 0006](../adr/0006-mcp-frontend-inside-the-engine.md)).
9. What does 'context' cover for you beyond descriptions: business rules, examples, glossary, guardrails, or outside docs?
   **Resolved (Dec 5, 2026):** business rules, glossary, guardrails, outside docs, and relationships and column definitions. Not example queries ([#40](https://github.com/pyowell/mokeql/issues/40); [11](11-metadata-kinds.md)).
10. Should MokeQL metadata stay loadable by a stock Hasura v3 engine, or is diverging acceptable?
    **Resolved (Dec 5, 2026):** diverging is fine ([#41](https://github.com/pyowell/mokeql/issues/41); [ADR 0010](../adr/0010-metadata-may-diverge-from-stock-v3.md)).

## Answered on the map, beyond the spec's list

- **Persisted queries** ([#27](https://github.com/pyowell/mokeql/issues/27), Dec 5, 2026): optional, used for speed; not a required allowlist ([03](03-request-pipeline.md), stage 2).
- **Working sets** ([storage](https://github.com/pyowell/mokeql/issues/42), Dec 5, 2026). Paul [settled lifetime, quotas, readers, paging and store choice](https://github.com/pyowell/mokeql/issues/239#issuecomment-7687162271) on Dec 13 and [transport, owner lifetime and routing](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898) on Dec 14, 2026. See [spec 10](10-mcp-frontend.md#working-sets-phase-6) and [ADR 0029](../adr/0029-mcp-working-sets.md). Limit values await measurement.
- **NOTICE copyright holder** ([#43](https://github.com/pyowell/mokeql/issues/43)): **still open**, waiting on Paul. Upstream names no copyright holder for the v3 engine; the ticket has what each upstream licence file says and a recommendation. NOTICE is unchanged until Paul decides.
