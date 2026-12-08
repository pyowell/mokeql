# As built: compact mode, list_models, describe_model, query and call_command

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md), ticket [#102](https://github.com/pyowell/mokeql/issues/102): the four compact rows of the tool table, end to end. A role in compact mode (`tool_mode: compact`, or `auto` with more models than `compact_threshold`, 25) lists `list_models`, `describe_model`, `query` and, when it can call a function, `call_command`, in place of per-model tools. The settings stay in-process (`McpSettings`) until McpConfig.

## What was built

- **The catalog** (`crates/mcp/src/compact.rs`). `Catalog::new` builds each role's resources first, then either the per-model tools or `compact::compile`, which writes the role's `tools/list` entries and compiles four `CompiledTool` variants:
  - `ListModels(Bytes)`: the whole `CallToolResult`, prebuilt. A Markdown text block: the subgraph (once, when every model shares one), one line per model (its name and the card's one-line description; models have no titles before phase 4) and, under "Functions", each callable function with its argument names and types, its return type and the fields of an object result.
  - `DescribeModel`: one prebuilt `CallToolResult` per model the role sees, its text the same Markdown as that model's `mokeql://model/{name}` card (`cards.rs` writes both from the one text), keyed by model name.
  - `CompactQuery(QueryTables)`: per model the role sees, keyed by `Qualified<ModelName>`: its visible fields (an `IndexSet`, whose indexes are the required-filter bit set's), its relationships to models the role sees (target and array or object) and its `Limits`.
  - `CallCommand`: the role's functions by OpenDD command name, each the same `CommandTool` the per-model `<command>` tool compiles (#100).
- **The decoders** (`crates/mcp/src/decode_compact.rs`, a child of `decode.rs`). `CompiledTool::decode` now returns `Decoded`: `Call` (one query and its shape, as before), `Queries` (compact `query`: the request and one output per alias) or `Prebuilt` (the bytes of `list_models` and `describe_model`).
  - `list_models` takes no argument; `describe_model` takes `model`. An unknown model is an `isError` result naming the models, or pointing to `list_models` past the threshold.
  - `call_command` takes `command`, `arguments` and `fields` in any order: before `command` is known, `arguments` and `fields` are kept as `RawValue` and read once it is, with #100's own `CommandArguments`, `FieldsSeed` and `CommandTool::call`. The request, shape and `ProcessResponseAs` are the per-model function tool's, byte for byte.
  - `query` takes `request`, decoded with upstream's `QueryRequest` derive. `QueryTables::check` then walks it once, before planning. For every query: the model must be one the role sees; a `ModelTarget` or array `RelationshipTarget` with no `limit` gets the default, and a limit over the maximum is refused at any depth (the `Limits::limit` the per-model tools call); the required filters of a root model must be compared by a top-level conjunct (the same `check_required_filters` and bit set, conjuncts reached through `and` only); every field and relationship must be visible; a field takes no sub-selection; a relationship needs one. `modelGroups` gets the default limit on its dimensions. `Query::Command` is refused ("call it with call_command"). Errors name the alias: ``query `artists`: limit 1001 is over the maximum of 1000``.
  - The walk compiles each query's output shape from its selection: `RootShape::Rows` (Many) with `FieldSource::Relationship` (Many or One) nested as deep as the request goes and `FieldSource::Aggregates` for a relationship aggregate; `RootShape::Aggregates` for `modelAggregate`; `RootShape::Groups` (#99's `group_key`/`aggregates`) for `modelGroups`.
- **The call** (`call.rs`). `Prebuilt` is written around the request id. `Queries` is planned once (`ExecutionPlan::Queries`, one entry per alias), every entry executed concurrently, and written as `{"<alias>": {"rows" | "aggregates" | "groups": ...}, ...}` in the request's alias order, each through `rowset_writer::write_response_to` with its own shape. The reply buffer is sized at `COMPACT_ROW_BYTES` (256) per root row the connector returned, summed over the queries.

## Choices the ticket left open

- **Enums only up to the threshold.** ADR 0016's table makes `describe_model`'s `model` and `call_command`'s `command` enums of the role's models and functions. An enum grows with the model count, which is what compact mode exists to avoid, and the ticket asks for `tools/list` bytes that do not grow. So each is an enum while the role has at most `compact_threshold` of them (a role forced into compact mode below the threshold), and a plain string pointing to `list_models` above it. Either way an unknown name is refused with the same message. Paul can overrule this.
- **`call_command` is listed only for a role that can call a function**, so a role without one sees three tools, not a tool whose every call fails.
- **`list_models` also lists the functions**, with their arguments, return type and result fields: past the threshold `call_command`'s `command` is no enum, so this is where an agent finds them.
- **`list_models` and `describe_model` return Markdown text**, no `structuredContent`: the card is the resource's Markdown, and an agent reads both as text.
- **`call_command`'s `command` is the OpenDD command name** (`get_actor_by_id`), the name `QueryRequest` uses, not the per-model tool's snake_case name; for the fixtures they are the same.
- **Four `CompiledTool` variants, not ADR 0016's sketch** (`Prebuilt(Bytes)` for both prebuilt tools, `Command` reused for `call_command`): `ListModels(Bytes)`, `DescribeModel` (one result per model, chosen by an argument), `CompactQuery` and `CallCommand` (a table of `CommandTool`s, chosen by `command`). `describe_model` and `call_command` pick among many results or tools, which one `Prebuilt` or one `Command` cannot hold. `compact.rs` writes their `tools/list` entries, so `schema.rs` only marks the four as unreachable in its per-model match.
- **No offset rule.** ADR 0016 lists offset among the walk's checks; `Limits` has no offset rule for the per-model tools either, so an offset is passed through as given and that line of the walk holds trivially.
- **Models are named by name alone in `describe_model`**, as in `mokeql://model/{name}` (#101): two models of one name in different subgraphs get one card. `list_models` and `query` name the subgraph.
- **The 10% check is a bench of its own, `mcp_tools_list_presets`, run by hand.** The ticket names `iai_mcp_tools_list`, which is in the pull-request gate; its setup resolving the 2,000-model preset under valgrind takes minutes, so the presets run as a separate target that is not named `iai_*` (spec 14, "Expensive checks run on demand"). For the same reason the 2,000-model snapshot test is ignored in debug builds, so `cargo xtask offline` runs 50 and 500; it was run once in release (below). The snapshot is its own file, `compact_tools_list_sizes`, beside `tool_catalog.rs`'s catalog-size snapshots.
- **The `query` description carries a one-line example** `QueryRequest` (two levels, a filter and an order) and the limits, and its schema only `version` and `queries`, as ADR 0016's "Input schemas" asks.

## Tests

- `crates/mcp/src/decode_compact_tests.rs` (9 tests, offline):
  - The MCP twin of `artists_albums_tracks` (two levels of array relationships) decodes with the default limit on each relationship, its nested shape, and plans.
  - Several queries keep their aliases, order and kinds (rows with an object relationship, `modelAggregate`, `modelGroups` with its default limit).
  - A limit over the maximum is refused at the root, one level and two levels down, on `modelGroups` and on `modelAggregate`; the limits follow the settings.
  - A hand-filled required filter: satisfied by a comparison, nested `and`s and `isNull`; refused when missing, under `or`, `not` or a relationship predicate; not applied below a relationship.
  - What a role cannot see (another model, a relationship to a model it cannot read, another subgraph, an unknown field or relationship) and malformed requests (an empty selection, a relationship without one, a field with one, a command, no queries, unknown arguments) are refused with messages naming what is allowed.
  - The invariant: a minimal `query` (one field, and the model's required arguments) of every model of every role of three fixtures decodes and plans.
  - `describe_model` returns each model's card, equal to its resource's text, and `list_models` names each; unknown models are refused with the enum's names or, past the threshold, a pointer to `list_models`.
  - `call_command` decodes to the per-model function tool's request and shape in every member order; procedures, unknown arguments, a missing required argument, `fields` on a scalar function (before and after `command`), a repeated `command` and another role's functions are refused.
- `crates/mcp/tests/compact_mode.rs` (6 tests offline, one in release builds only): which tools each mode lists on chinook (and `auto` per role), the chinook `admin` compact `tools/list` snapshot (`chinook_admin_compact_tools`), the per-model list of the 500-model preset, `list_models`/`describe_model`/an `isError` `query` through `mcp::handle`, and the catalog-size snapshot `compact_tools_list_sizes` written by the 50-, 500- and 2,000-model light presets (10 roles) alike.
- `crates/engine/tests/mcp_compact.rs` (Docker services, joins `NEEDS_SERVICES`): an engine whose catalog is built in compact mode; rmcp's Discover client calls `query` with the twin of `artists_albums_tracks` plus a second query (albums with their artist) and the result equals `{"artists": {"rows": <GraphQL Artist>}, "albums": {"rows": <GraphQL Album>}}` from one GraphQL request with the same token; `call_command` of `get_actor_by_id` (with `command` last) and `get_latest_actor_id` equal their GraphQL twins.

## Changed expectations

- `tool_catalog.rs`, `tool_mode_and_the_compact_threshold`: a role in compact mode listed no tools until this ticket; it now lists three on chinook (`admin` past a threshold of 3, and every role with `ToolMode::Compact`).
- Doc comments that said compact mode lists no tools (`context_resources.rs`, `benches/catalog_build.rs`).

## Measured

On boat `large` sandboxes, once each, by hand.

**`tools/list` bytes in compact mode** (`compact_tools_list_sizes`, the reply body for each of the 10 roles of the light presets): 2,469 bytes for every role on 50, 500 and 2,000 models. The three presets write one snapshot, so a byte that grows with the model count fails the test. The 2,000-model test took 28.4 s in release, almost all of it resolving the metadata. The 50- and 500-model tests run in `cargo xtask offline`.

**`mcp_tools_list_presets`** (instructions of one compact `tools/list` for `role01`, iai-callgrind):

| Preset (light, 10 roles) | Instructions | vs. 50 models |
| --- | ---: | ---: |
| 50 models | 9,265 | |
| 500 models | 9,250 | -0.16% |
| 2,000 models | 9,258 | -0.08% |

The 2,000-model count is within 10% of the 50-model one, as the ticket asks. The prebuilt body is sent as its own chunk, so the count is the MCP layer's fixed cost. The whole run took 57 minutes, almost all of it the 2,000-model setup under valgrind, which is why the target is not in the gate. These counts were taken before the bench passed the session through a boxed closure (so that its source does not name the session's crate). That change moves the same session and the same request into one indirect call.

**Tests.** All `mcp` tests (105, offline) pass. With the Docker services, the four MCP engine test binaries (`mcp_compact`, `mcp_tools_call`, `mcp_command_tools`, `mcp_aggregate_call`, eight tests) pass.
