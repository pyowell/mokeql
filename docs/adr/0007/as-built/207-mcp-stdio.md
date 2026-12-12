# As built: MCP over stdio

[ADR 0007](../../0007-own-mcp-layer-on-axum.md) · [#207](https://github.com/pyowell/mokeql/issues/207) · [Client setup](../../../mcp-stdio.md)

The binary dispatches `mcp-stdio` before starting HTTP or installing the
server's stdout tracer. It calls the server's `load_state` once. Shared
metadata and auth warnings now go to stderr for both entry points. The
child reads one bounded line at a time, flushes each reply and exits on EOF.

The local launcher selects a role and supplies a v3 or v4 `noAuth` config
with the same role and fixed session variables. This choice lets a local
client reuse the server's config format and role authorization. A different
role or another auth mode fails startup. No request can select a new identity.
Paul can revisit the fixed-role choice if local clients need token auth.

`mcp::handle_stdio` reads the same JSON-RPC envelope as a headerless POST.
It selects 2026-07-28 from the request's version and capabilities in
`params._meta`. Legacy clients can initialize and send requests without
those fields. Both transports use the existing dispatchers and the same
per-role catalog. Stdio shares the tool decoder that takes a name from the
body with legacy HTTP. Modern HTTP keeps its one-pass decode with `Mcp-Name`.

The offline integration tests launch the binary, including a loopback
connector for successful calls. The mcpfs compatibility test also launches
it for both roles in each tool mode and compares the mounts with the same
HTTP reference, including help, named arguments, rows and resource files.
