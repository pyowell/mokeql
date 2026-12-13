# As built: opt-in role labels for result-cache counters (#236)

Under [ADR 0020](../../0020-session-and-cache-model-for-high-concurrency.md).

Paul decided on Dec 13, 2026 to keep model names and omit role names by
default. The unauthenticated `/metrics` route again “names no token, user
or role” by default, as promised in [the verified-token cache note](166-verified-token-cache-counters.md).
Each scrape sums [result-cache counters](../../0008/as-built/236-mcp-result-cache.md)
across roles for each model and event or eviction cause. Cache keys and
the per-role counters stay unchanged.

Operators can explicitly opt in with `--metrics-role-labels on` or
`MOKEQL_METRICS_ROLE_LABELS=on` **only when a network allow list or
authentication protects `/metrics`**. This exposes configured role names,
including those with zero counts. SIGHUP keeps the startup setting and
resets result-cache counters with the catalog.
