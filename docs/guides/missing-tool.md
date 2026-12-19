# Find out why a model has no MCP tool

Check whether a tool disappeared because of the [role](../learn.md#roles-and-session-variables),
[compact mode](../learn.md#compact-mode) or an exposure rule. Use the
[stdio quick start](../quick-start.md#mcp-over-stdio) shell and its sample files.

## Compare discovery with a direct call

Send [`tools/list`](../reference/mcp.md#toolslist) and
[`tools/call`](../reference/mcp.md#toolscall) in the same
[child process](../reference/cli.md#mcp-stdio). Ask for
[`query_articles`](../reference/mcp.md#query_model) as `user`.
This [tested exchange](../../crates/engine/tests/mcp_stdio.rs)
checks denial without contacting the connector.

```bash
"$bin" mcp-stdio --metadata-path "$metadata" --authn-config-path "$auth" --role user <<'RPC' |
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"query_articles","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
RPC
  jq -se '.[0].id == 2 and [.[0].result.tools[].name] == ["query_notes"]
    and .[1].id == 4 and .[1].error.code == -32602'
```

Expect `true`. Compare the [GraphQL fields](../quick-start.md#graphql)
with the [permissions in the fixture](../../crates/engine/tests/mokeql_names/metadata.json).
Only `editor` has select access to Articles.

## Check your deployment

1. Repeat discovery with the affected caller's credentials. If the list
   contains [`list_models`](../reference/mcp.md#list_models), call it
   and look for the exact model name before searching for a per-model tool.
2. If both frontends omit the model, check [`ModelPermissions`](../reference/metadata.md#modelpermissions)
   and [`TypePermissions`](../reference/metadata.md#typepermissions).
   If only MCP omits it, check global and role [`McpConfig`](../reference/metadata.md#mcpconfig)
   exposure against the qualified name.
3. After an approved change, check the [published version](../metadata-reload.md#when-a-change-takes-effect).
   Repeat discovery and check the denied role again before sharing the deployment.
