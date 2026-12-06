# 01 Product overview: goals, prior art and mcpfs

Part of [MokeQL spec v0.8](README.md).

## Goals and non-goals

**Goals**

- Speed first: meet the performance targets above, enforced in CI
- Instant MCP: point at the same metadata and get a working MCP server, no code
- One source of truth: Models, Commands, Relationships, Permissions unchanged
- Same auth and roles as GraphQL; an agent sees only what its role can
- New agent metadata (context: business rules, glossary, guardrails, outside docs, relationships and column definitions; not example queries, per Paul on Dec 5, 2026)
- A one-time converter for metadata written for Hasura (Paul, Dec 5, 2026)
- v3 only, all Rust
- Pull upstream v3 engine fixes cheaply

**Non-goals (for now)**

- Any Hasura v2 code, console or CLI
- Python anywhere: code, tests, tooling or shipped connectors
- A natural-language-to-query agent like PromptQL (MokeQL exposes tools; the client's LLM plans)
- An LLM or embedding model on the request path
- Features that add request-path cost without a benchmark showing they fit the targets
- Subscriptions over MCP in the MVP

## Prior art to borrow from

| Project | What it does | Take from it |
|---|---|---|
| hasura/promptql-mcp | Python MCP wrapper around the PromptQL API (thread tools); README says unstable, PromptQL v1 only | Agent-facing metadata matters; MokeQL is the open, tool-level alternative |
| hasura/ndc-mcp-ts and ndc-mcp-rs | The reverse direction: MCP servers as NDC connectors (resources become collections, tools become functions) | MokeQL can both consume MCP (via these) and serve MCP |
| PromptQlConfig (DDN) | LLM provider plus `systemInstructions` metadata | Shape of our `McpConfig.instructions` |
| husamabusafa/hasura_mcp and others | Generic MCP over a Hasura GraphQL URL: list_tables, describe, run_graphql_query | Compact tool mode; schema-as-resource |
| openai/mcpfs | Client-side adapter that mounts MCP servers as a read-only Linux filesystem (tools as commands, resources and skills as files) | Progressive discovery, browsable resources, CLI-friendly arguments; a compatibility test target |
| sanjay3290/hasura-mcp-server | Admin MCP for v2 (metadata export/apply, run_sql) | Out of scope; admin tools stay off by default |

None of these generates typed, permission-aware MCP tools inside the v3 engine from OpenDD metadata. That gap is what MokeQL fills.

## mcpfs: MCP as a filesystem

> **Verdict: no change to the architecture**: mcpfs is a client-side adapter. MokeQL stays an MCP server built into the engine, and mcpfs can mount it like any other server. What changes is how MokeQL shapes its tools and resources so they work well when an agent browses them as files.

| Property | Value |
|---|---|
| Project | https://github.com/openai/mcpfs |
| License and language | Apache-2.0, Rust |
| Created | Dec 1, 2026 |
| Status | Developer demo, not production ready |
| Mount | One or more MCP servers as a read-only Linux filesystem, through FUSE or virtio-fs |
| Tools | Executable commands that take named options or JSON input, with `--help` |
| Resources and skills | Files |
| Transports | Streamable HTTP and stdio |
| Auth | Bearer token from `MCPFS_BEARER_TOKEN` |
| Several servers | Merged `tools/`, `resources/` and `skills/` folders |
| Prompted by | https://x.com/mathieu_brglt/status/2128986533965525300 |

- Discovery: compact mode is now the default for large graphs, so a mounted `tools/` folder holds a few commands instead of thousands (see Tools generated from metadata).
- Context: schema, model cards, glossary and AgentContext are `mokeql://` resources, so an agent can `ls` and `grep` them instead of loading everything up front (see Resources and prompts).
- Working sets: stored intermediate results show up as readable, paged resources. Paul approved them on Dec 5, 2026, kept both in memory and as temp tables; the details are still to be designed.
- Arguments: flat, clearly named, well described, so each tool reads as a command with named options and useful `--help`.
- Testing: an mcpfs mount over streamable HTTP with a bearer JWT is a compatibility test (see Benchmarking plan).
