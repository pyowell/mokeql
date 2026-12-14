# As built: MCP write principal and journal

[ADR 0030](../../0030-selective-mcp-writes.md) · [#258](https://github.com/pyowell/mokeql/issues/258)

## Authentication

[Authentication](../../../../crates/auth/) exposes the same optional
`Identity::principal()` before role selection, including role emulation.
Equality and hashing use the exact issuer and subject. Each must be a
nonblank string of at most 512 UTF-8 bytes without control characters.
Debug output redacts the pair. Neither part becomes a session variable,
trace attribute, HTTP audit field, catalog key or metric label.

- JWT uses the signed top-level `sub` only when a string `iss` exactly
  matches the configured issuer. An unpinned issuer could otherwise claim
  another mode's namespace. Missing or unusable identity leaves ordinary read
  authorization intact. The [bounded verification cache](../../0020/as-built/156-verified-token-cache.md)
  retains the same principal on hits. There is no new session store.
- [Protected MCP](../../../../crates/engine/src/mcp_route/oauth.rs) keeps its
  resource, issuer, role and scope checks. Both HTTP paths carry Identity
  in request extensions alongside the resolved Session.
- Both webhook versions accept the trusted response member
  `"x-mokeql-principal":{"issuer":"directory","subject":"user-7"}`.
  The hook must authenticate the caller and control the namespace. Use the
  JWT pair only when the two identities really denote the same caller.
  The field stays out of the variable map. The corresponding request header
  is rejected before webhook forwarding and during session resolution.
- Fixed noAuth and [stdio](../../../mcp-stdio.md) have no verified principal.
  A user variable or shared role cannot supply one. A local identity remains
  undecided in [ADR 0031](../../0031-mandatory-entitlement-stage.md#for-paul-to-confirm).

## Audit and recovery

The [write journal](../../../../crates/engine/src/write_journal.rs) accepts
trusted context and a compiled grant. Its interface has no argument, token,
row or free-form error field. Each operation can span several attempts.
A fresh attempt ID ties the intent to its outcome. Only an acknowledged
intent returns a guard. Dropping it records cancellation. An interrupted
execution stays open because the connector could have committed.

One exclusive writer permits one outstanding intent. Recovery streams
[checkpointed records](../../../../crates/engine/src/write_journal/storage.rs)
and retains at most that intent. Reconcile against the connector's atomic
receipt before resuming. Missing evidence cannot prove rollback. See
[operator instructions](../../../audit.md#durable-mcp-write-journal).

The [grant compiler](257-write-grants.md) still rejects every nonempty
grant. Tests drive the journal directly. Connector receipts, cache
invalidation and dispatch wiring belong to later tickets.
