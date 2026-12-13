---
status: proposed
---

# Resolve CachePolicy v1 before adding a result cache

Paul can overrule this proposal for [Load and validate CachePolicy v1 metadata](https://github.com/pyowell/mokeql/issues/234).
The [Phase 5 map](https://github.com/pyowell/mokeql/issues/1) narrows the
[roadmap](../spec/15-roadmap.md) to minimal opt-in result caching justified
by a measured workload. This step resolves the [v1 subset](../metadata/cache-policy.md)
at metadata build time. It changes no request handling or reload behavior.

A **target** is a model qualified by the declaring subgraph. A **policy**
is that model's opt-in and staleness limit. A **key spec** says which
request inputs must distinguish results. The [sidecar loader](0023-load-mokeql-kinds-alongside-opendd.md)
returns one typed policy per opted-in target, separate from per-role MCP
settings. No policy is implicit. There is no allocation per session and
no policy lookup on the request path. Validation work scales with metadata,
independent of the number of connected sessions ([ADR 0020](0020-session-and-cache-model-for-high-concurrency.md)).

Write `mode: always` explicitly so a future directive default cannot
reinterpret an existing policy. Local storage is the only choice. Start
with no jitter, a 50% ceiling, coalescing enabled and a 1 MB entry limit
(decimal units, 16 MB cap). These settings do not allocate a store.
I propose positive whole seconds fitting a `u32` for v1, using the
`30s` spelling from [spec 05](../spec/05-caching.md). Accept standard HTTP
header names and reserve `x-` names for `x-mokeql-*`. A connector that
forwards another custom `x-` header cannot opt in under this restriction.
A separate total byte budget will still be needed.

An explicit session-variable list is an assertion about dependencies at
build time. Discard it once checked. A later permission or query change
could otherwise allow two sessions to share data. Role and the entire
session stay mandatory under [ADR 0008](0008-caching-is-opt-in-and-guarded.md).
Only the normalized forwarded header names vary in the resolved key spec.

## What waits for evidence

A runtime implementation needs measured benefit, cross-session leak tests,
metadata generation isolation, private responses (`Cache-Control: private`),
bypass on `MOKEQL_CACHE=off` or policy removal, and exclusion of errors
and partial results. It must also account for all models used by a query.
Stale-while-revalidate, `@cached`, directive settings, MCP cache arguments,
a clear endpoint and layered storage remain deferred.

## What the loader can verify

**Permissions.** Look up the qualified model and object types in [resolved metadata](../../crates/metadata-resolve/src/stages/types.rs#L28-L49). The [planner](../../crates/plan/src/metadata_accessor.rs#L128-L177) evaluates `authorization_rules`. A [rules-based model](../../crates/metadata-resolve/src/stages/model_permissions/model_permission.rs#L269-L275) can have an empty `by_role` map. To check an explicit session-variable list, follow each rule’s [condition hash](../../crates/metadata-resolve/src/types/condition.rs#L25-L70) through `metadata.conditions.get` and inspect every operand. Include [model filters, relationship predicates and argument presets](../../crates/metadata-resolve/src/stages/model_permissions/types.rs#L64-L192), [output field rules and input field presets](../../crates/metadata-resolve/src/stages/type_permissions/types.rs#L75-L106), including [nested inputs](../../crates/plan/src/query/arguments.rs#L210-L339). A root filter alone cannot establish coverage.

**Forwarded headers.** Each [model source](../../crates/metadata-resolve/src/stages/models/types.rs#L28-L40) carries `data_connector_link_argument_presets`. The [planner](../../crates/plan/src/query/arguments.rs#L493-L549) copies present request headers from `http_headers.forward`, then applies `additional` values, which can [read session variables](../../crates/metadata-resolve/src/types/permission.rs#L4-L8). [Pre-NDC request hooks](../../crates/plugins/pre-ndc-request-plugin/src/execute.rs#L323-L334) can independently forward headers. [Spec 05](../spec/05-caching.md#L122) requires keying on result-affecting headers or refusing caching at load time.

**Caching hooks.** The [resolver](../../crates/metadata-resolve/src/stages/plugins/mod.rs#L60-L90) collects pre-parse hooks and splits pre-response hooks into synchronous and asynchronous lists, defaulting to asynchronous. The [hook definitions](../../crates/open-dds/src/plugins.rs#L92-L225) expose names, URLs and request settings without declaring whether a plugin caches results. A warning based on hook presence can flag a possible conflict only.

## Notes as built

None yet.
