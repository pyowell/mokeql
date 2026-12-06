# 12 Permissions on MCP calls

Part of [MokeQL spec v0.8](README.md).

## Permissions on MCP calls

- ModelPermissions row filters, TypePermissions field access and CommandPermissions all apply, because every call goes through `plan_query_request` with the caller's Session.
- Discovery is filtered too: tools, field enums, relationships, resources and prompts are built per role.
- AgentContext guardrails only narrow access: max rows and required filters, checked while arguments are decoded. They never grant anything the role lacks.
- PII is hidden with TypePermissions, which is free at plan time; per-row masking at runtime is dropped for speed.
- Mutating Commands need explicit opt-in through the McpConfig `mutations` policy, and carry `destructiveHint` so the client confirms. There is no server-side confirmation round trip.
- Admin and metadata tools are never exposed over MCP.
