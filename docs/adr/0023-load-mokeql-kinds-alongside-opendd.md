---
status: proposed
---

# Load MokeQL kinds alongside OpenDD

The [OpenDD parser rejects unknown kinds](../research/0031-unknown-metadata-kinds.md). Use [spec 11's sidecar loader](../spec/11-metadata-kinds.md) in the engine at startup. Parse the JSON once, remove only registered MokeQL kinds from their declared scope, and let OpenDD parse everything else. Resolve references against the same resolved metadata that the engine uses for GraphQL. This keeps the upstream parser and resolver unchanged. An editor using only the OpenDD schema will still flag MokeQL kinds.

A technical decision on [#205](https://github.com/pyowell/mokeql/issues/205) under [ADR 0010](0010-metadata-may-diverge-from-stock-v3.md). Paul can overrule it.

## Scope and permissions

One versioned `McpConfig` in `supergraph.objects` governs the whole MCP catalog. Exposure narrows what permissions already allow. For example, excluding a model also removes relationships to it from the per-role catalog. A role can narrow exposure further. Resolve those choices before compiling tools and context resources, so discovery and calls agree in both tool modes.

## Notes as built

- [As built: McpConfig v1](0023/as-built/205-mcp-config.md)
