# As built: SQL Server connector audit

[ADR 0024](../../0024-defer-sql-server-verification.md) · [#206](https://github.com/pyowell/mokeql/issues/206) · December 12, 2026

The [audit](../../../research/0206-sql-server-connectors.md) stopped at
connector selection. No SQL Server instance or connector ran, so there are
no SQL Server passes or failures to publish in a database support matrix.
The default PR checks are unchanged.

When a release qualifies, run a separate, opt-in end-to-end harness with
synthetic data. Compare each MCP tool call with its GraphQL twin, including
what each role may see and what it must be denied. Cover decimals, dates,
times, `uniqueidentifier`, nulls, Unicode, filters, sorting, paging,
relationships and aggregates. Include an aggregate over a limited page
to check the discrepancy the audit found in the Rust connector.
Record the pinned versions and separate
passes, failures and untested cases for each frontend.
