# MokeQL spec v0.8: instant MCP on Hasura v3

**Version:** v0.8, 2026-12-05: v0.7 plus Paul's answers to the open questions ([16](16-open-questions.md)).
**Source:** converted from Paul's spec page "MokeQL spec v0.7: instant MCP on Hasura v3" (exported as `mokeql-spec-v0.7.page.tsx`), then updated in this repository with Paul's decisions of Dec 5, 2026, each marked where it lands and linked to its ticket. It is the newest and only full MokeQL spec: where anything else in this repository disagrees with it, the spec wins. The page's sections are grouped into the numbered files below; their text, tables and decisions are carried over unchanged apart from those marked decisions, with the page's diagrams as Mermaid.

Product and technical spec for MokeQL: the Hasura v3 engine only, all Rust, with an MCP server generated from the same OpenDD metadata. Success is client-observed end-to-end latency. Built from a read of pyowell/mokeql on Nov 9, 2026.

**Reading notes.**

- **`x-hasura-*` names are upstream names only.** Where the rebranding tables ([08](08-rebranding.md)) and other sections name `x-hasura-*` headers, session variables or claims, `X-Hasura-*` headers or `hasura.io` URLs, they describe what upstream uses and what MokeQL renames. MokeQL itself sends and accepts only `x-mokeql-*` names, with no `X-Hasura-*` compatibility ([ADR 0003](../adr/0003-x-mokeql-headers-only.md)).
- **Paths.** The spec was written against the GitHub fork, where the engine lived under `v3/`. Since the subtree split the engine is the repository root, so a path such as `v3/crates/engine/src/routes.rs` is now `crates/engine/src/routes.rs`. Line numbers are as read on Nov 9, 2026 and drift as upstream moves.
- **"The fork".** Sections written before v0.7 call the repository "the fork". As of v0.7 MokeQL is a standalone, non-fork repository made by `git subtree split` ([06](06-repository-and-upstream-sync.md), [ADR 0001](../adr/0001-standalone-v3-only-repo-from-a-subtree-split.md)).
- **Hypotheses.** The spec marks what it has not verified ("hypothesis", "unverified"). Treat those as questions for a measurement or a research ticket, not as facts.

## Key decisions

- **v3 only, standalone repository** (Nov 9 and Dec 5, 2026): `git subtree split --prefix=v3` of hasura/graphql-engine, a new non-fork `pyowell/mokeql`, upstream tracked by a sync script and a patch list ([06](06-repository-and-upstream-sync.md)).
- **Rust only** (Nov 9, 2026): no Python anywhere, in code, tests, tooling or shipped connectors; the MCP server layer is our own on axum 0.7, with rmcp in tests only ([07](07-rust-only.md)).
- **Speed is the goal; the north star is client-observed end-to-end latency** (Nov 9, 2026): measurement comes first and every later change shows numbers ([02](02-north-star-and-latency-budget.md), [15](15-roadmap.md)).
- **Only `x-mokeql-*` names, clean break** (Nov 9, 2026), and **rebranding in two phases** with Apache-2.0 attribution kept and a CI guard ([08](08-rebranding.md)).
- **MCP frontend inside the engine**, compact (progressive) tool discovery as the large-graph default (Dec 5, 2026) ([10](10-mcp-frontend.md), [01](01-product-overview.md) on mcpfs).
- [ADR 0029 · MCP working sets](../adr/0029-mcp-working-sets.md) (Paul, Dec 13–14, 2026). [Private HTTP resources](10-mcp-frontend.md#working-sets-phase-6) have a [separate state budget](02-north-star-and-latency-budget.md#working-set-budget).
- [ADR 0030 · Selective MCP writes](../adr/0030-selective-mcp-writes.md) (Paul, Dec 13, 2026). Phase 6 adds per-role opt-in after read-only v1, mandatory previews, destructive confirmation, principal audit and local cache invalidation.
- [ADR 0031 · Mandatory entitlement stage](../adr/0031-mandatory-entitlement-stage.md) (proposed ADR; rules decided by Paul, Dec 13, 2026). Paul decided that tokens carry a stable user ID and no permission lists, and that Phase 6 resolves entitlements server-side after authentication on every path. The ADR's design and defaults are proposed.
- **No LLM on the request path**: the smart planner is deterministic; AI only works offline ([04](04-smart-planner.md)).
- **Result caching is opt-in and guarded** ([05](05-caching.md)), configured per model, since v3 GraphQL has no engine-side result cache to mirror (Paul, Dec 5, 2026).
- **Paul's answers of Dec 5, 2026** ([16](16-open-questions.md)): the benchmark workload is Postgres with a small sample schema; MCP v1 is read-only; the first users are Paul's own agents and IDE, outside agents later; connectors follow the GraphQL side's NDC model and databases; context covers business rules, glossary, guardrails, outside docs, relationships and column definitions, not example queries; a one-time Hasura metadata converter is in scope; MokeQL metadata may diverge from stock v3; persisted queries are optional, for speed; working sets are supported in memory and as temp tables. Paul chose `mokeql.com` on Dec 12, 2026 ([#33](https://github.com/pyowell/mokeql/issues/33)). The NOTICE copyright holder is still open.

## Documents

| # | Document | What it covers |
|---|---|---|
| 01 | [Product overview](01-product-overview.md) | Goals and non-goals, prior art, mcpfs |
| 02 | [North-star metric and latency budget](02-north-star-and-latency-budget.md) | The metric, the per-stage budget, other system targets (proposed, not measured), high-concurrency targets for about 500,000 sessions (proposed, to measure) |
| 03 | [Request pipeline](03-request-pipeline.md) | The upstream v3 GraphQL path stage by stage, with likely costs and optimizations |
| 04 | [Smart planner](04-smart-planner.md) | Deterministic decomposition on the request path, AI offline, PlannerHint |
| 05 | [Caching](05-caching.md) | Cache tiers, CachePolicy, in-process or shared, `@cached`, failure modes and guards, Hasura's caching plugin reviewed |
| 06 | [Repository and upstream sync](06-repository-and-upstream-sync.md) | Where the fork stood, stripping to v3 only, the subtree split, the standalone open-source repository |
| 07 | [Rust only](07-rust-only.md) | Python inventory, new crates and versions, our own MCP layer on axum 0.7 |
| 08 | [Rebranding](08-rebranding.md) | Inventory of Hasura references, phase A and phase B, legal and attribution, the brand-check CI guard |
| 09 | [Architecture](09-architecture.md) | Diagram and where the MCP frontend plugs into the engine |
| 10 | [MCP frontend design](10-mcp-frontend.md) | Design for speed, generated tools, compact mode, resources and prompts, transport, auth and roles |
| 11 | [New metadata kinds](11-metadata-kinds.md) | McpConfig, AgentContext, Glossary, AgentPrompt; sidecar loader or open-dds variants |
| 12 | [Permissions](12-permissions.md) | How permissions apply to MCP discovery and calls |
| 13 | [Observability](13-observability.md) | Spans, metrics, analytics off the request path, [HTTP audit log](../audit.md) |
| 14 | [Benchmarking plan](14-benchmarking-plan.md) | Layers and tools, baseline against upstream, CI gates, expensive checks on demand |
| 15 | [Roadmap](15-roadmap.md) | Phases 0 to 7, each with a "done when" |
| 16 | [Open questions for Paul](16-open-questions.md) | Paul's answers of Dec 5 and Dec 12, 2026, and the remaining open question |
| 17 | [Post-quantum security](17-post-quantum-security.md) | Threat model, crypto inventory, costs, targets PQ1 to PQ9, phased plan, decisions and open questions ([ADR 0022](../adr/0022-hybrid-post-quantum-by-default.md)) |

## Changelog

- v0.8 (Dec 5, 2026): Paul answered the open questions. Benchmark workload: Postgres with a small sample schema. First users: Paul's own agents and IDE; outside agents and OAuth later. MCP v1 is read-only. Caching mirrors v3 GraphQL, which has no engine-side result cache, so it is configured per model. Connectors follow the GraphQL side's NDC deployment model and databases. Context covers business rules, glossary, guardrails, outside docs, relationships and column definitions, not example queries. A one-time Hasura metadata converter is in scope. Metadata may diverge from stock v3. Persisted queries are optional, for speed. Working sets are supported in memory and as temp tables. Paul later chose `mokeql.com` (Dec 12, 2026). The NOTICE copyright holder is still open. New ADRs 0010 and 0011.
- v0.7 (Dec 5, 2026): decided MokeQL becomes a standalone repo, not a GitHub fork. Added an Open-source repository section covering the subtree split method, repo renames, upstream sync, Apache-2.0 obligations, community files and the local checkout. The open question on new repo or replacing the default branch is resolved. Auth and roles now names the role header `x-mokeql-role`.
- v0.6 (Dec 5, 2026): reviewed OpenAI's mcpfs, which mounts MCP servers as a read-only filesystem. It does not change the architecture: mcpfs is a client-side adapter, and MokeQL stays an MCP server inside the engine that mcpfs can mount. Changes: compact (progressive) tool discovery is the default for large graphs, with per-model tools for small graphs or as an opt-in; context metadata is browsable as `mokeql://` resources; working-set outputs are planned as readable, paged resources; tool arguments are designed to work as named CLI options; an mcpfs mount is a compatibility test. Added an mcpfs section.
- v0.5 (Nov 9, 2026): MokeQL sends only `x-mokeql-*` headers, with no `X-Hasura-*` compatibility. Added a rebranding section: an inventory of every Hasura reference in `v3/`, phase A (user-facing renames now) and phase B (internal renames later), Apache-2.0 attribution, and a CI guard.
- v0.4 (Nov 9, 2026): added the `@cached` directive (client opt-in within CachePolicy limits, response headers, clear endpoint, MCP option) and a review of Hasura's engine-plugin-caching with a keep, change or drop verdict per idea.
- v0.3 (Nov 9, 2026): the north star is client-observed end-to-end latency, with targets recast as a budget per stage. Added a stage-by-stage walkthrough of the v3 pipeline, a smart planner section (deterministic splitting on the request path, AI only offline), a layered caching strategy, and a roadmap that starts with measurement.
- v0.2 (Nov 9, 2026): speed is now the top-level goal, with proposed targets and a benchmark plan. Hasura v2 is removed and v3 moves to the repo root. Rust only. Mutation confirmation, runtime PII masking, sample-row resources and duplicate text output are dropped or deferred because they cost speed.
- v0.1 (Nov 9, 2026): first pass.

## Sources

- [pyowell/mokeql (fork)](https://github.com/pyowell/mokeql) (github.com)
- [Multiple frontends RFC](https://github.com/hasura/graphql-engine/blob/master/v3/rfcs/multiple-frontends.md) (github.com)
- [hasura/promptql-mcp](https://github.com/hasura/promptql-mcp) (github.com)
- [hasura/ndc-mcp-ts](https://github.com/hasura/ndc-mcp-ts) (github.com)
- [Bridging AI and enterprise data with PromptQL x MCP](https://promptql.io/blog/bridging-ai-and-enterprise-data-with-promptql-x-mcp) (promptql.io)
- [husamabusafa/hasura_mcp](https://github.com/husamabusafa/hasura_mcp) (github.com)
- [MCP authorization spec (2026-07-28)](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) (modelcontextprotocol.io)
- [Official MCP Rust SDK (rmcp)](https://github.com/modelcontextprotocol/rust-sdk) (github.com)
- [rmcp on crates.io](https://crates.io/crates/rmcp) (crates.io)
- [oha HTTP load generator](https://github.com/hatoo/oha) (github.com)
- [iai-callgrind](https://github.com/iai-callgrind/iai-callgrind) (github.com)
- [goose load testing](https://github.com/tag1consulting/goose) (github.com)
