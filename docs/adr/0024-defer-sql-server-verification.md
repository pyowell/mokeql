---
status: proposed
---

# Defer SQL Server verification until a maintained Rust connector is available

Defer the SQL Server harness under [#206](https://github.com/pyowell/mokeql/issues/206),
which requires a **clean, maintained** connector before verification.
The [connector audit](../research/0206-sql-server-connectors.md) found that
`ndc-sqlserver` v2.0.2 is runnable today in a disposable sandbox. Its image
is publicly available and MokeQL [accepts its NDC version](../../crates/metadata-resolve/src/stages/data_connectors/types.rs#L141-L179).
SQL Server remains **unverified** on both `/graphql` and `/mcp`.

The vendor's November 2026 security work and plan to publish a patched
image after merge show active maintenance effort. The patch is still
blocked, further upgrades remain, and the latest release dates to July 2025.
We judge that insufficient to pass the ticket's maintenance gate. The
other registry entry, `sqlserver-promptql`, uses JDBC, outside
[ADR 0002](0002-rust-only.md).

## Options

- **Verify v2.0.2 now without adopting it.** Paul could waive the maintenance
  gate for an isolated run with synthetic data. Label the release
  **unmaintained** in the results and limit any conclusions to that version.
  This would answer how both frontends handle SQL Server values and role
  permissions without recommending the image for deployment.
- **Adopt a maintained release** of the existing Rust connector or a community
  alternative. Prefer this route. Recheck the distribution terms, release
  history and handling of dependency advisories before pinning a version.
- **Fund maintenance** if the existing connector remains the closest fit.
  That would cover dependency upgrades, a patched release and someone to
  maintain it after the first verification run.
- **Write a Rust connector later** as a separate project if neither route
  works. We would own SQL translation, type mapping and ongoing NDC support.

Paul can overrule this technical decision of December 12, 2026.
The parallel [metadata loader ticket #205](https://github.com/pyowell/mokeql/issues/205)
uses ADR 0023.

## Notes as built

- [As built: SQL Server connector audit](0024/as-built/206-sql-server-connector-audit.md)
