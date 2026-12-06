---
status: accepted
---

# MokeQL metadata may diverge from stock Hasura v3 metadata

MokeQL adds kinds of its own (McpConfig, AgentContext, Glossary, AgentPrompt, CachePolicy, PlannerHint) and renames user-facing names, and Paul decided that MokeQL metadata does not have to stay loadable by a stock Hasura v3 engine (Dec 5, 2026, [#41](https://github.com/pyowell/mokeql/issues/41)). Keeping a stock engine able to load it would constrain where new kinds live and how they are spelled for the sake of a user MokeQL is not built for. So compatibility with stock v3 is not a constraint on MokeQL's metadata design; what still argues for keeping upstream's own kinds unchanged is the cost of upstream syncs ([ADR 0001](0001-standalone-v3-only-repo-from-a-subtree-split.md)), not compatibility. Users coming from Hasura convert their metadata once ([ADR 0011](0011-one-time-hasura-metadata-converter.md)).

Spec: [11 New metadata kinds](../spec/11-metadata-kinds.md), [16 Open questions](../spec/16-open-questions.md).

## Consequences

- The choice between a sidecar loader and new open-dds variants for MokeQL kinds rests on merge cost and tooling only; [Does the engine reject metadata objects with an unknown kind today?](https://github.com/pyowell/mokeql/issues/31) still informs it.

## Notes as built

None yet.
