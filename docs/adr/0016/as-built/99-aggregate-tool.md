# As built: aggregate_<model>, its decoder and the groups root case of rowset-writer

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md), ticket [#99](https://github.com/pyowell/mokeql/issues/99): the `aggregate_<model>` row of the tool table, end to end. It also adds the fifth `RootShape` case, groups, to [ADR 0014](../../0014-serialize-straight-from-rowset.md)'s writer, as ADR 0016 says; ADR 0014's "Notes as built" links here for it.

## What was built

- **The groups root case** (`crates/rowset-writer`). `RootShape::Groups(GroupsShape)`. A `GroupsShape` is built once per call from the output key of each group's dimensions, the dimensions' keys in query order, the output key of the aggregates, and an `AggregateShape`. Every key is escaped when the shape is built. The writer turns a `RowSet`'s `groups` into `[{"<group key>":{"<dimension>":value,…},"<aggregates>":{…}},…]`. Dimension values are copied in the shape's order, and each group's aggregates go through the same `write_aggregates` as an aggregates root. Step 1 (`write`) and step 2 (`write_response_to`) share one function, `write_groups`. The raw decode refuses a `RowSet` with groups, so `execute` decodes such a response typed and hands it over with `RawResponse::from_rowsets` (unchanged), and groups take the typed path. Errors: no `groups` at all ("RowSet groups property was null…"), a group with fewer dimension values than the shape (`missing dimension: <key>`), and a missing aggregate (`missing aggregate field: <name>`, as for an aggregates root). The step 2 prototypes (`raw`, `tape`) and the bench's `value_tree` refuse the case as they refuse aggregates. The GraphQL path never builds it.
- **The decoder** (`crates/mcp/src/decode_aggregate.rs`, a child of `decode.rs`, so it reuses the `where`, `args`, `limit` and field-list seeds). One pass over the arguments `aggregates`, `where`, `group_by`, `limit`, `offset` and `args`:
  - `aggregates` is `[{function, field}]`. `{"function":"count"}` with no field is `AggregationFunction::Count` with no operand. With a field, a function of the field's AggregateExpression is `Custom { name }`, and `count_distinct` (where `countDistinct` is enabled) is `CountDistinct`. Each entry is named `<function>_<field>` (or `count`), and that name is both the selection's key and the output key. An entry given twice is kept once. Two different entries with the same name are refused. Absent `aggregates` is `[{"function":"count"}]` when the model has a row count, and required otherwise. `[]` is refused.
  - Without `group_by` (or with `group_by: []`), the request is `Query::ModelAggregate`, and the output is `RootShape::Aggregates`. `limit` and `offset` go on `ModelTarget` and bound the rows aggregated. With no `limit`, every row the role sees is aggregated. A default limit of 50 would make the default `count` wrong.
  - With `group_by`, the request is `Query::ModelGroups`, with one `Dimension::Field` per field (no extraction) in the call's order, repeats dropped. `limit` (its default when absent, checked against the maximum) and `offset` go on `ModelDimensions`, and `ModelTarget` takes neither. The output is `RootShape::Groups` with `group_key` and `aggregates`.
  - Required filters apply to both, through the same `WhereSeed` bit set as `query_<model>`.
- **The schema** (`schema.rs`). `aggregates` gets `"minItems": 1`. `group_by` is listed only when the model's connector advertises grouping (`capabilities.query.aggregates.group_by`). The planner does not check that capability, so a `group_by` offered on ndc-postgres (which has no grouping) would fail at the connector. `limit` describes what it bounds: with `group_by` offered it says it counts groups and names their default (50) in its description, but has no `default` keyword, so a client that fills in defaults does not cap an ungrouped call at 50 rows. Without `group_by` it says "Rows to aggregate (default: all)". A model with arguments gets `args`, as `get_*` got it in #97.
- **The call** (`call.rs`). `structuredContent` is `{"aggregates": {…}}` or `{"groups": […]}`, written into the reply buffer as the row tools write theirs. The decoder sets `ProcessResponseAs::Aggregates` on the call, for `execute` (only remote joins read it). The buffer is sized from the number of groups, or 1, times `AGGREGATE_ROW_BYTES` (128).
- **Two upstream fixes the grouped calls needed**, each with its notice:
  - `execute/src/execute/ndc_request/v02.rs` built every NDC `Grouping` with `limit: None, offset: None`, which dropped the limit and offset the planner put on `plan_types::Grouping`. Without the fix, `max_limit` on groups (ADR 0016, "Guardrails") never reached the connector.
  - The custom connector's `eval_groups` grouped with `chunk_by`, which merges only adjacent rows. On unsorted rows (its `actors`), one movie came back as two groups. It now keeps one chunk per distinct dimension tuple, in first-seen order, as NDC groups are distinct.

## Choices the ticket left open

- **Group output** is `{"group_key": {…}, "aggregates": {…}}`. Nesting keeps a field named like an aggregate (`count`) from colliding with it. The two outer keys are arguments of `GroupsShape::new`, so the writer holds no MCP names.
- **No GraphQL groups twin.** This engine's GraphQL has no groups root field. The grouped call's twin is therefore, per group, `<Model>_aggregate` filtered on that group's key, and the groups' keys are checked against the distinct values `<Model>` returns.
- **Fixtures.** The chinook workload's metadata has no AggregateExpression, and ndc-postgres does not group. So:
  - The ungrouped twins use the engine's `aggregates/root_field/filtering` metadata (`Invoice` on ndc-postgres NDC v0.2, port 8082).
  - The grouped twins use a new engine test fixture, `crates/engine/tests/mcp_aggregates/actors.json`: `Actors` on the custom connector, with an AggregateExpression, a boolean expression, `admin`, and `user` (only movie 1, no `name`).
  - The workload's metadata is unchanged.
- **Tests in files of their own** (`decode_aggregate_tests.rs`, `tests/groups.rs`, `tests/mcp_aggregate_call.rs`) rather than in #97's and #98's, since #100 extends those at the same time.

## Tests

- `crates/rowset-writer/tests/groups.rs` (6 tests, offline). Each case runs through step 1 and step 2, and both must agree. The cases: dimensions and aggregates in shape order, no dimensions (`{}`), no groups (`[]`), escaped keys, a constant and a nested object of aggregates, the four errors, and the shape's accessors.
- `crates/mcp/src/decode_aggregate_tests.rs` (10 tests, offline):
  - Decode tests: no arguments; each function kind with its name, and a repeat dropped; `where`, `limit` and `offset` without `group_by`; `group_by` with the default and a given limit and offset; `group_by: []`.
  - `group_by` is offered only where the connector groups.
  - 12 error cases, each naming the allowed values, and names given twice.
  - A role aggregates only the fields it sees.
  - A hand-filled required filter, with and without `group_by`.
  - Every call the aggregate schemas describe (each function of each field, each `group_by` field, the maximum limit) decodes and plans.
  - The invariant for aggregate tools: a minimal call of every aggregate tool of every role of the three fixtures decodes and plans, and so does the same call grouped where `group_by` is offered.
- `crates/engine/tests/mcp_aggregate_call.rs` (Docker services, joins `NEEDS_SERVICES`). rmcp's Discover client, with a JWT per role, calls the tools; each MCP number must equal its GraphQL twin's, with the same token.
  - `aggregate_invoice` on ndc-postgres: the default count; `count`, `_sum`/`_min`/`_max` of `Total`, `count_distinct` of `BillingCountry` and `_max` of `InvoiceDate`, over every row and under `where`; `limit 10, offset 5` (a count of 10); and as `user`.
  - `aggregate_actors` on the custom connector, as `admin` and `user`: grouped by `movie_id`, one group per distinct movie the role sees, each group's numbers equal to its filtered twin, and the counts summing to the rows; ungrouped `count` and `count_distinct`; and `limit 1, offset 1` returns the second group.

## Changed expectations

- `tool_catalog.rs`, `aggregates_catalog_sizes`. The fixture's model is on ndc-postgres, so `aggregate_invoice` no longer lists `group_by`: the test asserted it was present and now asserts it is absent. Its two snapshots change: the `aggregate_invoice` entry gains `minItems` and the limit description and loses `group_by`, and `tools/list` goes from 2,875 to 2,712 bytes (`admin`; 2,635 to 2,520 for the role that sees fewer fields).
- `brand-allowlist.toml` gains one entry: `decode_aggregate_tests.rs` imports `Session` from `hasura-authn-core`, which the planner takes, as #97's `decode_tests.rs` does.

## Measured

On one boat `large` sandbox, `main` and this branch built side by side. `just test` on the branch: 959 of 960 tests passed; the other, the brand check, passed once the allowlist entry above was added.

The groups case adds one arm to the root `match` of `write` and `write_response_to`; the other root cases run the same code.

**`iai_rowset_write`** (instructions, the gate's measure):

| Bench | `main` | this branch | Change |
| --- | ---: | ---: | ---: |
| `write` reference_50 | 150,416 | 150,282 | -0.09% |
| `write` track_1000 | 5,504,900 | 5,504,798 | -0.00% |
| `write` wide_10000 | 53,902,564 | 53,903,797 | +0.00% |
| `decode_and_write` step2 reference_50 | 329,762 | 329,973 | +0.06% |
| `decode_and_write` step2 track_1000 | 8,313,922 | 8,315,589 | +0.02% |
| `decode_and_write` step2 wide_10000 | 80,257,682 | 80,263,387 | +0.01% |

**`rowset_write`** (criterion, mean, `write/<input>/writer`): reference_50 7.92 µs on `main`, 9.75 µs here; track_1000 337 µs and 350 µs; wide_10000 5.69 ms and 3.58 ms. The two runs were one after the other on one shared sandbox, and code this ticket does not touch moved as much: `value_tree` on reference_50 went from 37.0 µs to 41.5 µs, and the step 2 prototypes 15 to 30% either way. That is run-to-run spread, in both directions, not a change; the instruction counts above, which do not depend on the machine's load, are unchanged within 0.1%.
