---
status: accepted
---

# We write the MCP JSON-RPC layer ourselves on axum 0.7; rmcp is a test dependency only

MCP is a small JSON-RPC protocol. Writing that layer ourselves, on the engine's axum 0.7, lets per-role `initialize`, `tools/list`, `resources/list` and `prompts/list` be served as prebuilt bytes with only the JSON-RPC id written around them, and keeps a second axum, schemars 1 and reqwest 0.13 out of the build. The official Rust SDK, rmcp, runs in tests as a client that checks we follow the protocol. Transport is stateless Streamable HTTP (one POST, an `application/json` reply, SSE only when a tool streams progress) plus a `mokeql mcp-stdio` subcommand; the old two-endpoint HTTP+SSE transport is not supported.

Spec: [07 Rust only](../spec/07-rust-only.md), [10 MCP frontend design](../spec/10-mcp-frontend.md) ("Transport").

## Notes as built

- [As built: MCP over stdio](0007/as-built/207-mcp-stdio.md)
