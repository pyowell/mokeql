# Can variable binding be split out of GraphQL normalization?

Research for [#24](https://github.com/pyowell/mokeql/issues/24), feeding the tier 1 cache decision [#25](https://github.com/pyowell/mokeql/issues/25). Read on 2026-12-06 from `main` at `1cd7a2c2e` (upstream split base `4e6f996bb`, recorded in `xtask/upstream-base`). Code reading only, nothing built or run. Line numbers are for that commit.

## Short answer

- **Normalization substitutes every GraphQL variable value.** The normalized AST has no variable node (`lang-graphql/src/normalized_ast.rs:75-84`), so a normalized operation is a function of the query text, the operation name, the role, the metadata and the variable *values*, not their shape.
- **Normalization and IR depend only on the role, never on session-variable values or request headers.** IR receives the session and headers but only passes them down; no IR code reads them. The planner is where session variables and forwarded headers are read, and in some places they decide the plan's structure, not only the values in it.
- **Some variable values decide structure, not only literals**: a `where`, `order_by` or `args` object passed as a variable, the Relay `node(id:)` global ID and the `_entities(representations:)` list. For those a "variables shape" key would have to contain the whole value anyway.
- **A full split of GraphQL variables (holes carried down to the NDC request) is large**: about 1,800 to 3,000 changed lines in roughly 25 upstream files across 6 crates, plus 600 to 1,100 more if session variables also become holes for a plan template (estimates below). A split inside normalization only (prepare once, bind per request) is about 600 to 900 lines in `lang-graphql` plus `steps.rs`, and still redoes input coercion, IR and planning on each request.
- **Recommendation for #25:** no split in tier 1. Key the normalized-query cache on a hash of the variable *values* (no change to normalization itself; about 40 to 80 lines in `steps.rs` and `lang-graphql/src/http.rs`), and replace the "plan template with holes" with a plan cache in front of `plan::query_to_plan`, keyed on everything the planner reads (role, all session variables, forwarded header values, the OpenDD query, metadata version). Revisit the split only if a workload that uses GraphQL variables with changing values shows a low hit rate and normalization a visible share of engine overhead. Details under [Recommendation](#recommendation-for-25).

## The pipeline, with lifetimes

`execute_query_internal` (`crates/graphql/frontend/src/query.rs:51`) runs `parse_query`, `normalize_request`, `build_ir` and `build_request_plan` (`query.rs:72-94`), then executes the plan (`query.rs:103` onwards).

| Step | Function | Takes | Output and what it borrows |
|---|---|---|---|
| Parse | `steps::parse_query` (`frontend/src/steps.rs:14`) | query text | `ExecutableDocument`, owned, no lifetime |
| Normalize | `steps::normalize_request` (`steps.rs:37-89`) → `lang_graphql::validation::normalize_request` (`lang-graphql/src/validation.rs:21`) | schema, `session` (only `session.role` is used, `steps.rs:77-79`), the document **by value**, the raw request; clones the whole variables map (`steps.rs:63-66`) | `Operation<'s, GDS>`: owns names and values, but every `NodeInfo` points into the schema (`lang-graphql/src/schema.rs:133-136`) |
| IR | `steps::build_ir` (`steps.rs:92`) → `generate_ir` (`steps.rs:142-179`) | schema, metadata, session, headers, `&'s Operation` | `IR<'n, 's>`, which borrows the normalized operation |
| Plan | `steps::build_request_plan` (`steps.rs:119-140`) → `graphql_ir::generate_request_plan` (`graphql/ir/src/plan.rs:26`) | IR, metadata, `Arc::new(session.clone())` (`steps.rs:134`), headers | `RequestPlan<'n, 's, 'ir>` (`graphql/ir/src/plan/types.rs:41`), which keeps `&'n` normalized selection sets for response processing (`plan/types.rs:35`) |
| Execute | `execute_query_plan` (`frontend/src/execute.rs:24-31`) | the plan **by value** | Remote joins write foreach variables into the plan node (`execute/src/execute/remote_joins.rs:154`) |

Inside `generate_request_plan`, every root field is planned by `plan::query_to_plan` (`crates/plan/src/query.rs:93`) from an `open_dds::query::Query` (ten call sites: `graphql/ir/src/plan.rs:136-424` and `graphql/ir/src/plan/commands.rs:16`, `40`), all sharing one `PlanState` per request. JSON:API calls the same planner through `plan::plan_query_request` (`plan/src/query.rs:46`, called at `jsonapi/src/handler.rs:115`), and the MCP frontend will too ([ADR 0006](../adr/0006-mcp-frontend-inside-the-engine.md)). `query_to_plan` returns an owned `QueryExecutionTree` (`plan-types/src/execution_plan.rs:54-58`, `Clone`, no lifetime).

What this means for caching:

- A cached normalized operation must live as long as the schema it points into. The schema is `Arc<Schema<GDS>>` in `EngineState` (`engine/src/types.rs:13`), so the cache has to be owned with it per metadata version (a self-referential cell, or a leak per metadata version, which hot reload would turn into a real leak).
- `RequestPlan` cannot be cached as is: it borrows the IR and the normalized operation, and execution consumes and mutates it. The owned per-root-field `QueryExecutionTree` from `query_to_plan` can be cached, then cloned on each hit.
- Other callers of the same steps: `frontend/src/explain.rs`, `graphql-ws/src/protocol/subscribe.rs`, and the benches (`engine/benches/execute.rs`, `engine/benches/iai_execute.rs`, `graphql/frontend/benches/generate_ir.rs`, `lang-graphql/benches/validation.rs`).

## Where variable values are consumed

### 1. Normalization (`crates/graphql/lang-graphql/src/validation/`)

| Where | What it does | Depends on value or type? |
|---|---|---|
| `validation.rs:147-161`, `variables.rs:68-144` (`Variables::new`) | Resolves each variable definition's input type (type), picks the provided value or the definition's default, and rejects null or missing values for non-null variables (`variables.rs:99-128`, only with the `ValidateNonNullGraphqlVariables` runtime flag) | Value: provided or not, null or not |
| `variables.rs:146-215` (`Variables::get`) | At each use of `$var`, checks that the variable's type fits the location (`are_types_compatible`, `variables.rs:168-174`: type only), then coerces the value against the input type (`variables.rs:198-206`) or falls back to the location's default (`variables.rs:178-196`) | Coercion: value. Compatibility: type |
| `input/value.rs:94-293` | Every scalar, enum, list and object position in an argument literal that holds `$var` calls `context.get(...)`, so the variable's normalized value is spliced in place | Value |
| `input/normalize.rs:70-200`, `260-390` | Coerces JSON variable values into normalized values. For input objects it looks up each **key present in the value** in the role's namespace (`normalize.rs:289-299`): which fields exist in the result, and whether the request fails, depends on the value's keys | Value (structure) |
| `selection_set.rs:180-189`, `212-221` | `normalize_arguments` normalizes every argument of every field, with variables already substituted | Value |
| `selection_set.rs:222-228` | Two fields with the same alias merge only if their **normalized** arguments are equal, so `a(x: $v)` and `a(x: 1)` merge when `$v` is `1` and fail when it is not | Value |
| `normalized_ast.rs:75-84` | `Value` is `SimpleValue`, `List`, `Object` or `Json`; there is no `Variable` variant | Output holds values |

Not value-dependent today: fragment collection, cycle checks and field collection (`validation.rs:27-68`, `collect.rs`) use only the document, the schema and the role. Directives are parsed (`ast/executable.rs:58-59`, `110-111`) but never evaluated (`selection_set.rs:210-211`, "TODO deal with directives"; `Operation.directives` is always empty, `validation.rs:194`), so `@skip(if: $x)` and `@include(if: $x)` do not change the selection. If upstream adds them, selection would start to depend on variable values.

The namespace getter is built from the role only (`GDSRoleNamespaceGetter { scope: session.role }`, `steps.rs:77-79`). Normalization reads no session-variable value and no header.

### 2. IR (`crates/graphql/ir/src/`)

IR reads the substituted values from the normalized AST: 64 lines that call an `as_*` accessor (`as_int_u32`, `as_object`, `as_list`, `as_id`, `as_string`, `as_json`, `as_nullable`, ...; not counting `as_ref`, `as_str()`, `as_slice` or `as_bytes`), `is_null` or match on `normalized_ast::Value::`, in 12 files (`arguments.rs` 11, `filter.rs` 14, `query_root/select_aggregate.rs` 9, `query_root/select_many.rs` 8, `relationship.rs` 7, `order_by.rs` 4, `query_root.rs` 3, `query_root/apollo_federation.rs` 3, `subscription_root.rs` 2, `mutation_root.rs`, `query_root/node_field.rs`, `query_root/select_one.rs` 1 each). A few of these read field values of metadata rather than arguments, so the count is an upper bound. They fall into three kinds:

| Kind | Examples | Could it be a hole? |
|---|---|---|
| Literal carried through | Comparison right-hand sides become `open_dds::query::Value::Literal(value.as_json())` (`ir/src/filter.rs:413`); argument values become `Value::Literal` (`ir/src/arguments.rs:66`, `110`) | Yes, in principle |
| Integer fields of the OpenDD query | `limit` and `offset` read as `u32` and stored as `Option<usize>` in `open_dds::query::ModelTarget` (`ir/src/query_root/select_many.rs:79-98`, `170-180`; `model_selection.rs:93-101`) | Only by changing `open_dds::query::ModelTarget`, the frontend-neutral type JSON:API also uses |
| Value decides structure | `where` is walked key by key into a `BooleanExpression` tree (`ir/src/filter.rs:39-300`); `order_by` is a list walked element by element (`ir/src/order_by.rs:29`); model `args` objects (`select_many.rs:99-106`); `node(id:)` base64-decodes the ID and picks the **model** from the typename inside it (`query_root/node_field.rs:89-103`); `_entities` picks a model per representation from its `__typename` (`query_root/apollo_federation.rs:92-134`) | No. The key would need the value's full structure (or the value itself, for `node` and `_entities`) |

IR threads `session` and `request_headers` through every function but never reads them; the only use of the session is `session.role` for `__typename` and introspection fields (`ir/src/query_root.rs:52`, `149`, `190`). IR therefore depends on the normalized operation, the role and the metadata.

Introspection also reads argument values, after planning: `__type(name:)` picks the type from its `name` argument (`ir/src/query_root.rs:56-57`, read at `182-185`), and the response builder reads `includeDeprecated` (`lang-graphql/src/introspection.rs:193-197` and the similar blocks after it). Both work on the normalized AST, so options B and C below are unaffected; option A would have to bind before them.

### 3. Planning (`crates/plan/src/`, `crates/auth/authorization-rules/src/`)

Here GraphQL variable values arrive as OpenDD literals, and session variables and headers are read for the first time.

| Input | Where | Effect |
|---|---|---|
| GraphQL variable values (as OpenDD literals) | `plan/src/filter.rs:939` (`Value::Literal` → `ComparisonValue::Scalar`); `plan/src/query/arguments.rs:605`, `633` (`UnresolvedArgument::Literal` → `Argument::Literal`); `plan/src/query/model.rs:251-267`, `391-392`, `718-719` and `query/model_target.rs:144-150` (limit, offset) | Literal values in the plan |
| Session-variable values in permission predicates and presets | `plan/src/query/permissions.rs:205-233` (`make_argument_from_value_expression` reads `session_variables.get`, typecasts the value) and `236-300` (argument presets); 85 lines naming `session.variables` / `session_variables` in 10 files of `plan/src` (`query/arguments.rs` 22, `metadata_accessor.rs` 18, `query/permissions.rs` 17, `filter.rs` 8, `query/model.rs` 6, `query/command.rs` 5, `order_by.rs` 3, `error.rs` 3, `query/field_selection.rs` 2, `column.rs` 1; most pass the variables on, a few read them) | Literal values in the plan |
| Session-variable values in authorization-rule conditions | `authorization-rules/src/condition.rs:36-61` (`evaluate_condition`) and `165-198` (`evaluate_value_expression`), called from `plan/src/metadata_accessor.rs:261-300` (field access, `can_access_view`) and the model, command and type-input rules; results memoized per request in `ConditionCache` (`authorization-rules/src/cache.rs:7`, held in `PlanState`, `plan/src/types.rs:301-305`) | **Structure**: which fields, models and views are allowed, and whether planning fails |
| Request header values | `plan/src/query/arguments.rs:507-509`: data connector argument presets copy the headers named in `http_headers.forward` into an argument | Literal values in the plan |

`PlanState` also carries a `UniqueNumber` used for remote-predicate keys (`plan/src/query/filter.rs:137`, `plan-types/src/execution_plan/query.rs:74-87`), shared across the root fields of one request. Caching per root field would hand out keys numbered from a different request; whether keys must be unique across root fields is unverified, so a plan cache should cache whole requests or check this first.

### 4. NDC request and execution

The plan's literals go into the NDC request unchanged (`execute/src/execute/ndc_request/v01.rs`, `v02.rs`). NDC already has a variable hole, `ComparisonValue::Variable` (`plan-types/src/expression.rs:176-179`), but MokeQL uses it only for remote-join foreach variables (`plan/src/query/relationships.rs:392`), and NDC has no hole for `limit`, `offset` or collection arguments. Remote joins write the foreach variable sets into the plan at execution (`execute/src/execute/remote_joins.rs:154`), so a cached plan has to be cloned per request.

## Session variables: the trap the spec names

Spec [05](../spec/05-caching.md) warns that a plan which bakes in a session-variable value needs that value in its key. The code bakes them in at three kinds of place (table above): permission predicate values, argument and field presets, and authorization-rule conditions. The third decides structure, so a template with a hole would not be enough: two sessions of the same role with different variables can get differently shaped plans, or one a plan and the other an error. Header values forwarded into argument presets are the same trap, and the spec's key does not mention them.

Normalization and IR are free of this trap: they read only the role.

## How much work is there to save

From the instruction-count gate's first runs ([As built: instruction-count gate](../adr/0005/as-built/11-instruction-count-gate.md), the six queries of `engine/benches/execute.rs`):

| Stage | Instructions |
|---|---|
| Parse | 7,168 to 70,979 |
| Normalize | 19,179 to 140,550 |
| IR | 7,095 to 40,255 |
| Plan | 19,886 to 169,214 |

So parse, normalize, IR and plan together take about 53,000 to 421,000 instructions per request, roughly tens of microseconds at most on current hardware (an estimate, not a measurement). That is small next to a connector round trip. Whether it is a share of end-to-end latency worth a cache is for the baseline to show; no per-stage wall-clock numbers exist yet.

Variables in today's workloads: none of the six benchmarked queries uses a variable (no `$` in their `request.gql`), nor do the three queries of the smoke workload (`crates/latency-harness/workloads/smoke.json`). Of 238 `request.gql` files under `crates/engine/tests`, 10 use variables. On every workload we have, values are part of the query text, so a cache keyed on the query text already includes them and a split would not raise its hit rate at all.

## Options and diff-size estimates

Estimates count the call sites listed above and assume the usual ratio of edited lines to sites in these files; they are rough. "Upstream files" are files from the split that would need the patch-list notice.

### A. Full split: holes from normalization down to the NDC request

Add a variable node to the normalized AST, carry it through IR as an OpenDD hole, through planning as a plan hole, and fill it when building the NDC request.

GraphQL variables, which is what #24 asks about:

| Crate | Change | Estimate |
|---|---|---|
| `lang-graphql` | Variable variant in `normalized_ast::Value`; `Variables` split into definitions and values; coercion moved to a bind pass; argument-merge comparison (`selection_set.rs:222`) made syntactic or deferred; introspection arguments bound before use | 600 to 900 lines, 6 files |
| `graphql/ir` | 64 value reads in 12 files; holes for literals; structural uses (`where`, `order_by`, `args`, `node`, `_entities`) still need the value, so bind must happen before them | 600 to 1,000 lines, 10 to 12 files |
| `open-dds` | Hole variant in `query::Value`; holes for `ModelTarget.limit` / `offset` (a frontend-neutral type that JSON:API also builds) | 100 to 200 lines, 1 to 2 files |
| `plan` | 20 literal / limit / offset sites in 6 files | 200 to 400 lines, 6 files |
| `plan-types`, `execute` | Holes in plan types; bind in `ndc_request/v01.rs`, `v02.rs` and remote joins | 300 to 500 lines, 4 to 6 files |
| **Subtotal** | | **about 1,800 to 3,000 lines, about 25 upstream files, 6 crates** |

A plan *template* (spec 05) also needs session-variable holes: the 85 session-variable lines in 10 files of `plan`, the header presets, and `authorization-rules`, whose conditions stay value-keyed anyway. That adds about 600 to 1,100 lines in 10 to 12 more files, for about 2,400 to 4,100 lines in all.

Upstream churn in these areas is low (commits in the year before the split base: `lang-graphql/src/validation` 2, `graphql/ir/src` 1, `plan/src` 7, `plan-types/src` 2, `authorization-rules/src` 5, `ndc_request` 2), so merge conflicts would be rare, but the patch would be the largest in MokeQL and would change error ordering for invalid requests. It also cannot make structural variables into holes, so for clients that pass `where` objects as variables the hit rate gains little. **Not recommended.**

### B. Split inside normalization only: prepare once, bind per request

Cache a "prepared operation": operation selection, fragment checks, field collection and merging for the role, variable definitions resolved to input types, type-compatibility checks of every variable use, required-argument checks for literal arguments. Per request, bind the values: `Variables::new` with the values, coerce arguments, run the argument-equality merge check (`selection_set.rs:222`, which compares values and so must stay in the bind pass to keep today's behavior), and produce the same `Operation<'s, GDS>` as today, so IR and planning are unchanged.

- Diff: about 600 to 900 lines in `lang-graphql/src/validation.rs`, `validation/selection_set.rs`, `validation/variables.rs` and a new prepared-operation module, plus `frontend/src/steps.rs`. The prepared operation borrows the document, so it pairs with a parse cache holding an `Arc<ExecutableDocument>`.
- Saves only part of normalization: argument coercion, IR and planning still run per request. How large a part is not measured.
- Risk: the order of validation errors for invalid requests changes, which may change error snapshots.
- Worth it only when clients send the same query with changing variable values often enough for the saved part to show in p50 or p99.

### C. No split: key the normalized-query cache on variable values

Key: metadata version, role, query-text hash, operation name and a hash of the canonical variable values (sorted keys). Because normalization reads nothing else (the role, the runtime flags from metadata, the document and the values), the entry is exact and cannot leak across roles or sessions.

- Diff in upstream files: `steps.rs` and the call site in `query.rs` (and `explain.rs` if it should share the cache), about 30 to 60 lines. To serve misses from a parse cache without cloning the document, `normalize_request` should take the document by reference instead of by value (`steps.rs:40`) and stop cloning the variables map (`steps.rs:63-66`); since `lang_graphql::http::Request` owns both (`lang-graphql/src/http.rs:20-24`) and `validation::normalize_request` takes `&http::Request` (`validation.rs:21-26`), that means making `http::Request` borrow its document and variables (or passing them as separate arguments), about 10 to 20 more lines in `lang-graphql` and its callers. The normalization code itself does not change. The cache goes in a new crate.
- Hit rate: every repeat of the same query with the same values. That is every request in today's workloads after warm-up; for clients that use variables with changing values, only the repeats.
- Hashing the variables costs something on every request; the gate's benches can measure hit and miss paths.

### D. Plan cache at the shared planning seam, keyed on everything it reads

Cache the owned output of `query_to_plan` (per root field), keyed by metadata version, role, **all** session variables, the values of headers named in any argument preset's `forward` list, and a hash of the `open_dds::query::Query` (it derives `Eq` but not `Hash` and holds `serde_json::Value`, so the hash goes through serialization; `open-dds/src/query.rs:36-38`). Clone on each hit.

- GraphQL never calls `plan_query_request`: it calls `query_to_plan` once per root field with a `PlanState` shared across the request. So a cache that serves GraphQL as well as JSON:API and MCP has to sit at `query_to_plan`, per root field, and first needs the `UniqueNumber` question (above) answered. A cache of whole `plan_query_request` results would serve only JSON:API and MCP.
- Diff in upstream files: about 50 to 100 lines, as one wrapper around `query_to_plan` in `plan/src/query.rs` or at its ten GraphQL call sites and `plan_query_request`; the cache in a new crate.
- Avoids the spec's trap by construction: every session variable is in the key, so no "session-variable shape" reasoning is needed and the property test from spec 05 (two sessions with different variables never share an entry) holds trivially.
- Hit rate is per user rather than per role. It pays only if hashing the key plus cloning the plan is clearly cheaper than planning (19,886 to 169,214 instructions); cloning a large plan may cost a good part of that, so measure before keeping it.

## Recommendation for #25

1. **Parse cache:** build it as planned, keyed by query-text hash, holding `Arc<ExecutableDocument>`. Needs `normalize_request` and `http::Request` to borrow the document (option C's small change).
2. **Normalized-query cache:** option C, keyed on variable **values**, not a variables shape. No change to normalization itself, exact keys, and the same hit rate as a split on every workload we have. Store it with the schema per metadata version, because the normalized operation points into the schema.
3. **Plan template with holes:** do not build it in tier 1. The planner reads session-variable values in many places, and authorization-rule conditions make some of them structural, so a template would need either the full split (option A) or keys that hold the values anyway. If the baseline shows planning matters, build option D instead, keyed on everything the planner reads, and keep it only if it beats planning on the instruction-count benches.
4. **Measure the benefit** with new `iai_*` benches for the hit path of each cache against the stage it replaces, and add a latency-harness workload that sends GraphQL variables (the smoke workload has none), so the cost of keying on values shows up.
5. **Revisit option B** (not A) only if that variables workload shows a low hit rate and the normalize stage is a visible share of engine overhead.

Spec deviations for #25's ADR to record (technical, delegated, so Paul can overrule there): spec [05](../spec/05-caching.md)'s tier table keys the normalized-query cache on "variables shape" and the plan template on "session-variable shape"; this note recommends variable values and all session variables instead. [03](../spec/03-request-pipeline.md) stage 3 says the split's effort is unverified; this note is that verification.

This also stretches the tier 1 definition in [ADR 0008](../adr/0008-caching-is-opt-in-and-guarded.md) and `CONTEXT.md` ("Tier 1 cache": a pure function of metadata and query text). A normalized operation keyed on variable values is still a pure function holding no data, so it cannot go stale, but its inputs include the variables. A plan cache keyed on session variables (option D) is per user, not per query; #25's ADR should say whether it counts as tier 1 (always on) or needs its own switch, and whether "plan cache" joins the glossary beside "plan template".

## Unverified

- Whether remote-predicate keys from `UniqueNumber` must be unique across root fields (decides whether option D can serve GraphQL).
- The share of normalize time spent coercing arguments compared with collecting and merging fields (decides what option B would save).
- Wall-clock time per stage; the instruction counts above are the only numbers so far.
- Clone cost of a cached `QueryExecutionTree` compared with planning it.

## Sources

All in this repository at `1cd7a2c2e`:

- `crates/graphql/frontend/src/steps.rs`, `query.rs`, `execute.rs`
- `crates/graphql/lang-graphql/src/validation.rs`, `validation/variables.rs`, `validation/selection_set.rs`, `validation/input/value.rs`, `validation/input/normalize.rs`, `normalized_ast.rs`, `schema.rs`, `ast/executable.rs`
- `crates/graphql/ir/src/` (`plan.rs`, `plan/types.rs`, `filter.rs`, `arguments.rs`, `order_by.rs`, `model_selection.rs`, `query_root.rs`, `query_root/*.rs`)
- `crates/plan/src/query.rs`, `types.rs`, `filter.rs`, `metadata_accessor.rs`, `query/permissions.rs`, `query/arguments.rs`, `query/model.rs`, `query/model_target.rs`, `query/filter.rs`, `query/relationships.rs`
- `crates/auth/authorization-rules/src/condition.rs`, `cache.rs`
- `crates/plan-types/src/expression.rs`, `execution_plan.rs`, `execution_plan/query.rs`
- `crates/open-dds/src/query.rs`
- `crates/execute/src/execute/remote_joins.rs`, `ndc_request/`
- `crates/engine/src/types.rs`, `crates/engine/benches/iai_execute.rs`, `crates/latency-harness/workloads/smoke.json`
- [As built: instruction-count gate](../adr/0005/as-built/11-instruction-count-gate.md) for the instruction counts
- `git log` of the split base for upstream churn
