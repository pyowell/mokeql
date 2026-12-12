---
status: proposed
---

# Defer SQL Server verification until a maintained Rust connector is available

Keep SQL Server **unverified** for both `/graphql` and `/mcp`. The
[connector audit](../research/0206-sql-server-connectors.md) found one
Rust candidate, `ndc-sqlserver`. Its last release was in July 2025. A
November 2026 security update is still pending and leaves further dependency
upgrades outstanding. Pinning that release would leave MokeQL relying on
fixes without a release date. The other registry entry, `sqlserver-promptql`,
uses JDBC, outside [ADR 0002](0002-rust-only.md).

Both frontends use the [same NDC services](../spec/03-request-pipeline.md).
An operator can still supply a connector. Even when the
[NDC version is compatible](../../crates/metadata-resolve/src/stages/data_connectors/types.rs#L141-L179),
we need end-to-end tests to check that each frontend preserves SQL Server
values and enforces role permissions.

## Options

- **Adopt a maintained release** of the existing Rust connector or a community
  alternative. Prefer this route. Recheck the distribution terms, release
  history and handling of dependency advisories before pinning a version.
- **Fund maintenance** if the existing connector remains the closest fit.
  That would cover dependency upgrades, a patched release and someone to
  maintain it after the first verification run.
- **Write a Rust connector later** as a separate project if neither route
  works. We would own SQL translation, type mapping and ongoing NDC support.

This is a technical decision for [#206](https://github.com/pyowell/mokeql/issues/206)
on December 12, 2026. Paul can overrule the assessment of release readiness.

## Notes as built

- [As built: SQL Server connector audit](0024/as-built/206-sql-server-connector-audit.md)
