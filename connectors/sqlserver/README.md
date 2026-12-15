<!-- Modified by MokeQL contributors: replace hosted deployment docs with the local guide, preserving attribution in NOTICE. Import all crates, Cargo files, Rust pin and required static fixtures. Omit upstream automation, environment, packaging, monitoring, benchmarks, other docs and deployment examples. Add a local Dockerfile, boat check, CLI and GraphQL tests and fixtures -->
# MokeQL SQL Server connector

See the [deployer guide](../../docs/sqlserver-connector.md) for the local
build, configuration, NDC version and boat tests. The connector has its own
Cargo workspace and lockfile.

Upstream declares the SQL Server connector available under the
[Apache License 2.0](LICENSE.txt). See [NOTICE](../../NOTICE) and the
[import record](../../docs/adr/0029/as-built/311-sqlserver.md) for provenance
and the missing upstream licence file.
