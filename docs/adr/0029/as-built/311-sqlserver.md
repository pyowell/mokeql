# As built: SQL Server connector and its NDC 0.1 limits

[ADR 0029](../../0029-mcp-working-sets.md) · [#311](https://github.com/pyowell/mokeql/issues/311)

This note sits next to [#297's connector qualification](297-temp-storage-qualification.md)
because that decision explicitly distinguishes SQL Server and NDC 0.1
from qualified working-set sources. SQL Server stays memory-only. Lease
and temporary table support could follow separately. Standard insert,
update and delete remain backlog item #312. No change to MCP writes,
engine execution, caching or the instruction gate is needed.

[Proposed ADR 0024](../../0024-defer-sql-server-verification.md) deferred
adoption and recurring tests after the one-off read. Paul's December 15
request in #311 authorizes the source import and recurring verification.
The dependency maintenance concerns in that audit remain open. This
verification does not establish production readiness or authorize release.

## Defaults for Paul to confirm

- Import `ndc-sqlserver` v2.0.2 at `c6f9535f96195c33a46f27aa809fc9f91a2e57d1`
  on 2026-12-15. [The generated patches](../../../../MOKEQL_PATCHES.md)
  give the source URL, edits and import selection. All upstream crates,
  tests, snapshots and required SQL and configuration fixtures are included.
  The [manifest](../../../../xtask/sqlserver-v2.0.2) lists 379 Git blobs,
  one rename and 66 omissions. The same checker used for Postgres compares
  the imported files and generates a separate table from the
  `Modified by MokeQL contributors:` notices, including the SDK CLI.
  The SDK CLI is adapted from `ndc-sdk-rs` v0.5.0 at
  `15840777b3700112a508bb116f1131804e800c13` to change the environment
  names while keeping the SDK router and commands.
- The upstream README declares Apache-2.0 but links to a missing
  `LICENSE.txt`. The tag has no licence file or Cargo licence fields.
  Supply the complete [Apache-2.0 text](../../../../connectors/sqlserver/LICENSE.txt)
  under the name used in that link and by the Postgres import.
  Retain attribution in [NOTICE](../../../../NOTICE) and the fixtures.
  Paul should confirm whether this suffices or needs legal review under #43.
- Keep the upstream Rust 1.88 workspace and lockfile in
  `connectors/sqlserver/`, independent of the engine workspace. A single
  [boat job](../../../../.github/workflows/sqlserver-connector.yml) runs for same-repo
  PRs changing that tree, its Rust harness, boat setup or its workflow.
  The task, workflow and guide use `sqlserver-connector` to match Postgres.
  The [check](../../../../xtask/src/sqlserver.rs) uses
  `mcr.microsoft.com/mssql/server:2022-CU18-ubuntu-22.04` on loopback
  with a fresh password. The test maps port 64003 to SQL Server port 1433
  and uses loopback ports 18080 for the connector and 13000 for the engine.
  Each GraphQL run writes to its own temporary Chinook database.
  No SQL Server dependency enters engine checks.
- Build the local image with `rust:1.88.0-bookworm` and run on
  `debian:bookworm-slim` as UID and GID 65532. Omit request bodies,
  SQL, parameters and variables from info logs and retain error categories
  without logging raw error text.
- Name the binaries `mokeql-sqlserver` and `mokeql-sqlserver-cli`.
  Retain `CONNECTION_URI`, standard OpenTelemetry settings and `RUST_LOG`.
  Use `MOKEQL_CONFIGURATION_DIRECTORY`, `MOKEQL_CONNECTOR_HOST`,
  `MOKEQL_CONNECTOR_PORT`, `MOKEQL_SERVICE_TOKEN_SECRET`,
  `MOKEQL_MAX_REQUEST_SIZE`, `MOKEQL_SNAPSHOTS_DIR` and
  `MOKEQL_PLUGIN_CONNECTOR_CONTEXT_PATH`. Optional packaging metadata
  uses `.mokeql-connector` and the local name `mokeql-sqlserver:local`.
  The harness alone supplies `MOKEQL_TEST_SQLSERVER_PASSWORD` and
  `MOKEQL_TEST_SQLSERVER_URI`.
- Keep NDC models and tests at 0.1.6. The engine has 0.2.12 and 0.1.7
  models and [accepts ^0.1.0](../../../../crates/metadata-resolve/src/stages/data_connectors/types.rs)
  on its v0.1 path. No version adapter is needed. The GraphQL test loads the
  live schema and capabilities, checks filtered ordered pages, restricts
  albums by `x-mokeql-artist-id` across direct reads, relationships and
  counts, and reads back a native mutation through a fresh query.

See the [deployer guide](../../../sqlserver-connector.md) for the local
image build and the exact boat command. No image is published.
