# Connect a local MCP client over stdio

Use `mokeql mcp-stdio` when a trusted editor or CLI launches its own child
process. The child loads the same metadata as the HTTP server and opens no
listening port. Start the connectors named in the metadata first.

```sh
mokeql mcp-stdio --help
mokeql mcp-stdio --metadata-path metadata.json --role reader --authn-config-path reader.json
```

| Option | Purpose |
| --- | --- |
| `--metadata-path <PATH>` | Server metadata. Can also come from `METADATA_PATH`. |
| `--role <ROLE>` | Required. Must match the fixed role in the local auth config. |
| `--authn-config-path <PATH>` | Local auth config. Can also come from `AUTHN_CONFIG_PATH`. |

Use a separate v4 auth config such as `reader.json` with the least access the
client needs. The default mode must be `noAuth` (v3 also works).

```json
{
  "version": "v4",
  "definition": {
    "mode": {
      "noAuth": {
        "role": "reader",
        "sessionVariables": { "x-mokeql-user-id": "7" }
      }
    }
  }
}
```

Use `{}` if no session variables are needed. Names must start with
`x-mokeql-`. The engine sets `x-mokeql-role` from the role. Each child has
one session for its lifetime. Protect both files and the launch configuration.
Anyone who can change them controls the identity and connector access. Use the
authenticated HTTP endpoint for untrusted clients.

The child has no verified principal. A fixed role and `x-mokeql-user-id`
cannot establish one. The config loader rejects `x-mokeql-principal` in
`sessionVariables`. [Working sets](adr/0029-mcp-working-sets.md) are HTTP
`/mcp` only. [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898)
left any future verified stdio identity to a separate ticket.

For a client that uses `mcpServers`, put `mokeql` on its PATH and replace
the example paths with absolute paths visible to the child.

```json
{
  "mcpServers": {
    "mokeql": {
      "command": "mokeql",
      "args": [
        "mcp-stdio",
        "--metadata-path", "/srv/mokeql/metadata.json",
        "--role", "reader",
        "--authn-config-path", "/srv/mokeql/reader.json"
      ]
    }
  }
}
```

Send one JSON-RPC message per line. The child flushes each reply to stdout,
sends diagnostics to stderr and exits on stdin EOF. Notifications get no
reply. The server's `REQUEST_BODY_LIMIT` applies per message (10 MiB by
default). An oversized message ends the process with an error.

Clients using 2025-11-25 start with `initialize`. Clients using 2026-07-28
can start with `server/discover` and send the protocol version and client
capabilities in every request's `params._meta`. Both use the same per-role
catalog, read-only tools and guardrails as `/mcp`.
