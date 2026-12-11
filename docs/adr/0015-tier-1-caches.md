---
status: proposed
---

# Tier 1 caches: a parse cache, a normalized-query cache and a plan cache, with exact keys, owned with the engine state, on moka

Tier 1 has three caches. Each one sits in front of one stage and holds only that stage's output:

- **Parse cache.** Query text to `Arc<ExecutableDocument>`.
- **Normalized-query cache.** Role, operation name, query text and GraphQL variable **values** to `Arc<Operation>`.
- **Plan cache.** Role, **all** session variables, the forwarded header values and the OpenDD query to `QueryExecutionTree`, one entry per root field.

There is no plan template with holes. Keys are exact: each holds the inputs themselves, not a hash of them, so a collision can cost a miss but never return a wrong entry. Results are never cached here. There is no metadata version in any key. Instead the caches live in the engine state, so a new metadata version comes with new, empty caches. Before phase 4 that needs no `ArcSwap`. The caches use moka 0.12.16 (`sync` feature only), bounded by a byte weigher, with moka's W-TinyLFU eviction and no TTL. They live in a new crate, `crates/tier1-cache`. The upstream edits are about 11 files and 150 to 250 lines. Each cache has an instruction-count bench and an end-to-end workload. A cache that does not beat the stage it replaces is dropped.

This is a technical decision made on ticket [#25](https://github.com/pyowell/mokeql/issues/25) (Dec 6, 2026), and Paul can overrule it. It builds on the research note [Can variable binding be split out of GraphQL normalization?](../research/0024-variable-binding-split.md) (#24) and follows its recommendation: no variable-binding split in tier 1.

Spec: [05 Caching](../spec/05-caching.md) (the tier table), [03 Request pipeline](../spec/03-request-pipeline.md) (stages 2 to 4), [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) (parse, normalize, IR and plan budgets), [ADR 0008](0008-caching-is-opt-in-and-guarded.md). The code was read at `12b78c46f`. Nothing was built or run.

## Where the caches sit

```text
/graphql: text ─► [normalized-query cache] ─hit──────────────────────────► IR ─► plan ─► execute
                       │ miss                                                        │
                       └─► [parse cache] ─► normalize ─► insert                      ▼
                                                                    per root field: [plan cache] ─miss─► query_to_plan
/mcp, JSON:API: OpenDD QueryRequest ─────────────────────────────────────────────────► (same plan cache)
```

The normalized-query cache is checked first, using the raw query text, so a hit skips both parsing and normalizing. The parse cache serves the misses whose text it has already seen. Those are the same text with a different role, operation name or variable values. IR is not cached. It borrows the normalized operation and costs only 7,095 to 40,255 instructions ([research note](../research/0024-variable-binding-split.md#how-much-work-is-there-to-save)). The plan cache sits at `plan::query_to_plan`, the seam that GraphQL and JSON:API go through today and the MCP frontend ([ADR 0006](0006-mcp-frontend-inside-the-engine.md), not built yet) will. So MCP tool calls, which never parse GraphQL, get the plan cache too.

## Keys, and what each leaves out

Each key holds exactly what its stage reads, as the research note found by reading the code. Everything else is left out on purpose.

| Cache | Key | Left out, and why that is safe |
|---|---|---|
| Parse | The query text, as received. | Everything else. Parsing reads only the text (`graphql/frontend/src/steps.rs` line 14). |
| Normalized query | The role, the operation name, the query text, and the GraphQL variable values in an exact encoding (below). | Session-variable values and request headers. Normalization builds its namespace getter from `session.role` alone (`steps.rs` lines 77 to 79) and reads no header. Runtime flags and the schema belong to the metadata version, and so does the cache instance. |
| Plan | The role, every session variable (name and value), the value or absence of every header that any data connector argument preset forwards, and the OpenDD `Query` in an exact encoding. | All other headers, which the planner never reads. The only read is `plan/src/query/arguments.rs` lines 508 and 509, through `http_headers.forward`. The set of forwarded header names is collected once per metadata version from every model and command source's `data_connector_link_argument_presets` (read at `arguments.rs` lines 93 and 125). |

**The trap the spec names.** A plan that bakes in a session-variable value must have that value in its key. The planner bakes in session variables in three kinds of place: permission predicates, argument and field presets, and authorization-rule conditions. The conditions decide the plan's *structure*: which fields, models and views a role may use, and whether planning fails at all (`auth/authorization-rules/src/condition.rs`). So a "session-variable shape" key is not enough. A plan template with holes would need the variable-binding split with session-variable holes too (2,400 to 4,100 lines in about 35 upstream files), and it would still need the values in its key for the conditions. The plan cache therefore keys on **all** session variables and on the forwarded header values. The spec's key leaves out the forwarded headers, so this ADR adds them. The role needs no separate care here: the planner never reads `session.role`, and the role reaches it as the role session variable that `build_session` inserts (`SESSION_VARIABLE_ROLE`, in the auth core crate that defines `Session`, under `crates/auth/`), so it is in the key with the other session variables. The cost is that hits are per user rather than per role. That is the price of a key that is right by construction.

**Exact keys, no hashes.** A key is the full input bytes in a tagged encoding:

- each part has a type tag and a length prefix, or an end marker for maps of unknown length (the `#[serde(flatten)]` fields of the OpenDD query),
- maps are written in their own order (`SessionVariables` is a `BTreeMap`, and GraphQL variables are a `BTreeMap` at the top level and in received order below it),
- serde data goes through a small `serde::Serializer` in `tier1-cache` that tags every call kind and every enum variant, which also keeps `SessionVariableValue::Unparsed("5")` apart from `Parsed(5)` (the planner casts them differently).

The tags matter because the OpenDD query cannot be hashed through its JSON. `open_dds::query::ComparisonOperator::Custom` is `#[serde(untagged)]`, so `Custom("_eq")` and the built-in `Equals` (renamed `_eq`) serialize to the same JSON (`open-dds/src/query.rs` lines 263 and 288). The tagged encoder writes the first as a string and the second as a unit variant, so the two cannot meet. `Query` derives `Eq` but not `Hash`, and its derived `Eq` ignores `IndexMap` order, so the key does not use `Query`'s own equality either. moka hashes the key bytes with its default hasher and compares them byte for byte. So different inputs never share an entry, whatever the hash does. A hash collision costs a lookup, nothing more. Inputs that are equal but encode differently (for example, the same variables with object keys in another order) cost a miss, never a wrong entry. blake3 stays what spec 05 names it for: result-cache keys, which are exposed in headers.

**Plans are made on a fresh `PlanState` on a miss.** `PlanState` carries a `UniqueNumber` for remote-predicate keys and a per-request `ConditionCache`, and GraphQL shares one `PlanState` across all root fields (`graphql/ir/src/plan.rs` line 32). A tree planned with a counter that starts where the previous root field left off would depend on its position in the request. So a cache miss plans with a fresh `PlanState`. The tree is then the same wherever it is used, and the uncached and cached results compare equal. This is safe because remote-predicate keys only need to be unique within one tree. `execute_remote_predicates` builds its key map from one tree's `remote_predicates` and passes it only down that tree (`execute/src/execute.rs` lines 59 to 121). That answers an open point of the research note. The plan-cache build ticket confirms it with a test on a request that has two remote-predicate root fields. On a miss, the `ConditionCache` is not shared across root fields. It is a memo, so outputs do not change.

**What is never cached.** Errors of any stage, whether parse, validation or plan errors. The `Command` variant of `Query` (functions and procedures), because commands can forward headers in their responses and MCP v1 is read-only anyway. Mutations, which only plan through commands. Explain and `graphql-ws` keep the uncached path in the first build, to keep the upstream diff small. They join later if a bench shows it pays.

### The property test: two sessions with different variables never share an entry

The test lives in `crates/tier1-cache/tests/` and runs offline. It is generated from a fixed seed with `rand` (already a workspace dependency, so no proptest is added).

1. **Inputs.** The test metadata has permissions that read session variables in all three ways: a predicate such as `user_id = x-mokeql-user-id`, an argument preset, and a model and field authorization rule whose condition reads a session variable. One data connector argument preset forwards a header. A corpus of OpenDD queries covers those models with filters, relationships and aggregates.
2. **Pairs.** 10,000 cases. Each picks a query and two sessions of the same role that differ in at least one session variable, by value or by presence. A quarter of the cases differ only in the forwarded header's value, and some in the role (and so in the role session variable).
3. **Property.** Plan S1 and then S2 through one shared plan cache. Each result must equal (`QueryExecutionTree: PartialEq`) the uncached `query_to_plan` for the same session on a fresh `PlanState`. The two keys must differ, and the cache must hold two entries. Then plan S1 again: it must be a hit and still equal S1's uncached plan.
4. **The test can catch a leak.** Under `#[cfg(test)]` a key builder can drop one input: each session variable in turn (the role session variable among them), then the forwarded header. The test runs the property against each weakened key and requires it to **fail**. That proves the corpus has sessions whose plans really differ, so a narrowed key could not pass unnoticed.
5. **Normalized-query cache.** The same loop with GraphQL requests. Two roles must never share an entry, and each cached operation must equal (`Operation: PartialEq`) the uncached one. Two sessions of the *same* role with different session variables are expected to share an entry, because normalization reads only the role. The test asserts that sharing, so the claim is checked and not just assumed.

## Bounds and eviction

| Cache | Weight of an entry | Bound | Entries not admitted |
|---|---|---|---|
| Parse | Key bytes + the query text's length × a measured ratio | 16 MiB | Query text above 256 KiB |
| Normalized query | Key bytes + the query text's length × a measured ratio | 32 MiB | Same |
| Plan | Key bytes + the encoded `Query`'s length × a measured ratio | 32 MiB | Encoded `Query` above 256 KiB |

- The ratios turn input size into an estimate of the value's heap size. The build ticket measures them with dhat on the engine's test queries (`crates/engine/tests/**/request.gql`) and the six queries of `engine/benches/execute.rs`, then hard-codes them. The weigher runs once per insert, so it must not walk the value.
- The 80 MiB together is a starting point. The build ticket reports the resident size at the bounds, and Paul can overrule the numbers. There is no knob for operators yet (see the questions).
- Eviction is moka's default W-TinyLFU: a frequency sketch decides admission, with LRU inside. Its admission matters most for the plan cache, whose keys are per user, and for clients that send unique text (changing literals, or a flood). A burst of one-off keys cannot push out the hot entries.
- No TTL and no time-to-idle. The entries cannot go stale, and the bound alone limits memory.
- Plain `get` and then `insert`, with no loader (`get_with`). Two concurrent misses both compute the same pure value, and the second insert replaces the first. That is cheaper than coalescing on a 20 to 170 thousand instruction stage.

**The crate.** moka `=0.12.16`, checked on crates.io on 2026-12-06. It is the newest version, released 2026-08-09, not yanked, MSRV 1.71.1 against our 1.94.1 toolchain. It is pinned the way `iai-callgrind` is, with `default-features = false, features = ["sync"]`: no async runtime parts, no `quanta`. moka 0.12 does its housekeeping on the callers' threads and starts none of its own. Spec 05 already picks moka for the result cache in phase 5, so tier 1 brings in the one cache crate MokeQL will have anyway. quick_cache `0.7.0` (checked the same day) is the alternative if moka's hit path loses (see the measurements below). It is lighter on the read path and has no read buffer to drain. The cache type stays private to `tier1-cache`, so swapping crates changes one file.

## A new metadata version starts empty caches

The caches are owned by one `Tier1Caches` value in a new `EngineState` field, built in `build_state` (`engine/src/state.rs`) next to the schema and the resolved metadata they belong to. Its lifetime *is* the metadata version, so no key carries one.

- **Phase 1 to 3 (no reload).** Metadata is resolved once at startup and the state is built from it (`engine/bin/engine/main.rs` lines 149 to 156), so the caches live as long as the process. No `ArcSwap` is needed. A normalized `Operation<'s, GDS>` borrows the schema it was made from, and moka needs `'static` values. So `build_state` leaks one clone of the schema `Arc` (`Box::leak(Box::new(Arc::clone(&schema)))`) to get a `&'static Schema<GDS>` for the cache. This is safe Rust and frees nothing early, because the schema lives until exit anyway. `build_ir` takes the operation and the metadata with one lifetime (`&'s Operation<'s, GDS>` and `&'s Metadata`, `steps.rs` lines 92 to 97), so handing it a cached `Operation<'static>` with request-scoped metadata relies on `Operation` being covariant in `'s`. It looks covariant (references and `IndexMap`s, `lang-graphql/src/normalized_ast.rs` line 391), and if it is not, the code fails to compile rather than misbehaving; the fallback is to leak a clone of the metadata `Arc` the same way, which makes every borrow `'static`.
- **Phase 4 (`ArcSwap` hot reload, spec [09](../spec/09-architecture.md)).** Reload swaps the whole `EngineState`, including its `Tier1Caches`. New requests see empty caches. Requests in flight finish on the old state, and the old caches are dropped with it. The tier 1 caches need no swap of their own. The startup leak would become one leaked schema per reload, so phase 4 replaces it. Each normalized entry becomes a `yoke::Yoke<Operation<'static, GDS>, Arc<Schema<GDS>>>`. yoke is already in the lock graph at 0.8.3, and 0.8.4 is the newest (crates.io, 2026-12-06). An entry then keeps its own schema alive, and an old schema is freed when its last entry and request are gone. That needs `Operation` to be covariant in `'s` (the same property phase 1 relies on), which yoke's derive checks at compile time. If it is not, phase 4 turns the normalized-query cache off when reload is enabled, until a fix exists. The parse cache and the plan cache hold owned values and are not affected.

## Upstream files

The caches, key encoding, weighers and tests are new code in `crates/tier1-cache` (MokeQL's own; it depends on `lang-graphql`, `graphql-schema`, `plan`, `plan-types`, `open-dds`, the auth core crate that defines `Session`, and moka). The upstream edits are the seams, and each gets its notice ([ADR 0012](0012-patch-list-generated-from-notices-in-files.md)):

| File | Change | Lines (estimate) |
|---|---|---|
| `graphql/lang-graphql/src/http.rs` | A borrowed twin of `Request`, `RequestRef<'q>`, holding `&ExecutableDocument` and the variables by reference, so a cached document is not cloned. `Request` is unchanged. | 10 |
| `graphql/lang-graphql/src/validation.rs` | `normalize_request_ref` takes a `RequestRef`; `normalize_request` becomes a one-line wrapper over it, so its other callers (`generate_graphql_schema.rs`, the benches) do not change. | 10 |
| `graphql/frontend/src/steps.rs` | `normalize_request_ref` takes `&ExecutableDocument` and does not copy the variables map (lines 63 to 66); `normalize_request` wraps it, so `graphql-ws` (`subscribe.rs` line 304), `explain.rs` line 86, the crate's test (`lib.rs` line 79) and `benches/generate_ir.rs` do not change. | 20 |
| `graphql/frontend/src/query.rs` | New `execute_query_with_caches`: the normalized-query and parse lookups. `execute_query` calls it with no caches, so `graphql-ws` and the engine's tests do not change. | 40 |
| `engine/src/routes/graphql.rs` | Calls `execute_query_with_caches`. | 3 |
| `engine/src/types.rs`, `engine/src/state.rs` | The `tier1` field and its construction. | 15 |
| `plan/src/types.rs` | `PlanState` gets `plan_cache: Option<Arc<dyn PlanCache>>`. `PlanState::new()` is unchanged (no cache). | 10 |
| `plan/src/plan_cache.rs` (new file in an upstream crate, no notice needed), `plan/src/lib.rs` | The `PlanCache` trait, so that `plan` does not depend on moka. `tier1-cache` implements it, and the tests add a recording adapter. | 30, 2 |
| `plan/src/query.rs` | `query_to_plan` consults the cache (skipping `Command`, planning a miss on a fresh `PlanState`). New `plan_query_request_with_cache` for MCP, so `plan_query_request` keeps its signature. | 40 |
| `graphql/ir/src/plan.rs` | `generate_request_plan` takes an optional cache into its `PlanState`. | 5 |

That comes to about 11 upstream files and 150 to 250 lines; adding the borrowed variants beside the existing functions, rather than changing their signatures, is what keeps `graphql-ws`, explain, the tests and the benches out of the diff. The normalization code itself does not change, and neither does the planning logic. JSON:API keeps calling `plan_query_request` with no cache, because it is not on the north star's path.

## How each cache's benefit is measured, and when it is dropped

Each cache is built in its own ticket, with its own numbers. The parse and normalized-query caches come first, together, because the normalized lookup is what lets the parse cache be skipped. The plan cache comes second.

1. **Instruction counts** (a new `iai_tier1` bench target, so it joins the gate, `cargo xtask bench-gate`). For each of the six queries of `engine/benches/execute.rs`, plus a variables variant of each, it measures:
   - the stage uncached (parse, normalize, or `query_to_plan` per root field),
   - the **hit path** (building the key, lookup, and `Arc` clone or tree clone),
   - the **miss overhead** (building the key, a failed lookup, and the insert, on top of the stage).
2. **Wall clock, end to end** ([ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md)). `cargo xtask bench` with the caches on and off, on the smoke workload and on a new workload, `crates/latency-harness/workloads/variables.json`. That workload sends GraphQL variables with values drawn from a fixed set, so hits and misses both happen, and two roles with several users each, so the plan cache's per-user keys are exercised. Each profile (one pinned core, all cores) gets at least five runs per variant, because one all-cores smoke run spread 22 % ([As built: the client-side end-to-end latency harness](0005/as-built/5-client-side-latency-harness.md)). "Off" is a build-time cargo feature of the engine, `tier1-cache/off`. It is not a user-facing switch.
3. **Memory.** dhat at the bounds, reported in the build ticket's PR.

**A cache stays** only if all three hold:

- its hit path costs at most half the instructions of the stage it replaces, on the median bench query,
- its miss overhead is at most 10 % of the stage,
- with it on, end-to-end p50 and p99 are no worse than with it off beyond the run-to-run spread on any workload, and better on at least one.

Otherwise it is dropped, and its upstream seam is removed with it. The plan cache has the most at risk: on a hit it clones the whole tree, and the research note notes that a clone may cost a good part of planning. The parse cache's gain is only on normalized misses. If the variables workload shows that it rarely hits, it goes.

## Considered options

- **The spec's keys: variables *shape*, session-variable *shape*, and a plan template with holes.** This needs the variable-binding split. That is 1,800 to 3,000 lines for GraphQL variables and 600 to 1,100 more for session variables, in about 25 upstream files. It still cannot make structural variables (`where` objects, `node(id:)`, `_entities`) or authorization-rule conditions into holes ([research note](../research/0024-variable-binding-split.md#options-and-diff-size-estimates)). Every workload we have puts its values in the query text, so a shape key would hit no more often than a value key.
- **The split inside normalization only (prepare once, bind per request).** About 600 to 900 lines, and it saves only part of normalization. Revisit it only if the variables workload shows a low hit rate and normalization as a visible share of engine overhead.
- **blake3 digests as keys.** These would be smaller keys, at the cost of a hash on every request and a collision risk (negligible, but nonzero) on a path where a collision would serve another role's normalized operation. Exact keys cost only the input's bytes, which are small next to the values.
- **Hashing the OpenDD query through `serde_json`.** Ruled out: the untagged `ComparisonOperator::Custom` makes two different queries serialize to the same JSON.
- **A plan cache keyed per role, with session-variable values patched in afterwards.** Ruled out because authorization-rule conditions make some session variables structural.
- **Caching whole `plan_query_request` results.** That would serve only JSON:API and MCP. GraphQL plans root field by root field through `query_to_plan`.
- **A metadata version in every key, with shared caches.** This adds bytes to every key and keeps an old version's entries until they are evicted. Owning the caches with the state frees them with it.
- **quick_cache instead of moka.** It is the fallback above. moka is chosen because phase 5 needs it anyway and its TinyLFU admission suits per-user plan keys.

## Consequences

- **This departs from spec 05's tier table**, and the spec should follow once this is accepted:
  - the normalized query is keyed on variable values, not their shape;
  - "Plan template" becomes "Plan cache", keyed on all session variables plus the forwarded header values;
  - "metadata version" becomes "a cache instance per metadata version".

  Spec 03, stages 3 and 4, and spec 02's "5 µs on plan-cache hit" refer to the same caches. The spec is Paul's to edit, so this ADR does not change it.
- **This stretches [ADR 0008](0008-caching-is-opt-in-and-guarded.md) and the `CONTEXT.md` term "Tier 1 cache"** ("a pure function of metadata and query text"). The normalized query also depends on variable values, and the plan on session variables and forwarded headers. They are still pure functions that hold no data and cannot go stale, so this ADR keeps them in tier 1, always on. The build ticket rewrites the glossary entry and replaces "plan template" with "plan cache".
- The plan cache is the one tier 1 cache with per-user keys. Its failure mode, a key missing an input, would serve one user's permission-filtered plan to another. That is the same leak the result cache guards against. So this ADR proposes that the plan cache also obeys the result cache's global kill switch, `MOKEQL_CACHE=off` (spec 05), while the parse and normalized-query caches stay on regardless. That is Paul's to confirm (below).
- Two build tickets come out of this when phase 1 is sliced: "parse and normalized-query caches" and "plan cache". Each includes its benches, its part of the property test, its dhat numbers and its keep-or-drop verdict.
- [ADR 0014](0014-serialize-straight-from-rowset.md)'s GraphQL output shape is a pure function of the normalized operation and the role, so it can later hang off the normalized-query entry. That is left to its build ticket.

## Questions for Paul

1. Should the plan cache, whose keys are per session, obey the global kill switch `MOKEQL_CACHE=off`, as proposed above? Or is it always on like the other tier 1 caches? Or does it need a switch of its own, and if so, what is it called?
2. Do operators need a setting for the tier 1 bounds (80 MiB in all by default), and what is it called? Until you say, the bounds are constants.

## Notes as built

- [As built: the normalized-query cache, and the parse cache dropped (#85)](0015/as-built/85-parse-and-normalized-query-caches.md)
- [As built: the plan cache, built, measured and dropped (#87)](0015/as-built/87-plan-cache.md)
