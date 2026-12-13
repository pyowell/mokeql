# CachePolicy v1

A policy describes how long a model's results may be reused. The engine
applies policies to eligible MCP reads. GraphQL, directives and MCP
arguments are unchanged.

Put the policy in the same subgraph's `objects` array as the model. Use
its OpenDD name, including case. Each model can have at most one policy.
Omit the object to keep a model out of result caching.

For a model called `Notes` whose connector forwards no request headers,
this is a complete policy.

```json
{
  "kind": "CachePolicy",
  "version": "v1",
  "definition": {
    "target": { "model": "Notes" },
    "ttl": "30s",
    "mode": "always"
  }
}
```

Suppose an editor's row filter reads `x-mokeql-owner`, a field preset
reads `x-mokeql-tenant`, and the connector forwards `Accept-Language`.
This alternative makes those dependencies explicit.

```json
{
  "kind": "CachePolicy",
  "version": "v1",
  "definition": {
    "target": { "model": "Notes" },
    "ttl": "30s",
    "ttlJitter": "10%",
    "keyBy": {
      "role": true,
      "sessionVariables": ["x-mokeql-owner", "x-mokeql-tenant"],
      "headers": ["Accept-Language"]
    },
    "maxEntryBytes": "2MB",
    "coalesce": false,
    "store": "local",
    "mode": "always"
  }
}
```

| Field | Accepted value | When omitted |
| --- | --- | --- |
| `target` | An object with just `model`. Commands are ineligible. | Required |
| `ttl` | Positive whole seconds ending in `s`, up to 4,294,967,295 seconds | Required |
| `mode` | `"always"` | Required, even if a later version changes the default |
| `store` | `"local"` | `"local"` |
| `ttlJitter` | Whole percentage from `"0%"` through `"50%"` | `"0%"` |
| `keyBy.role` | `true` | `true` |
| `keyBy.sessionVariables` | `"all"` or an array of `x-mokeql-*` names | `"all"` |
| `keyBy.headers` | Array of HTTP header names. Use `x-mokeql-*` for custom `x-` headers. | Empty array |
| `maxEntryBytes` | Integer bytes from 1 through 16,000,000 or whole MB from `"1MB"` through `"16MB"` | 1,000,000 bytes |
| `coalesce` | Boolean | `true` |

## How the loader checks a key

The role and **every session variable** always belong in the effective key.
An explicit list asks the loader to check coverage. It cannot narrow that
key. In the second example, removing `x-mokeql-owner` fails the build even
if only one role uses it. Adding an unrelated session variable to a request
still changes the key. The role is already covered by `keyBy.role`.

The loader checks model and type permissions across roles, including
conditions, nested filters and presets. It also checks session values used
to supply connector headers. List all request headers forwarded by connector
argument presets and pre-NDC request hooks. Names are case-insensitive.
An omitted header fails the build even with `sessionVariables: "all"`.

Pre-parse and pre-response hooks can implement their own caches. If a
policy and either kind of hook coexist, the build warns once. Check what
the hook does before enabling a second cache.

Unknown fields and explicit nulls are errors. `staleWhileRevalidate`,
`directive`, `mode: "onDirective"` and `store: "layered"` are unsupported
in v1. See [ADR 0028](../adr/0028-cache-policy-v1-subset.md) for the scope
and the safeguards required before runtime use.

## Runtime

No shipped model opts in. The engine reads `MOKEQL_CACHE` when it parses
startup options. Only the exact lowercase value `off` disables caching.
The CLI option `--cache off` takes precedence over the environment.
With the switch off, metadata is still validated but there are no lookups,
stores, cache headers, cache metadata or result-cache metrics. Changing the
switch requires a restart. A metadata reload keeps the switch and builds
a fresh empty store with the new policies.

Embedded callers pass the switch to `EngineState::from_metadata_with_cache`.
`EngineState::from_metadata` allows metadata policies by default. Neither
library constructor reads the process environment.

Each `tools/call` must have a policy on every model it reads, including
relationship targets and permission predicates. The shortest TTL and
smallest entry limit win. Jitter only shortens the TTL. The key includes
the role, every session variable and all values of every listed or
forwarded header across the plan. Authorization and planning run before
lookup. A hit skips connector execution, **including pre-NDC request
hooks**. Do not opt in if a hook must run on every call.

On `/graphql`, the same policy rules apply to queries rooted in models.
Authentication, pre-parse hooks and normalization run before lookup.
A hit returns the stored JSON bytes without planning or running pre-NDC
hooks. Pre-response hooks still run. The key also includes the operation
name, ordered selection and variable values. A forwarded header used by
another covered model can cause an extra miss. Only headers required by
this query must be present. Any `errors` prevent storage, even alongside
`data` (`partial`). Mutations and subscriptions never use cached results.
Covered operations report cache status in the HTTP headers and a `cache`
entry in `Server-Timing`. There is no GraphQL `_meta` field.

The default result limit is 1,000,000 bytes, with a maximum of 16,000,000.
This covers the serialized result before the request id and cache metadata.
Each model shares a 24 MiB quota across roles. An entry charges its full
weight to each involved model and once to the node. The weighted store
targets 32 MiB per generation, with a 48 MiB reservation limit across
generations. These are accounting limits, not an RSS guarantee.

Uncovered calls and planning errors have no result-cache headers. Errors,
`isError` results and partial results are never cached. Covered replies
carry `Cache-Control: private, max-age=N`, `Age` in seconds and
`x-mokeql-cache: hit`, `miss` or `bypass;reason=…`. The result reports
the same status and age under `_meta.cache`. Bypasses have zero max-age.

| Reason | What happened |
| --- | --- |
| `no-cache` | The role literally named `admin` sent `Cache-Control: no-cache`. Other roles cannot request this bypass. |
| `missing-header` | A listed or forwarded header was absent. |
| `no-epoch` | Connector coalescing is disabled, so there is no local write epoch. |
| `superseded` | A newer write epoch reached the store while this call was running. |
| `invalid-key` | The engine could not serialize the key. It executes the existing plan once. |
| `too-large` | The complete result exceeded a model's entry limit. |
| `capacity` | A model or process reservation would exceed its byte limit. |
| `error` | Execution failed. |
| `partial` | The result writer failed. The engine discards any partial bytes. |

The next successful fill after a local write invalidates older entries.
External writes still rely on the TTL.

## Metrics

By default, `GET /metrics` sums counts across roles for each model with
a policy. A metadata reload resets these counters.

```text
mokeql_result_cache_total{model="default.Notes",event="hit"} 42
mokeql_result_cache_evictions_total{model="default.Notes",cause="expired"} 3
```

Events are `hit`, `miss`, `bypass` and `coalesced`. Eviction causes are
`expired`, `size` and `write` (a local write).

**Enable role labels only when a network allow list or authentication
protects `/metrics`.** The engine serves this route without authentication.
`--metrics-role-labels on` or `MOKEQL_METRICS_ROLE_LABELS=on` adds a
`role` label to both families, exposing configured roles even when their
counts are zero. Only `on` and `off` are accepted. The default is `off`.
The flag overrides the environment. Changing the setting requires a restart.
Both modes expose model names and keep the role and every session variable
in the cache key.
