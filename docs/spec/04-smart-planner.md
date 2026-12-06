# 04 Smart planner

Part of [MokeQL spec v0.8](README.md).

## Smart planner

Breaking up a long query can help, but how it's done matters. There are two very different ways to add "intelligence" to planning:

|  | Deterministic, cost-based | LLM in the loop |
|---|---|---|
| Added latency | Microseconds, in-process | Hundreds of ms to seconds per call (hypothesis, typical hosted-model latency) |
| Repeatable | Same input, same plan | Not guaranteed |
| Correctness | Plans are provably equivalent | Can produce wrong or unsafe plans |
| Where it runs | On the request path | Offline only |

> **Rule**: No LLM call ever sits on the request path. AI works offline and produces metadata, plans and cost models that run as plain in-process Rust.

### Deterministic decomposition

- Split independent subtrees (root fields, sibling remote joins) and fetch them in parallel.
- Batch cross-connector join keys (upstream already does) and chunk very large fan-outs into parallel batches.
- Partial results: GraphQL allows data with errors (`GraphQLResponse::partial`, `lang-graphql/src/http.rs` line 101), so a branch that times out can return an error while the rest returns (opt-in).
- Push down or split: rules from connector capabilities first, then a cost model using row estimates. NDC has no standard statistics endpoint (unverified), so estimates come from PlannerHint metadata or offline-learned stats.

### When splitting helps or hurts

**Helps**

- Independent subtrees that can run at once
- Cross-connector joins, which must split anyway
- Huge fan-out that can be chunked in parallel
- A slow source mixed with fast ones (partial results)

**Hurts**

- Joins inside one database: its optimizer and one round trip win
- Every extra round trip adds connector latency
- Parts no longer read one consistent snapshot
- Moves rows into engine memory to join them
- Small queries, where planning costs more than it saves

### AI offline, at build time

- Analyze query logs and traces (`query-usage-analytics` plus spans) to suggest indexes and materialized views.
- Precompile plans for the top operations and ship them with metadata as persisted queries.
- Emit PlannerHint metadata: row estimates, pushdown or split per relationship, parallelism, chunk size.
- Train a small cost model offline and export it as coefficients or lookup tables evaluated in nanoseconds in Rust.
- Suggestions land as reviewed metadata changes, never applied live.

```yaml
kind: PlannerHint            # MokeQL kind; often generated offline, reviewed in a PR
version: v1
definition:
  target: { model: Orders }
  rowEstimate: 5000000
  relationships:
    customer: { strategy: pushdown }          # same DB: let it join
    reviews:  { strategy: split, parallel: true, chunkSize: 1000 }
  partialResults: allow       # return what finished if a branch times out
  source: offline-analysis    # provenance, never applied live
```
