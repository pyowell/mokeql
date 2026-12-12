---
status: proposed
---

# Defer SQL Server connector adoption after a successful one-off read

MokeQL will wait for a **clean, maintained** Rust connector before adopting
one for SQL Server or building the ongoing verification harness in
[#206](https://github.com/pyowell/mokeql/issues/206). This is a maintenance
decision. The v2.0.2 image is publicly available and MokeQL
[accepts its NDC version](../../crates/metadata-resolve/src/stages/data_connectors/types.rs#L141-L179).
Paul approved a one-off test with synthetic data on December 12, 2026.

The vendor's November 2026 security work and plan to publish a patched
image after merge show active maintenance effort. The patch is still
blocked, further upgrades remain, and the latest release dates to July 2025.
We judge that insufficient to pass the ticket's maintenance gate. The
other registry entry, `sqlserver-promptql`, uses JDBC, outside
[ADR 0002](0002-rust-only.md).

## What the test established

The [experiment record](../research/0206-sql-server-connectors.md#one-off-verification)
contains the [exact DDL and inserts](../research/0206-sql-server-connectors.md#synthetic-sql),
[GraphQL queries](../research/0206-sql-server-connectors.md#graphql) and
[MCP request bodies](../research/0206-sql-server-connectors.md#mcp).
SQL Server 2022 Developer `16.0.4335.5` used image digest
`sha256:aa8b3d8c1fcfbc2613c30c9f47df4cdb83cca7d1af3793809be23d9268dc8aff`.
`ndc-sqlserver` v2.0.2 (manifest list
`sha256:65046bf5d6b55e91cda331fc361217eca99018e34e294515decf0fc22817c6ae`)
reported NDC `0.1.6` at `/capabilities`.

All seven requests passed. GraphQL introspection found four query fields.
MCP listed four tools and three resources, then returned the schema and
the Albums model card. Filtering on album 12 and selecting its artist
returned exactly this row through both `/graphql` and `/mcp`.

```json
{"AlbumId":12,"Title":"Café 月","Artist":{"Name":"Luna Azul"}}
```

Startup warned about five nullable mappings until the temporary metadata
matched the non-null columns. No endpoint request failed. One admin read
does not establish role isolation, aggregate semantics, paging or general
type coverage. We make no production recommendation.

## Options

- **Verify v2.0.2 without adopting it.** Paul chose this option for the
  isolated run above. Treat this release as **unmaintained** for the
  decision. No dependency, CI job, compose service or example uses it.
- **Adopt a maintained release** of the existing Rust connector or a community
  alternative. Prefer this route. Recheck the distribution terms, release
  history and handling of dependency advisories before pinning a version.
- **Fund maintenance** if the existing connector remains the closest fit.
  That would cover dependency upgrades, a patched release and someone to
  maintain it after the first verification run.
- **Write a Rust connector later** as a separate project if neither route
  works. We would own SQL translation, type mapping and ongoing NDC support.

Paul can overrule this technical decision of December 12, 2026.
The parallel [metadata loader PR #219](https://github.com/pyowell/mokeql/pull/219) for [#205](https://github.com/pyowell/mokeql/issues/205)
uses ADR 0023.

## Notes as built

- [As built: SQL Server connector audit](0024/as-built/206-sql-server-connector-audit.md)
