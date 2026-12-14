# 13 Observability

Part of [MokeQL spec v0.8](README.md).

## Observability

- Reuse `tracing-util` spans: add an MCP request span where `graphql_request_tracing_middleware` sits, with static names and attributes (`mcp.method`, `mcp.tool`, role), so nothing gets formatted when a span isn't sampled.
- Child spans for plan, execute and NDC come free from the shared pipeline.
- Report latency, errors and rows returned. Omit role names on `/metrics` by default ([As built: opt-in role labels for result-cache counters](../adr/0020/as-built/236-metrics-role-labels.md)).
- `query-usage-analytics` records and the optional audit log go through a bounded channel to a background writer, never on the request path.

### Phase 6 entitlements

Count [entitlement cache](../adr/0031-mandatory-entitlement-stage.md#measurement-and-audit) hits, misses, refreshes and failures and measure source latency. No role or user names on `/metrics` by default. Keep values out of telemetry. Measure the proposed opt-in access audit through the protected write journal separately from HTTP audit.

### Write audit

The [optional HTTP audit](../audit.md) stays principal-free and may drop
events. Independently, [Phase 6 MCP writes](../adr/0030-selective-mcp-writes.md#always-on-write-audit)
always require durable audit on HTTP and stdio, even with
`MOKEQL_AUDIT_LOG=off` or tracing unsampled. Cover previews, refusals,
confirmation rounds, execution, cancellation and failure. Record the trusted
principal and role, operation and attempt ids, time, transport, Command,
metadata revision, phase, confirmation, affected tags, duration and typed
outcome. Refuse an unidentified writer. Never log credentials, handles,
claims, session values, arguments, headers, rows, prompts or free-form errors.

Require durable intent before work and an atomic receipt with the mutation.
Fail closed on audit failure. If completion is uncertain, withhold success,
invalidate locally and reconcile before resuming writes. Count outcomes,
audit failures and latency without identity or role labels.
