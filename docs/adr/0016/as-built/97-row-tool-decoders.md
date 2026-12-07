# As built: the decoders of the row tools

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md), ticket [#97](https://github.com/pyowell/mokeql/issues/97): `CompiledTool::decode` for `query_<model>` and `get_<model>_by_<key>`, from the argument bytes straight into a `QueryRequest` and its output shape, with the guardrails. Pure and offline; executing the call and writing its result is #98.

## What was built

- **The decoder** (`crates/mcp/src/decode.rs`). `CompiledTool::decode(&self, args: &[u8]) -> Result<DecodedCall, ToolError>` runs one `serde_json::Deserializer` over the bytes through a tree of `DeserializeSeed`s built from the tool's tables: the arguments object, `fields`, `where` (and `_and`/`_or` lists, one field's comparisons, a relationship's predicate), `order_by` and its elements, `limit`/`offset`, `include` and each include's selection, `args`, and literal values. Each name is looked up in the tables as it is read. Map keys and names are borrowed from the input unless they hold escapes. The only `serde_json::Value`s are the literal values that go into `Value::Literal`. `DecodedCall` is the request (one `Query::Model` under the alias `tool`) and an `Arc<RootShape>` for `rowset-writer`: `Rows`, `Many` for `query_*` and `One` for `get_*`.
- **Output shapes.** Each `ModelTool` holds two precompiled default shapes (all visible fields, many rows and one row). A call that names neither `fields` nor `include` takes one of them by reference count. Any other call compiles its shape from the same tables. A field's key is its name, which is also its alias in the request and so the column the planner names. An include is a `FieldSource::Relationship` read from the column named after the relationship.
- **One rule for JSON types.** `tools::ValueType` (any, boolean, integer, number, string, integer-or-string, number-or-string, enum, object, list) is compiled once per field, operator argument and model argument from the type and the connector's scalar representation. `schema.rs` writes its `type` keys from it. The decoder checks each literal against it. The schema bytes did not change: the #96 snapshots pass as they were.
- **Operators.** Each comparable field's operators are compiled with what the planner gets. The operator that the connector maps to its equality operator becomes `ComparisonOperator::Equals`, and every other operator becomes `Custom(name)`. This is the reverse of `operator_reverse_lookup` in `plan/src/filter.rs`. `_is_null: true` is `IsNull`, `false` is `Not(IsNull)`. A relationship key is `BooleanExpression::Relationship` with the target's predicate.
- **Guardrails, written once.** `Limits::limit` and `Limits::check_required_filters` (`tools.rs`) hold the rules; the root and every include call them. An absent `limit` takes `default_limit`. A `limit` over `max_limit` is an error that names the maximum. An array include takes its target's default limit and is checked against its target's maximum. An object include has no limit. Required filters (`Limits::required_filters`, empty until phase 4) are a bit set. A comparison sets its field's bit only when it is a top-level conjunct: a flat argument, a comparison at the root of `where`, or one reached from the root through `_and`. `_is_null: true` sets it; `_is_null: false` does not, since it does not bound the rows. `_or`, `_not`, relationship predicates and includes never set a bit. They are checked on `query_*` only. `get_*` filters with `Equals` on every key field (each one required) and takes `limit: Some(1)`.
- **`get_*` takes the model's arguments.** A model with arguments gets `args` on its `get_*` tools too (schema and decoder), required when one of the arguments is; the #96 schema left it out, so such a `get_*` could not be called. The query and get schemas share one writer for `args`.
- **Errors name the allowed values**: unknown argument (the tool's arguments in schema order), unknown field, operator (with `_is_null`), `where` key, include, include argument, model argument, sort field or direction; a value of the wrong JSON type ("operator `_eq_opendd` of `AlbumId` in `where` takes an integer, not a string"); a negative or non-integer `limit`/`offset`; a missing key or required model argument; a name given twice. Messages from inside the decode end with serde_json's ` at line 1 column N`.
- **A hidden seam for the benches.** `Catalog::decode_call(role, tool, args)` is `#[doc(hidden)]`, because benches are separate crates and cannot reach the private seam. `handle` still answers `tools/call` with "not served yet" until #98.

## Choices the ADR left open

- **How the filter is assembled.** The top-level conjuncts are the `where` conjuncts and the flat arguments, in the order the call gives them. With no conjuncts there is no filter. One conjunct is the filter itself. With more, the filter is `And` of them. The same rule applies to `get_*`, so a one-field key is a bare `Equals`, not `And([Equals])` as the ADR's table writes it. The planner treats both the same.
- **A field's object in `where`** may name several operators: each one is a conjunct. `{}`, as a whole `where` or as a field's object, adds nothing. `_and: []` is `And([])` (true), as in GraphQL.
- **What the schema leaves out, the decoder refuses.** It takes `where` only when the schema lists it (the model has comparable fields, or a relationship whose target has some), `order_by` only with orderable fields, `fields` only with visible fields, and `args` only when the model has arguments. Inside an include, `where`/`order_by`/`limit`/`offset` are accepted only for array relationships. `_and`/`_or`/`_not` need the model's logical operators.
- **`null` is refused** unless the type takes any value, because the schemas never list `null`. A nullable model argument may be left out but not given as `null`.
- **`fields`** keeps the order of the call and drops repeats; includes follow the fields in the order the call gives them.
- **Aggregates and commands** return the tool error "calls of this tool are not served yet" until their tickets add their decoders.
- **Dependencies.** `rowset-writer` is a dependency (the shape types). `plan` is a dev-dependency only, for the planning tests.
- **`CommandTool.data_connector`** is gone: the command's argument types are compiled into `ValueType`s, so nothing reads it.

## For #98

The planner reads the role from the session variables (`x-mokeql-role`), not from `Session::role`: role-based permissions become authorization rules on that variable. A `Session` whose variables lack the role cannot select anything. The engine's session resolution fills in the role. The tests here build their sessions the same way.

## Tests

`crates/mcp/src/decode_tests.rs`, 18 tests, all in `cargo xtask offline`. They use the chinook workload metadata (roles `admin`, `user` and six relationship-filter roles), the JSON:API golden tests' metadata (19 models, 30 relationships, roles `admin`, `user_1`, `user_2`), and the engine's `select_with_args` fixture (a model with a required argument).

- Decode tests, arguments in and a hand-written `QueryRequest` out: no arguments; every query argument together; each operator kind (equality, custom, `_is_null` both ways, two operators on one field, empty `where`); `_and`/`_or`/`_not` nesting and a relationship predicate; flat arguments in call order; `get_*` with and without `fields`/`include`; default include limits for array and object includes; model arguments, on `query_*` and `get_*`. Shapes are checked by their keys and cardinality, and the default shape by pointer.
- The mapping pin: `Equals` from `_eq_opendd` (mapped to the connector's `_eq`) and from `_eq` plans to the same `ExecutionPlan` (compared by `Debug`) as `Custom` with that operator's name.
- Errors: 20 cases, each checking that the message names the allowed values, plus names given twice, trailing bytes and escaped names.
- Guardrails: a limit over the maximum (root and include); a hand-filled table with other limits and an include target with its own; a hand-filled required filter on `Albums.ArtistId`, met by a flat argument, a root comparison, `_and` (also nested) and `_is_null: true`, and not met by `_is_null: false`, `_or`, `_or` inside `_and`, `_not`, a relationship predicate, an include's `where` or an empty comparison; `get_*` and includes ignore required filters.
- Schema-generated calls: for every role and every query and get tool of the three fixtures, calls built from the tool's own `tools/list` schema. One call per field enum value, sort field and direction, `where` key and operator (each operator of each `*_cmp` def, each relationship and its target's operators, `_and`/`_or`/`_not`), include with each of its arguments, flat argument, and the default and maximum of `limit`. Each must decode, and `plan_query_request` must accept it (more than 500 calls, asserted).
- **The invariant test**: for every role and every query and get tool of chinook, the relationship-heavy fixture and the model-arguments fixture, a minimal call (no arguments, or only the key fields or required model arguments) decodes and `plan_query_request` accepts it.
- The reference call decodes to the reference query and plans.

## Measured

On a boat `large` sandbox. The reference call is the MCP twin of `albums_artist_50`: `query_albums` as `admin` with `{"fields":["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}}`.

| Bench | Result |
| --- | ---: |
| `decode` (criterion, `mcp_decode/albums_artist_50`) | **1.47 µs** mean (1.42 to 1.52 µs) |
| `iai_mcp_decode` (in `cargo xtask bench-gate`) | 21,726 instructions |
| `iai_mcp_tools_list` (unchanged path) | 9,522 instructions |
| `catalog_build`, `per_model`, 500 models and 10 roles (heavy) | 35.6 ms; `engine::build_state` 84.3 ms in the same run |

[ADR 0017](../../0017-revised-latency-budgets.md) gives the MCP layer's own time 20 µs at p50 and 60 µs at p99. The decode is part of that time and uses about 7% of the p50 budget. Compiling a `ValueType` per field and operator kept the per-model catalog build under 50 ms and under `build_state`.
