# 10 MCP frontend design

Part of [MokeQL spec v0.8](README.md).

## MCP frontend design

> **Paul's decisions (Dec 5, 2026):** MCP v1 is read-only: no procedures or mutations ([#39](https://github.com/pyowell/mokeql/issues/39)). Its first users are Paul's own agents and IDE, local and trusted; outside agents over the internet come later ([#38](https://github.com/pyowell/mokeql/issues/38)).

### Design for speed

1. Precompute per role: when metadata is built, serialize each role's initialize, tools/list, resources/list and prompts/list responses once to `Bytes`. A request only writes the JSON-RPC id around the prebuilt body.
2. Compiled tools: each tool has its own typed serde argument decoder, not a generic JSON Schema validator at runtime. Arguments map straight to `open_dds::query::QueryRequest`, with no GraphQL string in between.
3. Same planner and executor as JSON:API: `plan::plan_query_request`, then `execute::resolve_ndc_query_execution` (`jsonapi/src/handler.rs` line 115).
4. One serde pass for results: `execute` returns `Vec<ndc_models::RowSet>` (`execute/src/execute.rs` line 28), so the MVP encodes those rows straight into the output buffer. Passing connector bytes through untouched needs changes inside `execute`, and waits until benchmarks justify that upstream diff.
5. Connection reuse: the engine already shares one `reqwest::Client` in `HttpContext` (`engine/src/state.rs` line 63), with pooled keep-alive connections to connectors. MCP uses it; tune the idle pool size.
6. Stateless Streamable HTTP: one POST and an `application/json` reply. SSE only when a tool streams progress. No session map, no locks.
7. Hot reload builds metadata and catalogs on a blocking thread and swaps them in with `ArcSwap`. In-flight reads finish on the old state. Phase 6 writes must recheck the current revision and permissions at dispatch. Revocation stops a pending write, even after confirmation.
8. Lean output: `structuredContent` only by default. The duplicate JSON-as-text block is opt-in, since it doubles encode cost and tokens.
9. Agent-side speed: cap description length and default to compact mode past a model-count threshold (`toolMode: auto`), because tool tokens drive an agent's latency more than server time does.
10. Caching: v1 tools/list is constant per role and metadata version. For roles with write grants, prebuild separate lists by era and write eligibility and distinguish them in cache validators. Result caching follows [spec 05](05-caching.md).

### Tools generated from metadata

| Source metadata | Generated tool | Notes |
|---|---|---|
| Model (select many) | `query_<model>` | fields, where (from its BooleanExpressionType), orderBy (orderable fields), limit, offset, include (relationships) |
| Model unique identifiers | `get_<model>_by_<key>` | From `unique_identifiers` on the Model |
| Model aggregateExpression | `aggregate_<model>` | Count, sum, avg... with optional where and groupBy (ModelGroups query) |
| Command (function) | `<command>` | `readOnlyHint: true` |
| Command (procedure, Phase 6 only) | `write_<subgraph>__<command>` | Explicit role grant, mandatory dry run and server-enforced confirmation for destructive calls |
| Relationship | Nested `include` on the source tool | Not a separate tool, to keep tool count down |

Input schemas are JSON Schema built from the resolved types; the field enum is filtered by the caller's TypePermissions. Descriptions combine the existing OpenDD `description` fields (already on Models, Commands, fields, arguments, relationships) with AgentContext text.

```json
{
  "name": "query_orders",
  "title": "Query Orders",
  "description": "One row per customer checkout... (from Model.description + AgentContext)",
  "inputSchema": {
    "type": "object",
    "properties": {
      "fields":  { "type": "array", "items": { "enum": ["id","status","total_cents","created_at"] } },
      "where":   { "$ref": "#/$defs/OrdersBoolExp" },
      "orderBy": { "type": "array", "items": { "$ref": "#/$defs/OrdersOrderBy" } },
      "limit":   { "type": "integer", "maximum": 200, "default": 50 },
      "offset":  { "type": "integer" },
      "include": { "type": "object", "properties": { "customer": { "$ref": "#/$defs/CustomerSelection" } } }
    }
  },
  "annotations": { "readOnlyHint": true, "openWorldHint": false }
}
```

Tool discovery is progressive by default for large graphs. With `toolMode: auto` (the default), a supergraph above `compactThreshold` models gets compact mode: list models, describe one, then query, through `list_models`, `describe_model`, `query` (takes an OpenDD `QueryRequest` directly) and `call_command`. Smaller graphs get the per-model tools in the table above, and `toolMode: perModel` opts a large graph into them. `toolMode: compact` forces compact mode at any size.

#### Selective write tools after v1

[Paul's decision on selective writes](https://github.com/pyowell/mokeql/issues/240#issuecomment-7687163473)
is for his own agents and IDE first. Writes default off. Without a
[per-role allowlist](11-metadata-kinds.md#phase-6-write-allowlist), keep
v1 behavior, catalog bytes and read costs unchanged. Both discovery modes
list one typed tool per eligible procedure for the resolved role. Compact
`call_command` still takes only functions. Set `readOnlyHint: false`,
`idempotentHint: false` and the resolved `destructiveHint`. Hints are
advisory. Enforce [permissions](12-permissions.md) on every round.

1. Send `mode: dryRun` and typed `arguments`. The connector must validate
   without effects or guarantee full rollback. Return a bounded, authorized
   effect summary, count or uncertainty, warnings, confirmation requirement,
   expiry and single-use `dryRunToken`. Refuse unsafe previews.
2. Send `mode: execute`, the same arguments and token within 120 seconds
   and before credential expiry. Bind the principal, role, all session
   variables, forwarded headers, Command, arguments, policy, metadata and
   preview. Replan and check for drift atomically with the write.
3. Destructive execution also requires [form elicitation](https://modelcontextprotocol.io/specification/2026-07-28/client/elicitation)
   for this call. Return `input_required` with the proposed change and a
   fresh challenge. On retry require the matching authenticated
   `requestState`, keyed response, explicit acceptance and `confirm: true`.
   Refuse unsupported clients, decline, cancellation, expiry and replay.
   Keep destructive tools out of legacy discovery until its exchange is supported.

Both transports require a trusted principal and [durable audit](13-observability.md#write-audit).
Never cache or coalesce these calls. Apply [local invalidation](05-caching.md#local-write-invalidation)
before reporting success. [ADR 0030](../adr/0030-selective-mcp-writes.md)
defines the state transitions and refusal cases.

#### Arguments that work as CLI options

- Flat top-level arguments with clear names (`limit`, `offset`, `order_by`, `status`), so a tool maps to named command-line options, as mcpfs exposes them.
- Simple equality filters on common fields become their own named arguments; nested `where` stays available for complex filters and passes as JSON input.
- Every argument has a description, type, default and allowed values, taken from OpenDD descriptions and AgentContext, so generated `--help` text is useful.
- Names are stable and predictable across models (`query_<model>`, `get_<model>_by_<key>`, `aggregate_<model>`).

### Resources and prompts

- `mokeql://schema` is the per-role schema summary: models, fields, relationships, descriptions.
- `mokeql://model/{name}` is one model's full card: fields and their definitions, relationships, AgentContext, guardrails. No example queries (Paul, Dec 5, 2026, [#40](https://github.com/pyowell/mokeql/issues/40)).
- `mokeql://glossary/{name}` holds Glossary terms.
- Prompts come from `AgentPrompt` metadata, filtered by role.
- `mokeql://context/{model}` holds AgentContext. All context resources are listed per role, so an agent can browse or grep them, and mounted under mcpfs they read as files, instead of being loaded up front.
- Working sets (stored intermediate results) are supported both in memory and as temp tables (Paul, Dec 5, 2026, [#42](https://github.com/pyowell/mokeql/issues/42)), readable as resources, paged where large. Their lifetime, size limits, who may read them, paging and when each store is used are still to be designed, in a later phase.

### Transport

- Streamable HTTP at `/mcp` on the existing engine port, stateless per request, matching the current MCP spec (2026-07-28) and the stateless engine.
- stdio: a `mokeql mcp-stdio` subcommand loads metadata, takes role and session variables from env or flags, and speaks MCP on stdin/stdout. It uses the same prebuilt catalog, so there is no extra cost.
- Our own JSON-RPC layer on axum 0.7 (see Rust only); rmcp is used in tests only.
- Not supported: the old two-endpoint HTTP+SSE transport.

### Auth and roles

1. HTTP requests go through the existing `authentication_middleware` and `hasura_authn_core::resolve_session`. JWT, webhook and noauth work unchanged. The role header is `x-mokeql-role` (renamed from upstream's `x-hasura-role`, with no compatibility alias; see Rebranding).
2. MCP spec auth is OAuth 2.1 with Protected Resource Metadata. MokeQL acts as the resource server: it serves `/.well-known/oauth-protected-resource` pointing at the configured IdP and validates bearer JWTs with the existing JWT mode.
3. tools/list is computed from the per-role catalog, so an agent never sees a tool its role cannot call.
4. stdio uses env credentials, per the MCP spec: a fixed role plus session variables, or a JWT in env.
5. Order (Paul, Dec 5, 2026, [#38](https://github.com/pyowell/mokeql/issues/38)): the first clients are Paul's own agents and IDE, local and trusted, so a fixed role or a JWT from the existing auth modes is enough at first. OAuth 2.1 (item 2) is needed when outside agents connect over the internet, later.
