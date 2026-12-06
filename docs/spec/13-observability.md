# 13 Observability

Part of [MokeQL spec v0.8](README.md).

## Observability

- Reuse `tracing-util` spans: add an MCP request span where `graphql_request_tracing_middleware` sits, with static names and attributes (`mcp.method`, `mcp.tool`, role), so nothing gets formatted when a span isn't sampled.
- Child spans for plan, execute and NDC come free from the shared pipeline.
- Metrics: latency histograms per tool and role (the same numbers the targets use), errors, rows returned.
- `query-usage-analytics` records and the optional audit log go through a bounded channel to a background writer, never on the request path.
