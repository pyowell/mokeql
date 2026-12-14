# 12 Permissions on MCP calls

Part of [MokeQL spec v0.8](README.md).

## Permissions on MCP calls

- ModelPermissions row filters, TypePermissions field access and CommandPermissions all apply, because every call goes through `plan_query_request` with the caller's Session.
- Discovery is filtered too: tools, field enums, relationships, resources and prompts are built per role.
- AgentContext guardrails only narrow access: max rows and required filters, checked while arguments are decoded. They never grant anything the role lacks.
- PII is hidden with TypePermissions, which is free at plan time; per-row masking at runtime is dropped for speed.
- MCP v1 remains read-only. For [Phase 6 writes](10-mcp-frontend.md#selective-write-tools-after-v1), intersect the resolved role's exact McpConfig allowlist with exposure and current permissions. A GraphQL grant alone never suffices. Resolve one procedure root and reject indirect calls through documents, aliases, fragments, batching or relationships.
- Authenticate every round, bind the verified principal independently of role and session variables, and strip caller credentials before connector dispatch. A fixed role alone cannot authorize a write. On OAuth-protected HTTP require write scope in addition to existing audience, scope and role checks.
- Enforce a single-use dry run and per-call destructive confirmation server-side. Neither tool hints nor client-supplied flags authorize execution. Fail closed without [write audit](13-observability.md#write-audit).
- Admin and metadata tools are never exposed over MCP.

## Working-set authorization

[Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898)
limited [working sets](../adr/0029-mcp-working-sets.md) to HTTP `/mcp`,
required later reads to reach the owner and required immediate drop when
the owning token or session ends or is revoked, even on a cache hit.
Stdio has no verified identity and cannot expose or serve them. Reauthenticate
and run the [mandatory entitlement stage](#phase-6-entitlements) on create,
every read and drop. Require the verified creating principal (issuer and
subject), the same resolved role and every final typed session variable
unchanged. Enforce the original query permissions at creation.

Never re-filter the snapshot. Data-dependent row filters can go stale
between reads. Changed entitlements break the binding and drop the set.
Apply [immediate invalidation](../adr/0029-mcp-working-sets.md#owner-lifetime-and-immediate-drop)
to all sets on successful reload or permission change. Deny access if
ownership or current authorization cannot be verified.

[Proposed deployment rule](../adr/0029-mcp-working-sets.md#owner-node-routing)

Only for working-set create, read and drop, the entry engine uses a hash of the verified issuer and subject to select an owner from a shared node list and forwards remote calls over mutual TLS, while any non-owner destination returns `-32603` for reads or `WORKING_SET_UNAVAILABLE` for tools.

## Phase 6 entitlements

**Paul, Dec 13, 2026** ([ADR 0031](../adr/0031-mandatory-entitlement-stage.md)). Tokens carry only a stable user ID, never permission lists. JWT maps only the ID and claims needed to select a role. Every auth path must resolve entitlements immediately after authentication. With a provider, read the per-user entitlement cache and consult the configured model, API or metadata-loaded file only on a miss, expiry or new token. The stage's `x-mokeql-*` variables override all same-named inputs before existing permissions apply. Paul's default, which he can change: deny if resolution fails without a fresh matching entry.

**Proposed in ADR 0031.** With `json_session_variables`, arrays feed `_in` predicates.
