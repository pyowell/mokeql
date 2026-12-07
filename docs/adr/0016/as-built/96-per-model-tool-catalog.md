# As built: the per-model tools of each role

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md), ticket [#96](https://github.com/pyowell/mokeql/issues/96): which models, fields, relationships and functions a role sees; the compiled tables of each tool; their JSON Schema 2020-12 input schemas; and the prebuilt `tools/list` per role. Decoding and calling a tool come with #97 and later: until then `tools/call` on a listed tool answers `-32602` "Tool calls are not served yet" (an unlisted one still gets "Unknown tool").

## What was built

- **Visibility** (`visibility.rs`), the one place these rules live, in two steps. `selectable_models(metadata, role)` keeps the models with a select permission for the role, a source, and an object type with output permissions for the role (rules-based-only types have none in `by_role`, so they are left out). `role_view` then builds, per selectable model, the visible scalar fields (`allowed_fields`), their comparison operators and equality operator (from the boolean expression type and the source's field mappings), the orderable fields, the relationships whose target model the role may also select from, and the model arguments the role's permissions do not preset. Functions need `allow_execution`, a function (never a procedure) source, and, for an object output, an output type the role sees. `Catalog::new` counts the selectable models first, so a role in compact mode never builds the rest.
- **Tables** (`tools.rs`): `CompiledTool` is `Query`, `GetByKey`, `Aggregate` or `Command`. A model's `ModelTables` hold its `FieldTable`, `FilterTable` (per comparable field: its operators and equality operator; logical operators on or off), orderable fields as a bit set, and `Limits` (default and maximum limit from the settings, required filters empty until a ticket sets them). A `ModelTool` adds `FlatArgs`, an `IncludeTable` (each visible relationship: array or object, and the target's tables), an `ArgTable` and its unique keys. `AggregateTool` adds the functions the model's aggregate expression allows. `CommandTool` holds the arguments and, for an object output, the output `FieldTable`.
- **Tools per model**, in metadata order: `query_<model>`; `get_<model>_by_<key>` for each unique identifier whose fields the role sees with equality (fields of a key joined by `_and_`); `aggregate_<model>` when the model has an aggregate expression. Then one `<command>` tool per visible function. Names are snake_case of the OpenDD name; a name over 128 characters, or a second tool with the same name, is left out with a warning.
- **Schemas** (`schema.rs`), written straight to bytes from the same tables: `fields`, `where` (`$ref` to `#/$defs/where`), `order_by`, `limit` (`minimum` 0, `maximum` and `default` from the settings), `offset`, `include`, `args`, and the flat equality arguments; `get_*` takes its key arguments (required), `fields` and `include`; `aggregate_*` takes `aggregates`, `where`, `group_by`, `limit` and `offset`; a function takes its arguments (required when not nullable) and `fields` for an object output. `additionalProperties: false` everywhere. `$defs` hold only what the tool reaches: `where` for the model, `<Model>_where` for each comparable relationship's target and each array include (one level: the target's `where` has no relationships; numbered when two targets of different subgraphs share a name), and one `<Type>_cmp` per scalar type's operators, shared between fields. Every entry has `annotations: {"readOnlyHint": true, "openWorldHint": false}` and no `outputSchema`.
- **Descriptions** are the metadata's (the model's on `query_*`, the command's on a function), cut to `max_description_chars` on a character boundary with a `DescriptionCut` warning; a model without one gets a short generated sentence.
- **Tool mode**: `PerModel` always compiles, `Compact` never, `Auto` compiles when the role's selectable models are at most `compact_threshold`. A role that does not compile lists no tools until compact mode (#102).
- **Warnings**: `ToolNameClash`, `ToolNameTooLong`, `ArgumentNameClash` (a flat or key argument whose name is a fixed argument or taken; the flat argument or the `get_*` tool is left out, the field stays filterable through `where`) and `DescriptionCut`.
- **The reply** is now three chunks: `{"jsonrpc":"2.0","id":<id>,"result":`, the prebuilt body as a `Bytes` (a reference count, no copy), and `}`, with an exact size hint, `Content-Length` and `ETag`. Copying a body of tens of KB into one buffer per request would have cost the instruction gate.
- **Build cost**: a model's tools and their `tools/list` entries are built once per distinct view of the model (its visible fields, its relationships with each target's visible fields, its unpreset arguments) and reused by every other role with the same view; name checks and role-specific warnings are still per role.

## Choices the ADR left open

- **Names.** Tool names, flat argument names and key argument names are snake_case (`TrackId_opendd` → `track_id_opendd`, `ArtistByID` → `artist_by_id`). Field names inside `fields`, `where`, `order_by`, `group_by` and `include` stay verbatim, as GraphQL and JSON:API show them, so a decoder maps them without a table.
- **Flat equality arguments** are the unique-identifier fields and the source fields of the model's relationships that `where` compares with an equality operator. The source fields are those of every relationship of the object type, not only those whose target the role sees: the field itself is visible. A flat argument is also not generated under the names `aggregates` and `group_by`, reserved for every per-model tool.
- **Includes** are written inline in the `include` property, not as `$defs`: each relationship takes `fields`, and an array relationship also `where` (the target's `<Model>_where`), `order_by`, `limit` and `offset`. Include `fields` and `order_by` carry no description. These two choices bring chinook to the 2 KB target.
- **Fields** are the scalar fields of the object type (scalars and lists of scalars). Nested object fields are left out of the tools for now, and relationships of commands are not included.
- **Order by** reads the model's v1 order-by expression, falling back to the `graphql_api` order-by expression when the model has none of its own (the `ModelOrderBy` type of metadata-resolve is not public).
- **Type keys** of a custom scalar come from its representation for the model's connector: `Int64` and `BigInteger` are `["integer","string"]`, `BigDecimal` is `["number","string"]`, an enum is a string with `enum`, JSON and geometry types take anything.
- **The relationship-heavy fixture** is the JSON:API golden tests' metadata (`crates/jsonapi/tests/static/metadata.json`); aggregates use the engine's `aggregates/root_field/simple_select` metadata.
- **Dev-dependencies.** `crates/mcp` dev-depends on `engine` and `synthetic-supergraph` for the `catalog_build` bench (it times `engine::build_state` on the same metadata) and the snapshot tests. The ADR's rmcp note still holds: rmcp stays on `engine`. `http-body` (already in the lock file through hyper) is a direct dependency for the chunked reply's `Body`; it is not in the workspace table, which is an upstream file.
- **`CONTEXT.md`.** The ADR says the build ticket adds "compiled tool" and "flat argument" there. This ticket's brief keeps shared docs to index lines, so the terms are defined here and left for whoever edits `CONTEXT.md`.

## Tests

- `crates/mcp/tests/tool_catalog.rs` (12 tests, offline): catalog-size snapshots per role for chinook (the workload metadata), the relationship-heavy fixture (with its warnings, none) and aggregates; the full chinook `admin` `tools/list` and the `aggregate_invoice` entry as snapshots; every `$ref` resolves inside its own tool; a role that sees `Tracks` but not `Albums` lists no `Album` include or relationship filter; a hidden field (`Artist.Name` for `user`) is absent from `fields`, `where`, `order_by` and the include; functions follow `allow_execution` and procedures never appear; each tool mode, and `auto` on both sides of `compact_threshold`; limits from the settings; a description cut inside multi-byte characters; flat and key arguments.
- `crates/mcp/tests/request_path.rs`: the lists test now expects a non-empty `tools/list` (renamed `the_lists_are_complete_and_private`); the per-role test expects different tool lists per role.
- `crates/engine/tests/mcp_route.rs`: rmcp's Discover client lists the eight chinook tools through the route, with their annotations and an object `inputSchema`; the body-limit test expects an array instead of `[]`.
- Not covered by its own test: the flat-argument name clash (no fixture has one; the relationship-heavy fixture's warning snapshot is empty).

## Measured

On boat `large`.

**`tools/list` size** (the `result` body, bytes):

| Metadata | Role | Tools | `tools/list` | Per tool |
| --- | --- | ---: | ---: | ---: |
| chinook | `admin` | 8 | 16,384 | **2,048** |
| chinook | `user` | 8 | 16,384 | **2,048** |
| relationship-heavy | `admin` | 41 | 53,563 | 1,306 |
| aggregates | `admin` | 3 | 2,875 | 958 |

Chinook meets the 2 KB average exactly, with no headroom: one more property per tool goes over. The next saving is `title` (about 20 bytes a tool).

**Catalog build** at 500 models and 10 roles (`catalog_build`, criterion, mean):

| Preset | `Catalog::new` (`auto`) | `Catalog::new` (`per_model`) | `engine::build_state` |
| --- | ---: | ---: | ---: |
| heavy | 1.31 ms | 44.7 ms | 74.6 ms |
| light | 1.25 ms | 44.0 ms | 65.8 ms |

Under `auto`, every role is above `compact_threshold` (25), so only the selectable models are counted. Forced `per_model`, both presets are under 50 ms and under `build_state`. Most of that time is compiling and writing the schemas of each distinct model view; before the cross-role reuse it was 83.2 ms (heavy) and 82.8 ms (light), longer than `build_state`, and building the full views of all ten roles is about 5 ms of it.

**`iai_mcp_tools_list`**: 9,926 instructions, against 9,880 for #95's empty list (+0.5%, inside the gate's 3%). `admin` on the jsonapi metadata now lists 41 tools; the body is sent as its own chunk, so its size does not show in the count.
