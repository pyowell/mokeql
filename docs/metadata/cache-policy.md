# CachePolicy v1

A policy describes how long a model's results may be reused. This version
**only validates metadata**. Requests still run normally. No results are
stored, and no response headers, directives or MCP arguments change.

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
still changes the future key. The role is already covered by `keyBy.role`.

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

**Engine startup still only validates policies.** The MCP catalog now has
a result cache that an embedding application can enable by passing the
resolved policies to `Catalog::install_result_cache`. Until engine startup
does that, a policy in metadata alone has no effect on requests.

For a catalog with policies installed, `MOKEQL_CACHE=off` at build time
disables lookups, stores and cache response headers. Removing a policy
and rebuilding the catalog also starts with an empty cache. No policy
ships by default. This applies to MCP reads only.

Every model in a call must opt in, including the targets of relationships
and permission predicates. The shortest TTL and smallest entry limit win.
Jitter only shortens the TTL. The role, all session variables and all
listed or forwarded header values separate entries. If a required header
is missing, the call runs uncached. The same applies when connector
coalescing is disabled and the local write epoch is unavailable.
Errors, `isError` results and partial
results are never cached.

Covered calls report `Cache-Control: private, max-age=N`, `Age` in seconds
and `x-mokeql-cache` (`hit`, `miss` or `bypass;reason=…`). A bypass has
zero max-age. The result carries the same status and age under
`_meta.cache`. An admin can bypass with `Cache-Control: no-cache`.
