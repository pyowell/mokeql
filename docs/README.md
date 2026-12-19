# MokeQL documentation

## Quick starts

Start with the [sample files and binary](quick-start.md#install). Choose the result you want.

| Mode | First result |
| --- | --- |
| [GraphQL](quick-start.md#graphql) | List query fields for one role |
| [GraphQL over WebSocket](quick-start.md#graphql-over-websocket) | Run a query on an open socket |
| [JSON:API](quick-start.md#jsonapi) | Find a collection in OpenAPI |
| [MCP over HTTP](quick-start.md#mcp-over-http) | Discover a read tool on a running server |
| [MCP over stdio](quick-start.md#mcp-over-stdio) | List tools from a child process |
| [Metadata converter](quick-start.md#metadata-converter) | Check a file without changing it |
| [Release review](quick-start.md#release-review) | Compare permission changes offline |

Ready to fetch rows? [Run the Postgres sample](self-hosting.md) and compare the same album in GraphQL and MCP.

## Learn

Follow [one model from metadata to a response](learn.md). Start with
[what a role can see](learn.md#roles-and-session-variables), then explore
[tool discovery](learn.md#per-role-catalog), [publishing changes](learn.md#metadata-version)
and [where time goes](learn.md#end-to-end-latency).

## Guides

- **Connect data** — [Build and run the server](self-hosting.md#choose-an-installation), [configure Postgres](postgres-connector.md), [qualify SQL Server](sqlserver-connector.md), [convert existing files](self-hosting.md#migrate-existing-metadata).
- **Connect clients** — [Launch a local client](mcp-stdio.md), [protect HTTP MCP with OAuth](mcp-oauth.md), [add model context](metadata/agent-context-glossary.md), [publish a prompt or skill](metadata/agent-prompts.md).
- **Check access** — [Diagnose a missing tool](guides/missing-tool.md), [trial a webhook filter](guides/entitlements-webhook-pilot.md), [prepare authentication](auth.md), [configure an entitlement provider](metadata/entitlement-provider.md).
- **Review changes** — [Compare and validate a release](metadata/release-review.md), [reload metadata](metadata-reload.md), [roll back a release](metadata/release-review.md#emergency-rollback).
- **Test as a user** (optional private build) — [Review operator grants](operator-grants.md), [configure trusted issuer lookup](trusted-issuer-lookup.md), [run a private preview](preview-listener.md), [trace an attempt](preview-journal.md).
- **Operate a node** — [Investigate 503s](self-hosting.md#distinguish-a-full-node-from-a-busy-one), [check cache bypasses](metadata/cache-policy.md#runtime), [collect HTTP audit records](audit.md#http-audit-log), [review entitlement decisions](access-audit.md), [package a release](release.md).

## Reference

- [Commands, options and environment variables](reference/cli.md)
- [HTTP routes, WebSockets and response headers](reference/http.md)
- [MCP methods, tool arguments and resource URIs](reference/mcp.md)
- [OpenDD objects and MokeQL kinds](reference/metadata.md)

## Contributing

Find the [code layout](architecture.md), [role annotations](roles-and-annotations.md),
[Rust error conventions](errors.md), [glossary](../CONTEXT.md) and
[design specification](spec/README.md). The specification includes planned work.
