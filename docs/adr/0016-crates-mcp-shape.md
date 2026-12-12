---
status: proposed
---

# `crates/mcp` is one deep module: a per-role catalog of prebuilt bytes and compiled tools, and one request handler, behind about ten lines of upstream wiring

`crates/mcp` (new, MokeQL's own) exposes four functions to the engine: `mcp::Catalog::new`, built at startup beside `jsonapi::Catalog::new`; `mcp::check_origin`, run before authentication; `mcp::handle`, which answers one `/mcp` POST; and `mcp::middleware_error_response`, which shapes auth failures. Everything else is behind them: the JSON-RPC layer and header checks of MCP 2026-07-28, per-role prebuilt `server/discover`, `tools/list`, `resources/list`, `resources/templates/list` and `prompts/list` bodies, one compiled argument decoder per tool that writes an `open_dds::query::QueryRequest` straight from the argument bytes, guardrail checks inside that decode, and one-pass output through the `RowSet` writer of [ADR 0014](0014-serialize-straight-from-rowset.md). The engine gains one field on `EngineState`, two lines in `build_state`, two in `lib.rs`, a new MokeQL-only route file and one `merge` (and its import) in `main.rs`. A technical decision made on ticket [#30](https://github.com/pyowell/mokeql/issues/30) (Dec 6, 2026); Paul can overrule it.

Spec: [10 MCP frontend design](../spec/10-mcp-frontend.md) ("Design for speed", "Tools generated from metadata", "Transport", "Auth and roles"), [09 Architecture](../spec/09-architecture.md), [12 Permissions on MCP calls](../spec/12-permissions.md), [11 New metadata kinds](../spec/11-metadata-kinds.md). Builds on [ADR 0006](0006-mcp-frontend-inside-the-engine.md), [ADR 0007](0007-own-mcp-layer-on-axum.md), [ADR 0014](0014-serialize-straight-from-rowset.md) and the [MCP 2026-07-28 research note](../research/0029-mcp-stateless-http-and-protected-resource-metadata.md) (cited below as "the research note").

## What changed since spec 10 and ADR 0007 were written

_Contradicts spec 10 item 1 and ADR 0007, which prebuild an `initialize` body, because the protocol changed under them._ MCP 2026-07-28 has no `initialize` (the research note, "Answer in short"). The method every server must answer is `server/discover`, and every request carries its protocol version and client capabilities in `params._meta`, mirrored in the `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` headers. So in this ADR the prebuilt `initialize` body of spec 10 item 1 and ADR 0007 is a prebuilt `server/discover` body, and "only the JSON-RPC id is written around the body" holds only after a short validation of headers and `_meta` (below). Whether MokeQL also serves clients on 2025-11-25 or older ("dual-era") is open for Paul on [#29](https://github.com/pyowell/mokeql/issues/29); this design serves 2026-07-28 only and says where dual-era would plug in.

## The module and its interface

In outline (the build tickets settle exact names):

```rust
/// Built once per metadata version. A pure function of the resolved metadata and the settings.
pub struct Catalog { /* opaque: BTreeMap<Role, RoleCatalog> */ }

impl Catalog {
    pub fn new(metadata: &metadata_resolve::Metadata, settings: &McpSettings) -> (Catalog, Vec<Warning>);
}

/// What a request borrows from the engine state. `EngineState` itself never crosses the seam.
/// Plugin configs are read from `metadata.plugin_configs`.
pub struct EngineContext<'a> {
    pub metadata: &'a metadata_resolve::Metadata,
    pub http_context: &'a engine_types::HttpContext,
    pub expose_internal_errors: engine_types::ExposeInternalErrors,
}

/// Which `Origin` values may call /mcp. Built once from the engine's CORS origin list.
pub struct OriginPolicy { /* opaque */ }

/// Runs first, before authentication: `Err` is the 403 response.
pub fn check_origin(policy: &OriginPolicy, headers: &http::HeaderMap) -> Result<(), axum::response::Response>;

/// Answers one POST to /mcp for an already resolved session. Never fails: every error is a response.
pub async fn handle(
    catalog: &Catalog,
    engine: EngineContext<'_>,
    session: &Session,                  // from the engine's auth core crate
    headers: &http::HeaderMap,
    body: bytes::Bytes,
) -> axum::response::Response;

/// The converter given to `WithMiddlewareErrorConverter` for the auth layers on /mcp.
pub fn middleware_error_response(error: engine_types::MiddlewareError) -> axum::response::Response;
```

What a caller must know beyond the signatures:

- `Catalog::new` does all the work that does not depend on a request: per role, it decides which models, relationships and fields the role sees, generates tools and their input schemas, serializes every list body to `Bytes`, compiles each tool's decoder, and compiles default output shapes. It never touches the network. Warnings (a model skipped for a role, a name collision, a description cut) are returned like `jsonapi::Catalog::new`'s.
- `check_origin` must run before the auth layers, so a bad `Origin` gets `403` even when it also has no valid credentials.
- `handle` expects the session already resolved by `authentication_middleware` and `resolve_session`. It does header and `_meta` validation, dispatch, planning, execution and writing. It returns a complete response with `Content-Type` and `Content-Length`.
- Catalog bodies are per role, never per session: session variables never change what is listed (see "TypePermissions" below), so lists carry `cacheScope: "private"` and can be shared by every session of a role.
- The catalog holds no lock and no per-request state. A request reads `&Catalog`; hot reload later swaps a whole new `Catalog` with the rest of `EngineState` (spec 10 item 7).

**Depth.** Four functions, with `McpSettings`, `EngineContext` and `OriginPolicy` as their inputs. Behind them: JSON-RPC envelopes and error codes, the 2026-07-28 header and `_meta` rules, tool naming, JSON Schema generation from resolved types, description capping, catalog serialization, argument decoding, guardrails, the mapping to `QueryRequest`, output shapes and the result envelope. Delete the crate and that work lands in the engine's route file and in every transport (HTTP now, `mokeql mcp-stdio` in phase 4). That is the leverage. Locality: the protocol version, the tool shapes and the hot path change in one crate, which upstream never edits.

**Seam.** The external seam is `handle` plus `Catalog::new`, at the engine's route. Tests cross the same seam: build a `Catalog` from fixture metadata, call `handle` with a `Session`, headers and body bytes, compare response bytes.

**Internal seams** (private, used by the crate's own tests):

1. *Transport and dispatch.* `handle` checks HTTP things (headers, status codes), then calls `dispatch(&RoleCatalog, EngineContext, &Session, Request<'_>) -> Reply`, which knows only JSON-RPC. stdio (phase 4) is the second adapter of `dispatch`, so this seam is real from phase 4 on; until then it costs one function boundary.
2. *Tool decode.* `CompiledTool::decode(&self, args: &[u8]) -> Result<DecodedCall, ToolError>`, where `DecodedCall` is a `QueryRequest` plus the root output shape. It is pure, so most tests live here: argument JSON in, `QueryRequest` out, compared to a hand-written one.

No seam is put around the planner or `execute`. There is one adapter of each (the real ones), and `plan::plan_query_request` does no I/O, so offline tests can run decode then plan with no connector; only execution needs the Docker services.

**Placement and dependencies.** `crates/mcp` depends on `metadata-resolve`, `open-dds`, `plan`, `plan-types`, `execute`, `engine-types`, the auth core crate (for `Session`), `ndc-models`, `axum`, `http`, `bytes`, `serde`, `serde_json`, `indexmap`, `sha2` and, once built, `rowset-writer`. All are workspace crates or already in `Cargo.lock`, so the crate adds no new third-party crate. It does not depend on `engine`, `lang-graphql`, `graphql-schema` or `jsonapi`. rmcp is a dev-dependency of this crate only, as the research note recommends (`=3.12.1`, `default-features = false`, `client` and `transport-streamable-http-client-reqwest`).

## The per-role catalog

`Catalog` is `BTreeMap<Role, RoleCatalog>` over `metadata.roles`, like `jsonapi::Catalog`. A request whose role has no entry gets an empty catalog (discover with no capabilities but `tools: {}`, empty lists), not an error, the way JSON:API's `__schema` answers an unknown role with an empty schema (`engine/src/routes/jsonapi.rs`).

```rust
struct RoleCatalog {
    discover: Prebuilt,            // server/discover result
    tools_list: Prebuilt,          // tools/list result, one page
    resources_list: Prebuilt,      // resources/list result, one page
    resource_templates: Prebuilt,  // resources/templates/list result
    prompts_list: Option<Prebuilt>,// None until AgentPrompt exists (phase 4): capability left out
    resources: HashMap<Box<str>, Prebuilt>,  // resources/read results by URI (schema, model cards)
    tools: HashMap<Box<str>, CompiledTool>,  // tools/call by name
}

struct Prebuilt {
    body: Bytes,     // the bytes after `"result":`, i.e. a complete JSON object
    etag: HeaderValue,
}
```

**What a body holds.** Each `Prebuilt.body` is the whole `result` object as 2026-07-28 wants it: `resultType: "complete"`, `ttlMs`, `cacheScope: "private"` (per-role lists must not be shared across users by a gateway, the research note, Consequences item 3), `_meta["io.modelcontextprotocol/serverInfo"]`, and the list itself. No `nextCursor`: every list is one page. Per-model mode is only used up to the compact threshold (25 models by default), so a role's `tools/list` stays small, and compact mode has four tools. A request that sends a `cursor` gets `-32602` (no cursor was ever issued).

**What the discover body declares.** `tools: { listChanged: false }`, `resources: { listChanged: false }` (no `subscribe`), `prompts` only once AgentPrompt exists, `supportedVersions: ["2026-07-28"]`, and `instructions` from McpConfig in phase 4 (none before). With nothing to push, `subscriptions/listen` gets `404` with `-32601`, the safer of the research note's two options (its Open question 3), unless the rmcp conformance test shows rmcp calls it unasked; then the build switches to the SSE acknowledge-and-complete answer.

**How a request is answered from it.** The response is the fixed prefix `{"jsonrpc":"2.0","id":`, the request's id copied verbatim from its raw bytes (validated as a string or a number, never `null`), `,"result":`, the prebuilt body, and `}`. It is written into one `Vec<u8>` sized exactly, so `Content-Length` is known and the copy of the body is one `memcpy` (a 50 KB `tools/list` is a few microseconds). If the micro bench shows that copy matters, a two-chunk body with an exact size hint sends the `Bytes` without copying; that is an optimisation inside `handle`, not an interface change. The global `CompressionLayer` in `main.rs` still compresses when the client asks; precompressed bodies are a later option, measured first.

**ETag.** _Departs from spec 10 item 10, which takes the ETag from the metadata hash._ MCP clients do not use HTTP `ETag` on POST replies; MCP's own freshness hints are `ttlMs` and `cacheScope` (the research note, Consequences item 3). So each `Prebuilt` keeps an `ETag` header, a sha2 hash of its own bytes, computed in `Catalog::new`. That is a pure function of the metadata and the role, which is what the metadata hash was for, and it changes only when what that role sees changes. It is sent on list and resource replies for gateways and debugging only. Hashing the raw metadata file instead would need the file's text threaded from `main.rs` into `build_state`, more upstream lines for a value no MCP client reads. This ADR does not decide how tier 1 caches are keyed; that is ADR 0015's.

**`ttlMs`.** A constant in `McpSettings` (60 000 ms by default) until McpConfig exists. Metadata is read once at startup today, so any value is correct; when `ArcSwap` reload lands, `ttlMs` bounds how long an agent may keep an old list, and `listChanged` may then be turned on.

**Size and speed checks.** A snapshot test per fixture role records the byte size of each body and the tool count (spec 14's catalog-size snapshot tests). Descriptions are cut to `maxDescriptionChars` (400 by default) at build time, on a UTF-8 boundary, with a warning.

## Which models, fields and relationships a role sees: TypePermissions

The catalog uses the same per-role permissions as GraphQL and JSON:API schema generation (`by_role`), with one extra check, so a role never sees on MCP what it cannot see there:

- A model is in a role's catalog when `model.permissions.by_role[role].select` exists (`jsonapi::catalog::models::build_model`) and its object type has output permissions for the role (`jsonapi::catalog::object_types::build_object_type`).
- The **field enum** of `fields`, the orderable fields of `order_by`, the flat equality arguments and the fields of `where` are the object type's fields, in declared order, filtered by `type_output_permissions.by_role[role].allowed_fields`. `where` is further limited to fields the model's BooleanExpressionType makes comparable, and `order_by` to fields its OrderByExpression makes orderable.
- A relationship appears in `include` (and in `where`, as a nested predicate) only when its target's object type has output permissions for the role, as in `build_object_type`, **and** its target model has select permission for the role. JSON:API does not make the second check; MCP does, so it never lists an include the planner would refuse.
- These rules live in one function in `crates/mcp`. JSON:API's copy is upstream's and is left alone; the invariant test below keeps MCP's version honest.
- Commands (functions only in v1, read-only by [#39](https://github.com/pyowell/mokeql/issues/39)) appear when `command.permissions.by_role[role].allow_execution` is true. Procedures never appear in v1.

`by_role` is the "old-style permissions by role" that upstream uses only for schema generation (`metadata-resolve/src/stages/type_permissions/types.rs` line 81). Types whose permissions use rules-based authorization have an empty `by_role` and are left out of every role's GraphQL schema and JSON:API catalog today; they are left out of the MCP catalog the same way. The planner evaluates `authorization_rules` with the session's variables on every call (`plan/src/metadata_accessor.rs`, `get_accessible_fields_for_object`), so it stays the authority: the field enum is discovery plus an early, cheap error, never the security check. For role-based permissions the two agree exactly, because `by_role` has no session-dependent part.

## Compiled tools: a typed decoder per tool

A tool is compiled in `Catalog::new` into:

```rust
enum CompiledTool {
    Query(ModelTool),            // query_<model>
    GetByKey(ModelTool, KeyIndex),// get_<model>_by_<key>: which unique identifier
    Aggregate(AggregateTool),    // aggregate_<model>
    Command(CommandTool),        // <command> and compact call_command
    CompactQuery,                // compact query: upstream's QueryRequest derive plus the guardrail walk
    Prebuilt(Bytes),             // list_models and describe_model: the whole CallToolResult
}

struct ModelTool {
    target: ModelRef,           // subgraph + model name
    fields: FieldTable,         // role-visible field names -> index, in declared order
    filters: FilterTable,       // per field: allowed operators and their argument types; relationships
    order_fields: FieldSet,
    flat_args: FlatArgs,        // the flat equality arguments, by name -> field index
    includes: IncludeTable,     // relationship name -> the target's ModelTool (one level)
    limits: Limits,             // default_limit, max_limit, required_filters (bitset of field indexes)
    default_shape: OutputShape, // ADR 0014's output shape for "no fields argument"
}
// AggregateTool: a ModelTool's filters and limits, plus the AggregateExpression's functions per field.
// CommandTool: the command, its argument types, its output fields and default shape.
```

Each kind carries only what it uses, so the decoder, the schema builder and the result writer each match on the enum once; there is no field that is meaningless for some kinds.

**"Typed serde decoder" when tools come from metadata.** Tools are generated at runtime, so there cannot be one Rust type per tool. Each tool kind has one argument struct, and the per-tool part is a `serde::de::DeserializeSeed` built from the `CompiledTool`'s tables. The seed decodes the argument object straight from the request bytes with `serde_json::Deserializer`, maps each name to an index through the tool's tables while it reads, and builds the `QueryRequest` pieces on the way: no `serde_json::Value` of the arguments, no JSON Schema validator, no second walk. Unknown argument names, unknown fields, operators a field does not have, and values of the wrong JSON type fail in the decode, with a message that names the allowed values. Literal values go into `open_dds::query::Value::Literal` as the scalar the field's type takes; the planner and connector do the rest of the type checking, as they do for JSON:API.

**One pass over the body.** `Mcp-Method` and, for `tools/call`, `Mcp-Name` are required headers in 2026-07-28. `handle` reads them first, looks the tool up in the role's catalog by `Mcp-Name` (base64-decoded when it arrives as `=?base64?…?=`), and decodes the whole JSON-RPC body once with that tool's seed in the `params.arguments` position. Then it checks that the body's `method` and `params.name` equal the headers (`400` with `-32020` if not). An unknown tool name is `-32602`. Without the headers (a legacy client, only if Paul chooses dual-era), the fallback is to decode `params` as a borrowed `RawValue` first and run the seed on it, one extra pass over the arguments.

**How each tool maps to `QueryRequest`.** Every per-model tool and `call_command` produces `QueryRequest::V1` with one query under a fixed alias; compact `query` may carry several. The request is planned with `plan::plan_query_request(&request, metadata, session, &forwarded_headers)`, and each entry of `ExecutionPlan::Queries` is executed with `execute::resolve_ndc_query_execution`, concurrently when there are several, as `jsonapi/src/handler.rs` (`query_engine_execute`) does for its one entry. `ExecutionPlan::Mutation` cannot come back, because no procedure is ever listed or decoded; if it does, it is an internal error. Argument names are snake_case so a tool maps to command-line options, as spec 10's "Arguments that work as CLI options" names them (`order_by`); spec 10's JSON example writes `orderBy`, and this ADR follows the CLI section.

| Tool | Arguments | `QueryRequest` | Output (`structuredContent`) |
|---|---|---|---|
| `query_<model>` | `fields` (enum array; default all visible scalar fields), `where`, `order_by` (`[{field, direction}]`), `limit` (default and maximum from `Limits`), `offset`, `include` (`{<relationship>: {fields, where, order_by, limit, offset}}`, one level), `args` (the model's own arguments, if it has any), and the flat equality arguments | `Query::Model(ModelSelection { target: ModelTarget { subgraph, model_name, arguments: args, filter, order_by, limit, offset }, selection })`. `selection` has one `ObjectSubSelection::Field` per field (alias = field name) and one `ObjectSubSelection::Relationship` per include, whose `RelationshipTarget` carries its own filter, order, limit and offset. `filter` is `And` of the `where` expression and one `Comparison { operator: Equals }` per flat argument given | `{"rows": [...]}` |
| `get_<model>_by_<key>` | one required argument per field of that unique identifier, `fields`, `include` | `Query::Model` with `filter = And(Equals per key field)` and `limit: Some(1)` | `{"row": {...}}` or `{"row": null}` |
| `aggregate_<model>`, generated only when the model has an `aggregate_expression` | `aggregates` (`[{function, field}]`, the functions and fields that AggregateExpression allows, default `[{"function": "count"}]`), `where`, `group_by` (field array), `limit`, `offset` | Without `group_by`: `Query::ModelAggregate(ModelAggregateSelection { target, selection })`, one `Aggregate` per entry named `<function>_<field>` (or `count`). With `group_by`: `Query::ModelGroups` with one `Dimension::Field` per group field and the same aggregates; `limit` and `offset` go on `ModelDimensions` | `{"aggregates": {...}}` or `{"groups": [...]}` |
| `<command>` (a function, per-model mode) | the command's arguments, `fields` when it returns an object | `Query::Command(CommandSelection { target: CommandTarget { subgraph, command_name, arguments }, selection })` | `{"result": ...}` |
| `list_models` (compact) | none | none: the result is prebuilt per role | prebuilt: model names, titles and one-line descriptions |
| `describe_model` (compact) | `model` (enum of the role's models) | none: the result is prebuilt per role and model | prebuilt: the same card as `mokeql://model/{name}` |
| `query` (compact) | `request`: an OpenDD `QueryRequest` | Decoded with `open_dds::query::QueryRequest`'s own serde derive, then checked by a walk (below). `Query::Command` is refused here: commands go through `call_command` | `{"<alias>": {"rows" \| "aggregates" \| "groups": ...}}` |
| `call_command` (compact) | `command` (enum of the role's functions), `arguments`, `fields` | As `<command>` above | `{"result": ...}` |

`where` is a nested object in the shape agents already know from GraphQL: `{"<field>": {"<operator>": value}}`, `{"<relationship>": {...}}`, and the logical keys `_and`, `_or`, `_not`, plus `_is_null` on a field. Operator names are the ones the model's BooleanExpressionType defines for that field. Each maps to the `ComparisonOperator` the planner resolves for it (`Equals` for the equality operator, `Custom(name)` otherwise); the build ticket pins this mapping with a test against `plan/src/filter.rs`, so the JSON Schema and the planner cannot drift. A relationship key becomes `BooleanExpression::Relationship`. `_and`, `_or`, `_not` are fixed names, not read from GraphQL config, so MCP does not depend on `graphqlConfig`.

**Flat equality arguments.** Spec 10 asks for "simple equality filters on common fields" as their own arguments. This ADR picks the fields that are common in a way metadata can see: the fields of the model's unique identifiers and the source fields of its relationships (foreign keys), when the role can see and compare them with equality. A flat argument whose name collides with a fixed argument (`fields`, `where`, `order_by`, `limit`, `offset`, `include`, `args`) is not generated, with a warning; the field is still filterable through `where`. AgentContext may add fields to this set in phase 4. Every other field stays in `where`, because each flat argument adds tokens to `tools/list`, and tool tokens cost an agent more time than the server spends (spec 10 item 9).

**Input schemas** are JSON Schema 2020-12, generated from the same tables the seed uses, so a schema cannot list something the decoder refuses or the reverse. `where`, `order_by` and the relationship selections are `$defs` inside the tool's own schema, limited to what that tool can reach. `include` is one level deep in per-model tools, so a tool's `$defs` never pull in the whole graph; deeper nesting is what compact `query` is for. Compact `query`'s schema is deliberately short: `request` is an object with `version` and `queries`, and its description points to `describe_model`, whose card gives each model's fields, operators and relationships in `QueryRequest` terms. Shipping OpenDD's full `QueryRequest` JSON Schema in `tools/list` would cost more tokens than compact mode saves. Annotations are `readOnlyHint: true`, `openWorldHint: false` on every tool. No `outputSchema` in v1: it is optional, it adds tokens to every `tools/list`, and when present every result MUST conform to it; it can come back with McpConfig if an agent needs it.

**Mode.** `McpSettings` holds `tool_mode` (`auto`, `compact`, `per_model`) and `compact_threshold` (25), defaulting to spec 10 and spec 11's values. `auto` compares the number of models *the role* sees with the threshold, so a role that sees few models of a large graph gets per-model tools. How these settings are set before McpConfig exists (phase 4) is left to the phase 2 slicing ticket, as the map says; until then they are the defaults.

## Guardrails: checked inside the decode

Guardrails come from AgentContext `guardrails` (`maxRows`, `requiredFilters`) and McpConfig `limits` (`defaultRowLimit`, `maxRowLimit`). Neither kind exists before phase 4, so `Limits` is filled from `McpSettings` defaults (50 and 1,000) and has no required filters until then. Its place in the decode is fixed now, so phase 4 only fills the table:

- **`limit`**: absent gives `default_limit`, which the input schema and the description state (`"default": 50`), so the cut is one the agent was told about. Above `max_limit` (the smaller of the model's `maxRows` and McpConfig's `maxRowLimit`) is a tool error naming the maximum, not a silent clamp of a value the agent chose. The schema carries the same `maximum`, so a well-behaved client never sends it. Each `include` has its own limit, checked against its target model's limits.
- **`requiredFilters`**: the seed carries a bitset of required fields. It sets a bit when it decodes a comparison on that field that is a conjunct of the top-level filter: a flat argument, or a comparison reached from the root of `where` through `_and` only. A comparison under `_or` or `_not` does not count, because it does not bound the rows. After the decode, a missing bit is a tool error naming the field.
- **Where `requiredFilters` does not apply**: `get_<model>_by_<key>` (a key equality bounds the result to one row, which is stronger than any required filter), an `include` (its rows are bounded by the parent row through the relationship; only its limit is checked), and commands (AgentContext defines no filters for them).
- **`aggregate_<model>`** obeys `requiredFilters` too; `max_limit` applies to `groups`.
- **Compact `query`** decodes into `QueryRequest` with upstream's own derive, so its guardrails are checked by one walk over the decoded tree before planning (each `ModelTarget` and `RelationshipTarget`: limit, offset, required filters of its model), not during the decode. It is the slower path by design. Both paths call the same `Limits` checks (limit against maximum, required-field bitset), so a guardrail rule is written once.

Guardrails only narrow: they run before the planner, which still applies ModelPermissions filters and TypePermissions to whatever passes (spec 12).

**Errors from a tool call.** A decode error, a guardrail error, a planning error (including a permission error) and an execution error are all `CallToolResult`s with `isError: true` and one text block, `HTTP 200`, not JSON-RPC errors, as 2026-07-28 asks for bad arguments (the research note, section 4). Internal error details follow `ExposeInternalErrors`, as on the other routes. Only an unknown tool or a malformed `tools/call` envelope is `-32602`.

## Writing the result: one pass from `RowSet`

[ADR 0014](0014-serialize-straight-from-rowset.md) (proposed) puts the walk from `RowSet` to bytes in a shared `crates/rowset-writer`, and MCP is the second adapter of its output shape. So:

- ADR 0014's `RootShape` reads a root `RowSet` as many rows, the first row or null, its aggregates, or a command's value. `aggregate_<model>` with `group_by` (a `ModelGroups` query) needs a fifth case, groups; the build ticket of ADR 0014 step 1 or of `aggregate_<model>`, whichever comes second, adds it to the writer. _This adds to ADR 0014's interface._
- Each model and command tool keeps a `default_shape` (all visible fields, no includes), compiled in `Catalog::new`. A call with `fields` or `include` compiles its shape during the decode, from the same tables, at the cost of one small `Vec` per call. Compact `query` compiles its shape from the decoded `QueryRequest`.
- `handle` writes the JSON-RPC envelope and the `CallToolResult` prefix (`{"resultType":"complete","content":[],"structuredContent":{"rows":`) into the response buffer, calls `rowset_writer::write(&mut out, &rowsets, &root_shape)` into that same buffer, and closes the envelope. There is no intermediate `Value`, no second buffer and no re-serialization. The buffer starts at a size `Catalog::new` estimates from the tool's fields and default limit, so it rarely grows more than once.
- `content` is `[]` by default (spec 10 item 8, `structuredOnly`). Whether Paul's own clients read `structuredContent` is still open (the research note, Open question 2); if one does not, the default flips with one setting and nothing else in this design changes. When the text block is turned on (a setting, then McpConfig `response.structuredOnly: false`), the structured bytes, already in the buffer, are copied once more as an escaped JSON string into a text block. That doubles the encode cost, which is why it is off.
- On a write error, the partial bytes are dropped and the call becomes an `isError` result, as ADR 0014 says for each root field.

If `rowset-writer` is not built when the `tools/call` ticket starts, that ticket waits for ADR 0014 step 1 rather than writing a throwaway serializer: a second writer is exactly the duplication ADR 0014 removes.

## The interface with the engine: route, state and middleware
**New, MokeQL-only files** (no notice, no patch-list entry): the crate `crates/mcp`, and `crates/engine/src/mcp_route.rs`, the route file, modelled on `routes/jsonapi.rs`. It holds:

```rust
pub fn get_mcp_route(state: EngineState, cors_allow_origin: &[String], request_body_limit: usize) -> axum::Router {
    let origins = Arc::new(mcp::OriginPolicy::new(cors_allow_origin));
    Router::new()
        .route("/mcp", post(handle_mcp).get(method_not_allowed).delete(method_not_allowed))
        .layer(from_fn_with_state(with_mcp_errors(()), resolve_session))
        .layer(from_fn_with_state(with_mcp_errors(state.clone()), authentication_middleware))
        .layer(from_fn_with_state(origins, origin_middleware))   // calls mcp::check_origin, before auth
        .layer(from_fn(mcp_request_tracing_middleware))
        .layer(TraceLayer::new_for_http())
        .layer(DefaultBodyLimit::max(request_body_limit))
        .with_state(state)
}
```

`handle_mcp` takes `State<EngineState>`, `Extension<Session>`, `HeaderMap` and `Bytes`, and calls `mcp::handle(&state.mcp_catalog, EngineContext { … }, &session, &headers, body)`. `with_mcp_errors` wraps `WithMiddlewareErrorConverter::new(state, mcp::middleware_error_response)`.

The body limit is set on this router itself: `DefaultBodyLimit` in `get_base_routes` covers only the routes built there, and a router merged later in `main.rs` (as JSON:API's is) would otherwise get axum's 2 MB default instead of `--request-body-limit`.

The file is `src/mcp_route.rs`, not spec 09's `src/routes/mcp.rs` (_departs from spec 09's table_): declaring it under `routes` would edit `routes.rs` as well as `lib.rs`. It is not `src/mcp.rs` either, because a module named `mcp` beside the `mcp` crate makes `mcp::…` paths ambiguous in `lib.rs`.

**Edits to upstream files**, each with its notice ([ADR 0012](0012-patch-list-generated-from-notices-in-files.md)):

| File | Lines | What |
|---|---|---|
| `Cargo.toml` (workspace) | 1 | `"crates/mcp",` in `members`; the existing notice's reason grows |
| `crates/engine/Cargo.toml` | 1 | `mcp = { path = "../mcp" }`; the existing notice's reason grows |
| `crates/engine/src/types.rs` | 1 | `pub mcp_catalog: Arc<mcp::Catalog>,` on `EngineState` |
| `crates/engine/src/state.rs` | 2 | `let (mcp_catalog, _mcp_warnings) = mcp::Catalog::new(&resolved_metadata, &mcp::McpSettings::default());` beside `jsonapi::Catalog::new`, and the field in the struct literal |
| `crates/engine/src/lib.rs` | 2 | `mod mcp_route;` and `pub use mcp_route::get_mcp_route;` |
| `crates/engine/bin/engine/main.rs` | 2 | `get_mcp_route` in the `use engine::{…}` list (rustfmt may reflow that statement), and `app = app.merge(get_mcp_route(state.clone(), &server.cors_allow_origin, server.request_body_limit));` after the JSON:API merge |

About nine lines in six files, four of which gain a notice line. `EngineState` is cloned per request (cheap: its heavy fields are `Arc`s), and one more `Arc` adds one reference-count increment per request on every route; the existing benches measure that like anything else.

**Middleware.** `/mcp` runs `authentication_middleware` and `resolve_session`, unchanged, so JWT, webhook and noauth modes and the role header work as on `/graphql` (spec 10, "Auth and roles" item 1; the header is `x-mokeql-role` once ADR 0003's rename is in). Their errors go through `mcp::middleware_error_response`, which writes a JSON-RPC error body with no id and the middleware's status (`401`, `403`, `400`); this one function is where `WWW-Authenticate: Bearer resource_metadata="…"` is added when Protected Resource Metadata lands in phase 4.

`/mcp` does **not** run `plugins_middleware`. _This contradicts spec 09's table and ADR 0006 ("behind the same authentication, session and plugin middleware as `/graphql`"), and is flagged for Paul._ That middleware parses every request body as a GraphQL `RawRequest` when a pre-parse plugin is configured (`plugins/pre-parse-plugin/src/execute.rs` line 314, from `engine/src/middleware.rs` line 143), so every MCP call would fail on an engine with a pre-parse plugin, and it collects every response body again even with no plugin (ADR 0014, "Streamed, chunked bodies"). JSON:API does not run it either. The plugins that work on NDC requests and responses (pre-NDC-request, pre-NDC-response) do apply, because they run inside `execute`, which MCP calls with the engine's `plugin_configs`. A pre-parse or pre-response hook for MCP would need its own request shape and is not in v1.

**Forwarded headers.** `plan_query_request` and `resolve_ndc_query_execution` take the request headers (for `argumentPresets` and forwarded headers). JSON:API passes the real headers to the planner and an empty map to `resolve_ndc_query_execution` (a TODO, `jsonapi/src/handler.rs` line 130). MCP passes the request's headers to both, with `Authorization` and the MCP headers removed, because forwarding the client's bearer token to a connector is token passthrough, which 2026-07-28 forbids (the research note, Consequences item 11). So a `DataConnectorLink` whose `argumentPresets` forward `Authorization` gets it on `/graphql` and not on `/mcp`; `Catalog::new` warns when it sees one. Rejecting such metadata outright was the research note's other option; a warning keeps one metadata file working on both routes.

**`Origin`.** 2026-07-28 says a server MUST answer `403` to a present, invalid `Origin`. `origin_middleware` runs `mcp::check_origin` before authentication: a request with no `Origin` (every non-browser agent) passes; a present `Origin` must be in the engine's `--cors-allow-origin` list when that list is non-empty, and otherwise must be a loopback origin (`localhost`, `127.0.0.1`, `[::1]`, any port). This is separate from the engine's CORS layer: with `--enable-cors` and no list, CORS allows every origin, while `/mcp` still allows only loopback. That fits the first users, Paul's own local agents and IDE ([#38](https://github.com/pyowell/mokeql/issues/38)), and blocks a web page from driving a local engine.

## The request path, in order

1. axum routes `POST /mcp`; GET and DELETE get `405`. The body is capped at `--request-body-limit`, as for `/graphql`.
2. `Origin` (`403`), before authentication.
3. Authentication and session resolution (unchanged upstream middleware).
4. `MCP-Protocol-Version` and `Mcp-Method` present (`400`, `-32020`); version supported (`400`, `-32022`, with `data.supported` and `data.requested`).
5. Decode the body once with the decoder `Mcp-Method` (and `Mcp-Name`) select: `-32700` on bad JSON, `-32600` on a batch, a `null` id or a missing `jsonrpc`; `400` for both. `params._meta` must carry `protocolVersion` equal to the header and `clientCapabilities` (`400`, `-32602`). Body `method` and `params.name` or `params.uri` must equal the headers (`400`, `-32020`).
6. A notification (no id): `202`, no body. `notifications/cancelled` is ignored on HTTP.
7. Dispatch. Lists and `resources/read`: prebuilt bytes (a missing resource is `-32602`). `list_models` and `describe_model`: prebuilt bytes. Other tools: plan, execute, write. An unknown method (including `initialize` and `ping`): `404`, `-32601`, with the supported versions in `data`.
8. Reply `200`, `application/json`, exact `Content-Length`. SSE is never used in v1: no tool streams progress yet.

Steps 2, 4 and 5 read only borrowed `&str` and `&RawValue` from the request; nothing in them allocates except the error paths. Each step from 4 on is inside the MCP layer's span, with child spans for decode, plan, execute and write, so the stage budget of spec 02 ("MCP layer") is measurable per step.

## Tests and measurement

- **Offline, at the internal seams** (run by `cargo xtask offline`): catalog snapshots per fixture role (tools, schemas, byte sizes); decode tests, arguments in, expected `QueryRequest` out; guardrail tests (limit, `_or` does not satisfy a required filter); and one invariant test: **for every role and every tool in the catalog, a minimal call decodes and `plan_query_request` accepts it**. That test is what keeps discovery from listing anything the role cannot call.
- **Offline, at the external seam**: `check_origin` (`403`) and `handle` with fixture metadata and a fixed session, for every status rule above (`400`, `404`, `202`), plus one engine-side test of the route for `405` and the body limit, since rmcp's client never sends a bad request.
- **rmcp conformance** with `ClientLifecycleMode::Discover`: discover and the lists offline; `tools/call` against the custom connector, which needs the Docker services and joins `NEEDS_SERVICES`.
- **Instruction-count gate**: `iai_mcp_tools_list` (validate, then write a prebuilt body) and `iai_mcp_decode` (decode the reference tool call into a `QueryRequest`) join `cargo xtask bench-gate`.
- **End to end**: MCP twins of the latency harness's GraphQL requests, starting with the reference query, compared with their GraphQL twins at p50 and p99. The destination says `tools/call` must be no slower than the same query on `/graphql`; this is the number that checks it.

## Considered options

- **A generic JSON Schema validator over a `serde_json::Value` of the arguments, then a mapping.** Two walks, a `Value` tree per call, and a validator whose rules can drift from the mapping. Spec 10 item 2 rules it out, and the seed design gets the same checks for free.
- **A Rust struct per tool, generated at build time.** Tools come from runtime metadata; this would need code generation per deployment.
- **Arguments as an OpenDD `QueryRequest` in every tool.** It is what compact `query` takes, but it is verbose for agents and not usable as command-line options (spec 10, "Arguments that work as CLI options").
- **Going through `jsonapi`'s catalog and parser.** JSON:API's catalog has no tool tables, descriptions or limits, and its parser reads URL query strings. Reusing it would tie MCP to a frontend that is off the north star's path. The two catalogs share only the `by_role` permission rules; MCP keeps its own, stricter copy (see "TypePermissions"), pinned by the invariant test.
- **`crates/mcp` owning the whole router, middleware included.** `authentication_middleware` takes `EngineState` and lives in `engine`, so the crate would depend on `engine`, a cycle. The route file in `engine` is the thin adapter instead.
- **Behind `plugins_middleware`, as spec 09 and ADR 0006 say.** Rejected above: it breaks with a pre-parse plugin and re-buffers every response.
- **A per-request `cursor` with pages.** Pages need a server-chosen size and opaque cursors for lists that fit in one reply; added only if a role's list outgrows that.

## Consequences

- The first phase 2 build tickets are: the catalog and discover/list methods with the route and protocol checks (offline-testable end to end); the compiled per-model tools and guardrail hooks; compact mode; `tools/call` execution and output (after ADR 0014 step 1); resources. Each lands behind the interface above, so they can be built in parallel once the catalog type exists.
- Spec 10 item 1 and ADR 0007 still say `initialize`; under 2026-07-28 that is `server/discover`. If Paul chooses dual-era on [#29](https://github.com/pyowell/mokeql/issues/29), `RoleCatalog` gains a legacy `initialize` body and legacy list bodies (without `resultType`, `ttlMs` and `cacheScope`), the decode chooses the era from the request (an `initialize` method or missing headers), and nothing outside the crate changes.
- "Compiled tool", "output shape" (from ADR 0014), "flat argument" and "dual-era" become terms once built; the build ticket adds them to `CONTEXT.md`.
- Spec 09's table and ADR 0006 say `/mcp` sits behind the same plugin middleware as `/graphql`; this ADR leaves the pre-parse and pre-response hooks off `/mcp`. Paul can keep that or ask for an MCP-shaped plugin hook.
- Choices an agent or operator will notice, each technical and each Paul can overrule: which fields get flat equality arguments (keys and foreign keys); a `limit` above the maximum is an error, not a clamp; `Origin` defaults to loopback only; `Authorization` is never forwarded from `/mcp` to connectors (a warning, not a load error); no `outputSchema` in v1; an unknown role gets an empty catalog.
- Models whose types use rules-based authorization are absent from the MCP catalog, as from GraphQL and JSON:API. If MokeQL metadata uses rules-based permissions, per-role discovery needs a different source than `by_role`; that is a later decision.

## Notes as built

- [As built: crates/mcp, the /mcp route and the prebuilt catalog](0016/as-built/95-mcp-route-and-catalog.md)
- [As built: the per-model tools of each role](0016/as-built/96-per-model-tool-catalog.md)
- [As built: the decoders of the row tools](0016/as-built/97-row-tool-decoders.md)
- [As built: the context resources of each role, mokeql://schema and the model cards](0016/as-built/101-context-resources.md)
- [As built: tools/call for the row tools](0016/as-built/98-tools-call-rows.md)
- [As built: the function tools](0016/as-built/100-command-tools.md)
- [As built: aggregate_<model>, its decoder and the groups root case of rowset-writer](0016/as-built/99-aggregate-tool.md)
- [As built: compact mode, list_models, describe_model, query and call_command](0016/as-built/102-compact-mode.md)
- [As built: the request envelope and a tool call's arguments read in one pass](0016/as-built/127-one-pass-request-envelope.md)
- [As built: dual-era /mcp, a 2025-11-25 client answered statelessly beside 2026-07-28](0016/as-built/106-client-era.md)
- [As built: the mcpfs compatibility test, /mcp mounted as files for two roles in each tool mode](0016/as-built/107-mcpfs.md)
- [As built: top-level argument descriptions for query and aggregate tools](0016/as-built/190-argument-descriptions.md)
