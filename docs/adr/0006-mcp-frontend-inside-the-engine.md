---
status: accepted
---

# The MCP server is a frontend inside the engine, with compact tool discovery as the large-graph default

MCP is served by a new `crates/mcp` frontend in the engine process, at `/mcp` on the engine's port, behind the same authentication, session and plugin middleware as `/graphql`. Like the JSON:API frontend, it turns a call into an `open_dds::query::QueryRequest` and runs it through `plan::plan_query_request` and `execute`, so permissions apply unchanged and discovery is built per role. A separate MCP proxy over GraphQL would add a hop and a GraphQL parse per call; inside the engine a tool call can beat GraphQL end to end. Client-side adapters such as mcpfs mount it like any MCP server, which changes the shape of tools and resources, not the architecture. Tool discovery is progressive by default for large graphs: with `toolMode: auto`, above `compactThreshold` models the server offers `list_models`, `describe_model`, `query` and `call_command`; smaller graphs get per-model `query_<model>`, `get_<model>_by_<key>` and `aggregate_<model>` tools, and `toolMode` can force either. Tool tokens drive an agent's latency more than server time does.

MCP v1 is read-only: no procedures or mutations (Paul, Dec 5, 2026, [#39](https://github.com/pyowell/mokeql/issues/39)). Its first users are Paul's own agents and IDE, local and trusted; outside agents over the internet, and OAuth with them, come later ([#38](https://github.com/pyowell/mokeql/issues/38)). Connectors are reached the same way as from `/graphql`, with the same NDC deployment model and databases ([#36](https://github.com/pyowell/mokeql/issues/36)).

Decided Nov 9, 2026 (frontend) and Dec 5, 2026 (compact default, spec v0.6; read-only v1, first users and connectors, Paul). Spec: [10 MCP frontend design](../spec/10-mcp-frontend.md), [09 Architecture](../spec/09-architecture.md), [01 mcpfs](../spec/01-product-overview.md).

## Notes as built

None yet.
