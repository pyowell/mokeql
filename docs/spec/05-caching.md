# 05 Caching

Part of [MokeQL spec v0.8](README.md).

## Caching strategy

[Working sets](../adr/0029-mcp-working-sets.md) bypass result caching on create (including the source query), read and drop. Cache TTLs, tag invalidation and the cache kill switch do not govern these explicit snapshots.

Upstream v3 has no query, plan or response cache (searched all crates). The only caches are a per-request `ConditionCache` for permission checks (`auth/authorization-rules/src/cache.rs`, held in `PlanState`, `plan/src/types.rs` line 304) and a build-time `ScalarTypeInfoCache` (`metadata-resolve/src/stages/object_types/mod.rs` lines 38–48). Webhook auth does not cache; the `Cache-Control` in `hasura-authn-webhook/src/webhook.rs` line 601 is only a list of headers to ignore. moka is not in the workspace.

> **Paul's decision (Dec 5, 2026, [#35](https://github.com/pyowell/mokeql/issues/35)):** mirror what the GraphQL side of the v3 engine does for caching; where there is nothing to copy, make it configurable per model. What v3 GraphQL does today (checked in this repository on Dec 5, 2026):
>
> - No response, query or plan cache in the engine, no cache headers on responses, and no per-model or per-query cache setting in metadata (`crates/open-dds/src` has none).
> - The only in-engine caches hold no data: `ConditionCache` (`crates/auth/authorization-rules/src/cache.rs:7`) and `CachedScalarTypeInfo` (`crates/metadata-resolve/src/stages/object_types/mod.rs:41`).
> - Caching is done outside the engine through plugin hooks: a pre-parse plugin can answer a request itself (`PreParsePluginResponse::Return`, `crates/plugins/pre-parse-plugin/src/execute.rs:142`), a pre-response plugin sees every response, asynchronously by default (`crates/open-dds/src/plugins.rs:202-203`), and a pre-NDC-request plugin can return an NDC response (`crates/plugins/pre-ndc-request-plugin/src/execute.rs:81`). Hasura's engine-plugin-caching is built on these (below).
>
> **The rule:** there is no engine-side caching to mirror, so result caching is configurable per model: off unless the model's CachePolicy turns it on, and how stale a model's data may be is that policy's TTL rather than one global rule. The plugin hooks, which are what GraphQL has, stay as they are. The tier 1 caches below are not data caches and are unaffected.

| Tier | Cache | Key | Staleness |
|---|---|---|---|
| 1. Always on | Parsed query | Query-text hash | None: a pure function of the query |
| 1. Always on | Normalized query | Query hash, role, variables shape, metadata version | None |
| 1. Always on | Plan template | Normalized hash, role, session-variable shape, variables shape, metadata version | None: values are filled in per request |
| 1. Always on | Per-role schemas and MCP tool lists | Role, metadata version | None: built with metadata |
| 2. Opt-in per model | Results, with stale-while-revalidate | Role, session variables, normalized hash, variable values, forwarded headers, metadata version | Bounded by TTL |
| 2. On by default | Request coalescing (singleflight) | Same key as results | None: only joins queries already in flight |
| 3. Later | Event-driven invalidation | Model tags from Postgres logical replication or connector change events | Seconds, with TTL as backstop |

Tier 1 caches functions of metadata and query text, never data, so they cannot go stale. A new metadata version starts empty caches, swapped in with `ArcSwap`. One trap: if a plan bakes in a session-variable value instead of keeping a hole for it, its key must include that value. A property test checks that two sessions with different variables never share an entry.

```yaml
kind: CachePolicy            # MokeQL kind; no policy means no result caching
version: v1
definition:
  target: { model: Products }
  ttl: 30s
  ttlJitter: 10%
  staleWhileRevalidate: 60s
  keyBy:
    role: true                # always on; cannot be disabled
    sessionVariables: all     # default; an explicit list is checked against permissions
  coalesce: true              # singleflight identical in-flight queries
  maxEntryBytes: 1MB
  store: local                # local (moka) | layered (local + shared)
  mode: onDirective           # onDirective (client must send @cached) | always
  directive:
    allowed: true             # false: @cached is ignored for this model
    maxTtl: 300s              # directive ttl is clamped to this
    refreshRoles: [admin]     # who may send refresh: true
```

### In-process or shared

|  | In-process: moka 0.12.16 | Shared: Redis-compatible (fred 10.1.0 or redis 1.8.1) |
|---|---|---|
| Hit latency | Around a microsecond (hypothesis) | A network round trip, about 0.1–1 ms (hypothesis) |
| Memory | Bounded per node by a byte weigher; copied on every replica | One copy, central |
| Across replicas | Each node has its own TTL view | Shared view |
| Stampede | Per-key loader coalescing (`get_with`, check during the spike) | Needs a distributed lock, or per-node coalescing only |
| Outage | None | Must fall back to a miss with a 2 ms timeout and a circuit breaker |

Recommendation: tier 1 is always in-process. Tier 2 starts in-process; add a shared L2 behind it only for large fleets where the hit-rate gain beats the extra hop.

### The @cached directive

A per-operation client opt-in, borrowed from v2. Hasura's v2 docs (https://hasura.io/docs/2.0/caching/caching-config/) define `ttl` (seconds, default 60, Cloud maximum 300), `refresh` (must be a literal boolean), the response headers `Cache-Control: max-age`, `X-Hasura-Query-Cache-Key` and `X-Hasura-Query-Family-Cache-Key`, and clear endpoints `POST /pro/cache/clear` with `?key=` or `?family=`. In v2 this was Cloud and Enterprise only (https://hasura.io/docs/2.0/caching/enterprise-caching/). MokeQL builds it into the engine, in Rust.

```graphql
# Client opt-in, per operation (borrowed from v2's @cached)
query TopProducts($cat: String!) @cached(ttl: 30) {
  products(where: { category: { _eq: $cat } }, limit: 20) {
    id name price
  }
}

# Force a refresh (literal boolean only; allowed roles only)
query TopProducts($cat: String!) @cached(refresh: true) { ... }
```

| Case | Result |
|---|---|
| Model has no CachePolicy, or `directive.allowed: false` | Directive ignored; query runs; `x-mokeql-cache: bypass;reason=no-policy` |
| Query touches several models | Cached only if every model allows it; TTL is the lowest `maxTtl` |
| `ttl` above `maxTtl` | Clamped; the headers report the TTL actually used |
| No `ttl` argument | The policy's `ttl` |
| Policy `mode: always`, no directive | Cached with the policy TTL; the directive can only lower it |
| `refresh: true` | Skip the read, run, write; only for `refreshRoles`, otherwise a normal read |
| Mutation or subscription | Validation error |
| Response contains errors | Never written |
| Kill switch on | Everything bypasses, whatever the directive says |

- Key: blake3 of metadata version, normalized-operation hash, operation name, canonical variables (sorted keys), role, every session variable, and the forwarded headers the policy names. Role and session variables cannot be turned off. blake3 because a hash collision would be a data leak; crate version still to pin.
- Family key: the same hash without variable values, for v2-style clears.
- Headers: `Cache-Control: private, max-age=N` (private so shared proxies never store per-user data), `Age`, `x-mokeql-cache`, both key hashes, and the stage durations in `Server-Timing`. MokeQL sends only `x-mokeql-*` names; there is no `X-Hasura-*` compatibility mode (decided Nov 9).
- Clear endpoint: `POST /v1/cache/clear` by key, family, model tag, or all. It needs an admin JWT through the existing auth, or a `MOKEQL_ADMIN_SECRET` header compared in constant time (`subtle` crate). Each clear is audited and returns the number of entries removed, and fans out to the shared tier in layered mode.
- In-process, no HTTP hop: after auth and after any pre-parse plugins (so allow lists still apply), a fast L0 lookup uses the raw query-text hash plus role, session and variables, before parsing. A hit returns the stored `Bytes` body with no parse and no serialization. On a miss, the normal path runs and the serialized `Bytes` go into moka (a reference-counted clone, no copy). moka's loader handles singleflight (async `try_get_with`; behavior under load unverified). Clearing by model needs a tag index or `invalidate_entries_if` (cost unverified).
- Parsing `@cached` needs the directive declared in the GraphQL schema and read in normalization (`graphql/schema`, `graphql/frontend/src/steps.rs`). These are upstream files, so they go on the patch list; how lang-graphql handles custom operation directives is unverified.
- MCP: each tool uses its model's CachePolicy by default. With `McpConfig.cache.exposeArg: true`, tools gain an optional `cache: { ttl, refresh }` argument (off by default to save tokens). Cache status and age go in the result's `_meta`, and the HTTP headers match `/graphql`.

```text
HTTP/1.1 200 OK
content-type: application/json
cache-control: private, max-age=30
age: 12
x-mokeql-cache: hit                      # hit | miss | stale | refresh | bypass;reason=...
x-mokeql-query-cache-key: 9f1c...e2      # blake3 of the full key
x-mokeql-query-family-cache-key: 4a77...0b  # same, without variable values
server-timing: cache;desc=hit;dur=0.004, engine;dur=0.021

POST /v1/cache/clear?family=4a77...0b    # or ?key= / ?model=Products / no param = all
x-mokeql-admin-secret: ...               # or a JWT whose role is admin
```

### Phase 6 entitlements

Resolve [entitlements](../adr/0031-mandatory-entitlement-stage.md#cache-and-permission-changes) before serving cached data. With a provider, isolate results and any future plans by verified principal as well as role, every typed session variable, forwarded headers and metadata version. This includes the resolved values automatically. Changed values after refresh force a miss. No cross-user reuse means fewer hits. Reload invalidates the per-user entitlement cache. Result caching stays opt-in and its kill switch never bypasses authorization.

### Local write invalidation

For mutations through either frontend, including [Phase 6 write procedures](../adr/0030-selective-mcp-writes.md#local-cache-invalidation),
drop every touched model's tags locally across `/mcp` and `/graphql`
before acknowledging success. Tag a cached result with every qualified
model it depends on, including local and remote relationships, nested joins
and permission predicates. Invalidate intersecting results for all roles,
including changes through triggers or cascades. Never infer effects from
the returned selection alone.

Keep the shared write epoch as a conservative fallback. Prevent a late fill
or an older connector flight from serving a post-write read, including
across reloads. On unknown effects clear all local results. On uncertain
commit also bypass reuse until reconciled and invalidate again. A dry run
or known rollback needs no eviction. Other nodes and external writes rely
on TTL. Never cache or coalesce previews or executions.

[ADR 0008](../adr/0008-caching-is-opt-in-and-guarded.md) still applies.
Only opted-in models qualify. Key on role, every session variable and all
forwarded headers. Never cache errors or partial results. Preserve
`Cache-Control: private`, `MOKEQL_CACHE=off` and per-model removal on reload.

### Why caching becomes a nightmare, and the guard for each

| Failure mode | Guard |
|---|---|
| Data leaks across users or roles | Always key on role and all session variables. Explicit lists only assert dependencies at metadata build. Require cross-session leak tests. |
| Stale data after writes | Opt-in per model with short TTLs; mutations through MokeQL drop that model's tags locally; CDC later |
| Stale caches after a metadata change | Metadata version in every key; reload swaps in empty caches |
| Stampede on expiry | Singleflight, stale-while-revalidate, TTL jitter |
| Unbounded memory | Byte weigher, max entry size, per-model quotas |
| Caching errors or partial results | Never cached |
| Results depend on forwarded headers | Headers in the key, or caching refused at metadata build |
| Cache lookup slower than the query | Skip tiny or cheap results; benchmark gates |
| Hard to tell if the cache is at fault | Hit, miss, stale and coalesced counts and hit ratio per model and role; a span attribute; a debug-only `X-MokeQL-Cache` header |
| Need to turn it off now | Kill switch: `MOKEQL_CACHE=off` globally, per-model off by metadata reload, and `Cache-Control: no-cache` honored for admin only |
| Shared cache outage | Short timeouts, fall back to a miss, circuit breaker |

## Hasura's caching plugin, and what we take

| Property | Value |
|---|---|
| Repo | github.com/hasura/engine-plugin-caching, read at commit 1fff2f6 (Oct 2, 2025, 9:09 PM PT) |
| Docs | https://hasura.io/docs/3.0/plugins/caching/ |
| Stack | Node.js: express 4, graphql 16, joi, redis 4, serverless-http, OpenTelemetry |
| Endpoints | `POST /pre-parse`, `POST /pre-response`, `GET /health`; port 8787 |
| License | Apache-2.0 (`LICENSE`); an MIT `LICENSE-community` file is also present, scope unclear |

```mermaid
sequenceDiagram
  participant c as Client
  participant e as v3 engine
  participant p as Plugin (Node)
  participant r as Redis
  participant n as Connector
  c->>e: POST /graphql
  e->>p: pre-parse: rawRequest (+ session if configured)
  Note over p: Plugin parses the query and checks it against queries_to_cache
  p->>r: GET key
  r-->>p: value or nil
  p-->>e: hit: 200 + body / miss: 204
  e->>n: NDC query (miss only)
  n-->>e: rows
  e->>p: pre-response: request + response
  p->>r: GET key, then SET key EX ttl
  e-->>c: response
```

The engine returns a hit through `PreParsePluginResponse::Return` (`v3/crates/plugins/pre-parse-plugin/src/execute.rs` line 142). Pre-response hooks can run asynchronously in a spawned task (`open-dds/src/plugins.rs` lines 232–238, `pre-response-plugin/src/execute/asynchronous.rs`), so the write doesn't have to block the reply.

### How it works

| Aspect | What the code does (verified) |
|---|---|
| Config | A JS module, `src/config.js`: `headers['hasura-m-auth']` shared secret (a default value is committed), `cache_key { rawRequest { query, operationName, variables }, session, headers[] }`, `queries_to_cache [{ query, time_to_live }]`, `redis_url`, `otel_endpoint`, `otel_headers`. Changing it means a rebuild |
| What gets cached | Only queries whose parsed AST, with locations stripped, exactly matches an entry in `queries_to_cache`. Operation name, aliases and field order all count |
| Cache key | `JSON.stringify` of `{ rawRequest: { query: AST, ...rest }, operationName?, session?, headers? }`. The whole string is the Redis key, with no hashing (`src/request.js`) |
| Key quirks | With `query: true`, every other rawRequest field, variables included, is copied in, so `variables: false` has no effect. Variable key order changes the key (a miss, not a leak). The query is parsed twice per hook |
| TTL | `time_to_live` per listed query, applied as Redis `SET ... EX`. So the code has per-query TTLs, yet #10630 is still open; it may be stale (unverified) |
| Headers | Reads `hasura-m-auth`, compared with `!=` (not constant-time). Headers listed in `cache_key.headers` are lowercased into the key; a missing one throws a 500. It sets no cache headers on the client response |
| Write path | Pre-response does a GET, then a SET without NX; concurrent misses each write |

### Limitations

- Every request pays a pre-parse HTTP hop and a JS parse, even queries that aren't cacheable, plus a Redis round trip on listed ones. Every response pays a pre-response hop unless it runs async.
- The session is only in the key if the hook config asks the engine to send it. `session` is optional in the hook schema (`open-dds/src/plugins.rs` line 132), and the plugin's README and `tests/engine-metadata.json` configure only headers and rawRequest. If the engine then sends no session, every user shares entries for a listed query (inference; check the engine payload).
- The only invalidation is TTL. No clear endpoint and no stampede protection.
- The pre-response Joi schema allows only `response.data`; Joi rejects unknown keys by default, so responses with `errors` probably fail validation and are skipped (inference).
- A Redis error makes the hook return 500. Whether the engine then fails the request or carries on is unverified.
- Per-query TTL is still requested in #10630 (https://github.com/hasura/graphql-engine/issues/10630). It also needs a Node runtime and accepts JSON bodies up to 50 MB.

### What we take from it

| Idea | Verdict | MokeQL version |
|---|---|---|
| Whole-response cache keyed by query, variables and session | Keep | Normalized-operation hash, canonical variables, role and session variables, hashed with blake3 |
| Ignore whitespace and locations | Keep | Normalized hash, with a raw-text L0 fast path |
| Chosen headers in the key | Keep | Declared in CachePolicy; a missing header means bypass, not 500 |
| Session optional in the key | Change | Always in the key; cannot be disabled |
| Allow list of exact queries with TTL | Change | CachePolicy per model plus `@cached`; persisted queries for exact-match cases |
| Full JSON string as the Redis key | Change | 32-byte hash keys plus a family hash |
| GET then SET on write | Change | Singleflight; one write after serialization |
| Shared-secret check with `!=` | Change | Constant-time compare for any external hook we keep |
| Redis as the only store | Change | moka in-process; Redis-compatible as optional L2 |
| No client-visible cache headers | Change | `Cache-Control: private`, `x-mokeql-cache`, `Server-Timing` |
| TTL as the only invalidation | Change | Clear endpoint, model tags, CDC later |
| Node, Express, serverless | Drop | Rust, in the engine process |
| Config as a JS file | Drop | Metadata, validated at build |
| Two HTTP hops per request | Drop for the built-in cache | Kept only as an optional external path |

- Tests: port the cases in the plugin's `src/request.test.js` (same key for identical requests, different keys for different ones, header lowercasing, missing-header handling, location stripping) to Rust tests in a new `crates/mokeql-cache`. Add our own: two sessions never share an entry, variable order doesn't matter, error responses never cached, clamped TTLs.
- Hook points to reuse for an optional external cache: pre-parse `Return`, async pre-response, and pre-NDC-request `NdcResponse` (`pre-ndc-request-plugin/src/execute.rs` line 81) for per-connector caching.
- Compatibility check: run the stock plugin against MokeQL with the repo's `tests/docker-compose.yaml` and `tests/engine-metadata.json`. It runs Node, so keep it out of the default Rust-only CI as an optional job.

> **Recommendation: stay compatible, default to built-in**: Keep the upstream plugin hook kinds working. Removing them would mean editing upstream code, and users can still bring the stock plugin or their own. The built-in cache is the documented default. Lookup runs after auth and after any pre-parse plugins, so allow lists still apply. The metadata build warns when a model has a CachePolicy and a caching plugin is also configured, so two caches don't fight.

License: Apache-2.0 allows porting the code to Rust as a derivative work. Keep a copy of the license, keep copyright notices, mark ported files as changed, and carry any NOTICE text (there is no NOTICE file at 1fff2f6). Reimplementing the ideas from scratch needs no attribution, but credit the plugin in our docs anyway. MokeQL's v3 base is also Apache-2.0, so the licenses fit together.
