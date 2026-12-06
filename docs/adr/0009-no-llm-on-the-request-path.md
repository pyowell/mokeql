---
status: accepted
---

# No LLM on the request path: the planner is deterministic, and AI works only offline

An LLM in the loop adds hundreds of milliseconds to seconds per call, is not repeatable and can produce wrong or unsafe plans, so no LLM or embedding model ever sits on the request path. Planning stays deterministic and in-process: split independent subtrees and run them in parallel, batch and chunk cross-connector fan-out, push down or split by connector capabilities and then a cost model. AI works offline on query logs and traces, and its output (PlannerHint metadata, precompiled persisted queries, cost-model coefficients, index suggestions) lands as reviewed metadata changes, never applied live. MokeQL exposes tools; the client's LLM plans, so a natural-language-to-query agent like PromptQL is a non-goal.

Spec: [04 Smart planner](../spec/04-smart-planner.md), [01 Goals and non-goals](../spec/01-product-overview.md).

## Notes as built

None yet.
