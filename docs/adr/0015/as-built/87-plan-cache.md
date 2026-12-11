# As built: the plan cache, built, measured and dropped (#87)

Under [ADR 0015: tier 1 caches](../../0015-tier-1-caches.md). Ticket: [#87](https://github.com/pyowell/mokeql/issues/87).

**Verdict.** The plan cache was built and then dropped, together with its seam, as the ticket says to do when a keep rule fails. A hit passes the ADR's rule: on the median query it costs 38.5 % of planning, and at most half is allowed. A miss fails it: the overhead on top of planning is 43.3 % on the median query, and at most 10 % is allowed. Every input is over 10 %, and the lowest is 22.9 %. No code from the ticket remains on the branch. This note and its index line in ADR 0015 are the whole change.

## What was built and measured

The build followed the ticket. All of it is now removed.

| Where | What |
|---|---|
| `plan` (new `plan_cache.rs`) | `trait PlanCache { lookup, insert }`, with `PlanLookup::{Hit(tree), Miss(key), NotCached}` and `PlanCacheKey`. |
| `plan` `types.rs`, `query.rs` | `PlanState.plan_cache: Option<Arc<dyn PlanCache>>`. `query_to_plan` consults the cache, skips `Query::Command`, and plans a miss on a fresh `PlanState`, so remote-predicate keys stay unique within each tree. `plan_query_request_with_cache` was added for MCP. |
| `graphql-ir` `plan.rs`, `graphql-frontend` `steps.rs`, `query.rs` | `generate_request_plan_with_cache` and `build_request_plan_with_cache`. `execute_query_with_caches` passed the cache down. |
| `tier1-cache` (new `plans.rs`) | `Plans`: moka with the foldhash hasher, a byte weigher, a 32 MiB bound and no TTL. A query whose encoding is over 256 KiB was not admitted. The forwarded header names were collected once per metadata version, from every model and command source's argument presets. |
| `engine` `state.rs`, `bin/engine/main.rs` | `MOKEQL_CACHE` (`--cache`): `off` turned the plan cache off, and anything else meant on, as decided on #86. |

**The key** held everything planning reads besides the metadata, through the tagged encoder of `tier1-cache`'s `key`:

- the OpenDD `Query`, so that `ComparisonOperator::Custom("_eq")` and the built-in `_eq` give different keys, as a unit test showed;
- the role;
- every session variable, by name and value, with `Unparsed` and `Parsed` kept apart;
- each forwarded header's value, or its absence. An empty value and an absent header gave different keys.

**A hit cloned the tree** out of the cache, because execution takes it by value. A miss cloned it into the cache once.

## Instruction counts (`iai_tier1`)

`cargo bench -p tier1-cache --bench iai_tier1` ran on a boat large sandbox (Linux x86_64) on Dec 11, 2026, through `.github/boat/run`. The inputs are those of #85: the six queries of `engine/benches/execute.rs` and the variables variant of each. Each bench takes the request's first root field, as admin with no headers. The cache already held 63 other entries, keyed by sessions that differ in one variable.

- **Stage**: `query_to_plan` with no plan cache.
- **Hit**: `query_to_plan` through the cache: building the key, the lookup and the clone of the tree.
- **Miss overhead**: building the key, a failed lookup, and the insert (`Arc::new` of a clone of the tree).

| Input | Stage | Hit | Miss overhead |
|---|---:|---:|---:|
| `simple_select` | 21,678 | 8,723 (40.2 %) | 9,999 (46.1 %) |
| `simple_select_variables` | 21,588 | 8,723 (40.4 %) | 9,999 (46.3 %) |
| `select_many` | 16,349 | 7,153 (43.8 %) | 7,987 (48.9 %) |
| `select_many_variables` | 16,355 | 7,169 (43.8 %) | 8,003 (48.9 %) |
| `select_many_where` | 22,555 | 8,310 (36.8 %) | 9,163 (40.6 %) |
| `select_many_where_variables` | 22,749 | 8,310 (36.5 %) | 8,779 (38.6 %) |
| `object_relationship` | 42,559 | 9,705 (22.8 %) | 10,164 (23.9 %) |
| `object_relationship_variables` | 42,559 | 9,705 (22.8 %) | 10,164 (23.9 %) |
| `array_relationship` | 50,437 | 10,225 (20.3 %) | 11,532 (22.9 %) |
| `array_relationship_variables` | 50,441 | 10,225 (20.3 %) | 11,532 (22.9 %) |
| `relay_node_field` | 16,464 | 6,189 (37.6 %) | 7,366 (44.7 %) |
| `relay_node_field_variables` | 16,638 | 6,205 (37.3 %) | 7,382 (44.4 %) |
| **Median** | **22,117** | **8,517 (38.5 %)** | **9,581 (43.3 %)** |

moka's housekeeping, run in the same pass, cost 1,045 instructions with one pending insert and 12,749 with 32. That would add about 400 instructions per miss on top of the table.

**Why a miss costs so much.** Planning is cheap: 16,000 to 50,000 instructions. The plan cache's key is not. The encoded OpenDD query alone is 439 to 811 bytes for these inputs, and the key is built on every request, hit or miss. The parts were not measured separately. But the miss overhead is only 459 to 1,307 instructions above the hit path, so the key, the lookup and one clone of the tree make up most of both. A doorkeeper, which admits a key only on its second sighting, would save only the insert's clone on a first miss. The key and the failed lookup would remain, and on these inputs they cannot fit within the 10 % allowed, about 1,600 to 5,000 instructions. That is why no change to the cache was tried before dropping it.

## Memory (dhat, `tier1_memory`)

The heap a cached tree keeps (`Arc::new` of a clone) per byte of encoded OpenDD query was measured over every model root field that plans in the engine's execution tests and in the bench inputs:

| Value | Root fields | Query bytes | Heap bytes | Aggregate | Min | Median | p90 | Max |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Query execution tree | 142 | 121,174 | 457,231 | 3.77 | 1.25 | 2.71 | 6.68 | 37.85 |

**Resident size at the bound.** The weigher used a placeholder ratio of 4, the aggregate rounded up. The cache was filled with the bench inputs' first root fields under sessions that differ in one variable:

| Cache | Bound | Entries | Weighed bytes | Heap bytes | Heap / bound |
|---|---:|---:|---:|---:|---:|
| Plan | 32 MiB | 10,000 | 31,418,620 | 37,134,320 | 1.11 |

With moka's own structures, the heap was over the bound. A kept cache would have needed a ratio of about 5 to stay under it.

## What was not run

- **The property test** (`plan_property.rs`) did not run. It had seed 87 and 10,000 cases, and checked that every weakened key fails, plus the two-remote-predicate test. The same run that measured the benches stopped compiling the crate's tests on an unrelated error in a unit test, which used open-dds's `OperatorName` through a private path. Since the cache was then dropped, there was nothing left for the test to gate, and it went with the cache.
- **The end-to-end runs** (`chinook.json` and `variables.json`, with variants main, off and branch) and **`just test`** did not run. The ticket's drop rule applied first. With no code change left, the branch is `main`, so neither could show anything. That saved one long boat run.
- **`MOKEQL_CACHE` is not added.** Under the #86 decision, its only effect is to turn the plan cache off. Without the plan cache it would do nothing.

## Proposed wording (not edited here)

- `CONTEXT.md`, "Tier 1 cache": drop "and for the plan cache also session variables and forwarded headers" and "plan cache," from the list, and point to this note.
- ADR 0015's plan-cache sections remain as the decision record. This note records that the cache did not pass the keep rule.

## If someone tries again

The miss rule cannot be met while the key re-encodes the whole OpenDD query on each request. One idea, not tried: key a plan on the normalized-query cache entry the request already found, plus the root field's alias, the session variables and the forwarded headers. The plan entry would hold that `Arc`, so a pointer could not be reused. That would serve GraphQL only, and it would still need the property test above as its merge gate.
