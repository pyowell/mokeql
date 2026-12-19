# MokeQL

MokeQL is the Hasura v3 engine, stripped to v3 and Rust, with an MCP server generated from the same OpenDD metadata as its GraphQL API, and judged on end-to-end latency.

## Speed

**End-to-end latency**:
Client-observed wall-clock time from sending the first request byte to receiving the last response byte; the north star.
_Avoid_: response time, server time

**Engine overhead**:
End-to-end latency minus connector and database time: the part MokeQL owns outright.
_Avoid_: engine latency

**Stage**:
One step of the request pipeline (auth, parse, normalize, plan, NDC request build, connector round trip, decode, remote joins, assemble and serialize, MCP layer), each with its own span and budget.

**Latency budget**:
The p50 and p99 time a stage may take on the reference query; proposed until revised against the baseline.

**Baseline**:
Stock upstream v3 GraphQL at a pinned upstream commit, measured on the same machine, metadata and connector as MokeQL.

**Benchmark workload**:
The agreed connector, database, metadata size, roles and hardware every benchmark runs on.

**GraphQL twin**:
A hand-written GraphQL query returning the same rows as a benchmarked tool call, so the two are compared fairly.

**Output shape**:
What a frontend compiles once per query from its selection (GraphQL: the normalized selection set, its output annotations and how the root reads its RowSet) and `rowset-writer` walks for every row: each output key in order, where its value comes from (a column, a constant such as `__typename`, a global ID, a nested object, a relationship's rows or aggregates, a command's value), so connector RowSets are written straight to response bytes ([ADR 0014](docs/adr/0014-serialize-straight-from-rowset.md)).
_Avoid_: response template, serializer plan

## MCP

**Tool**:
An MCP tool generated from metadata, such as `query_<model>`, `get_<model>_by_<key>`, `aggregate_<model>` or a Command.

**Per-model mode**:
Tool discovery with one set of tools per model.

**Compact mode**:
Progressive tool discovery through a few fixed tools (`list_models`, `describe_model`, `query`, `call_command`); the default above the compact threshold.
_Avoid_: lazy mode

**Metadata version**:
One publication of validated metadata in a single process, also called a [generation](docs/metadata-reload.md#when-a-change-takes-effect). The version number is local to that process.

**Per-role catalog**:
The tools, resources and prompts one role may see, built once per metadata version and served as prebuilt bytes.

**MCP catalog**:
Every role's per-role catalog (`mcp::Catalog`), built once per metadata version beside the JSON:API catalog; a role the metadata does not know gets an empty one.
_Avoid_: tool registry

**Compiled tool**:
A tool as `Catalog::new` builds it for one role: the tables (fields, operators, relationships, limits) its input schema is written from and its arguments are decoded with, in one pass from the argument bytes straight into a `QueryRequest` and an output shape ([ADR 0016](docs/adr/0016-crates-mcp-shape.md)).
_Avoid_: tool handler, tool validator

**Flat argument**:
A top-level argument of `query_<model>` that filters one field by equality (`artist_id: 1`), generated for the fields of the model's unique identifiers and the source fields of its relationships; every other field is filtered through `where`.
_Avoid_: shortcut filter

**Dual-era**:
`/mcp` serving MCP 2026-07-28 clients and 2025-11-25 (legacy-era) clients on one endpoint, both statelessly; a request's era comes from the request itself (an `Mcp-Method` of `initialize`, a 2025-11-25 `MCP-Protocol-Version`, or no 2026-07-28 headers, is legacy-era), never from `clientInfo`. The 2026-07-28 era is "modern" in code (`Era::Modern`).
_Avoid_: compatibility mode

**Context resource**:
A `mokeql://` resource (schema, model card, glossary, AgentContext) an agent browses instead of loading it up front.

**Working set**:
A temporary, ordered snapshot of one authorized query result, managed by its owner node and readable in private pages over HTTP MCP ([ADR 0029](docs/adr/0029-mcp-working-sets.md)).

## Permissions

**Principal**:
The stable identity of an authenticated caller, independent of the selected role and session variables. The verified issuer and subject together identify the principal ([ADR 0030](docs/adr/0030-selective-mcp-writes.md)). Stdio has no verified principal. [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898) deferred a future stdio identity to its own ticket.

**Entitlement**:
A fact about a principal that a permission rule uses to decide access, such as the projects that user belongs to.

**Entitlement provider**:
The configured authority for a principal's entitlements ([ADR 0031](docs/adr/0031-mandatory-entitlement-stage.md)).

## Metadata

**MokeQL kind**:
A metadata kind MokeQL adds beside the OpenDD kinds: McpConfig, AgentContext, Glossary, AgentPrompt, CachePolicy, EntitlementProvider.
_Avoid_: custom kind, extension

**Context metadata**:
What MokeQL tells an agent about the data beyond the schema: business rules, glossary, guardrails, outside docs, relationships and column definitions. Never example queries.
_Avoid_: examples, sample queries

**Metadata converter**:
The one-time `mokeql migrate` that rewrites metadata written for Hasura to MokeQL names.
_Avoid_: compatibility mode, alias

**Guardrail**:
An AgentContext limit (max rows, required filters) that only narrows what a role may do, never widens it.

## Caching

**Tier 1 cache**:
A cache of a pure function of the request's inputs: metadata, role, query text, operation name and variable values, and for the plan cache also session variables and forwarded headers (normalized query, plan cache, per-role schema, and MCP's decoded calls; ADR 0015, ADR 0021). It holds no data and cannot go stale, so it is always on, and a cache instance lives per metadata version.

**Persisted query**:
A request sent by the SHA-256 of its query text instead of the text (Apollo's automatic persisted queries protocol), which the engine looks up in its tier 1 caches; optional, for speed, never an allowlist (ADR 0019).

**Persisted-query store**:
The tier 1 cache from a persisted query's SHA-256 to its text, filled at run time by requests that send the text with its id, once that text has normalized (ADR 0019).

**Request coalescing**:
Sharing one connector call among identical NDC `/query` requests while the call is in flight. No result is stored for later requests ([ADR 0018](docs/adr/0018-request-coalescing-at-the-connector-client.md)).

**Flight**:
One in-progress connector call, identified by the write epoch, URL, headers apart from trace identity, and request body bytes.

**Joined request**:
A request that waits for an existing flight with the same key, saving a connector call.

**Result cache**:
A cache of query results, keyed by role and session variables; off unless a model's CachePolicy turns it on.
_Avoid_: response cache, query cache

**Kill switch**:
The global and per-model switches that make every request bypass the result cache.

## Repository

**Upstream**:
hasura/graphql-engine, whose `v3/` MokeQL is split from; fetched only, never written to.

**Split**:
`git subtree split --prefix=v3` of upstream, the history MokeQL's `main` is built on and syncs from.

**Patch list**:
`MOKEQL_PATCHES.md`, every upstream file MokeQL edits.

**Phase A rename**:
Renaming a user-facing Hasura name, now.

**Phase B rename**:
Renaming an internal Hasura name, once a trigger ends upstream tracking.
