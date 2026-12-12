# SQL Server connector audit

2026-12-12 · [#206](https://github.com/pyowell/mokeql/issues/206) · [Map #1](https://github.com/pyowell/mokeql/issues/1) · [Rust-only policy](../adr/0002-rust-only.md) · [Decision](../adr/0024-defer-sql-server-verification.md)

**Neither candidate qualifies for the MokeQL verification harness.** The Rust connector has gone over 15 months without a merge to its default branch and has outstanding dependency fixes. The JDBC connector requires a Java driver. SQL Server support on `/graphql` and `/mcp` remains unverified.

## Candidates and upkeep

The [registry snapshot](https://github.com/hasura/ndc-hub/tree/d5eda144423f833f34329b4debb5137508f73421/registry) lists two SQL Server connectors. Both downloaded package archives matched their registry SHA-256 checksums. These packages describe prebuilt images. We did not run them.

### ndc-sqlserver v2.0.2 (registry name sqlserver) — defer adoption

- The [release manifest](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver/releases/v2.0.2/connector-packaging.json) identifies a [Rust workspace pinning NDC models v0.1.6](https://github.com/hasura/ndc-sqlserver/blob/v2.0.2/Cargo.toml). The [release README](https://github.com/hasura/ndc-sqlserver/blob/v2.0.2/README.md#license) declares Apache-2.0, compatible in principle. Its linked `LICENSE.txt` is absent from the [release tree](https://github.com/hasura/ndc-sqlserver/tree/v2.0.2). Confirm redistribution materials before packaging.
- The [latest release](https://github.com/hasura/ndc-sqlserver/releases/tag/v2.0.2) shipped July 30, 2025. [Six subsequent commits](https://github.com/hasura/ndc-sqlserver/compare/v2.0.2...c2ccf40aba9020ca4553c06b87f412b4b4e7ef34) updated dependencies, CI and the toolchain. The [last default-branch commit](https://github.com/hasura/ndc-sqlserver/commits/main/) was August 26, 2025.
- The [open tracker entries](https://api.github.com/repos/hasura/ndc-sqlserver/issues?state=open&per_page=100) comprised **0 issues and 16 pull requests**. [PR #214](https://github.com/hasura/ndc-sqlserver/pull/214), opened November 17, 2026, reports 37 dependency advisories, with 20 remaining after its proposed updates. Those are the author's lockfile findings. We did not independently audit the image. The proposed fixes remain unmerged and unreleased.

### sqlserver-promptql v1.5.3 (ndc-sqlserver-jdbc) — exclude under ADR 0002

- The [registry README](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver-promptql/README.md) declares Apache-2.0 and specifies the SQL Server JDBC driver. The [package](https://storage.googleapis.com/staging-connector-platform-registry/ndc-jdbc-assets/sqlserver/1.5.3/sqlserver-connector-v1.5.3.tar.gz) contains `connector-metadata.yaml` with `ndcSpecGeneration: v0.2` and a JDBC image.
- The [latest listed version](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver-promptql/metadata.json) [entered the registry April 9, 2026](https://github.com/hasura/ndc-hub/commit/c253c20573ced303ae7ecde401dc6670996f24c7). The [manifest](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver-promptql/releases/v1.5.3/connector-packaging.json) gives a source hash, but the [public repository API](https://api.github.com/repos/hasura/ndc-jdbc) returned 404. Source licensing, latest commit, open issue count and open PR count remain unverified. Registry activity alone cannot establish maintenance.

## Advertised features

| Feature | [sqlserver](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver/README.md#features) | [sqlserver-promptql](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver-promptql/README.md#features) |
| --- | --- | --- |
| Filters | Yes | Yes |
| Sorting | Yes | Yes |
| Paging | Yes | Yes |
| Relationships | Table and remote | Remote only |
| Aggregates | Simple, ignores limit | Simple |
| Native queries | Yes | No |

The Rust [query translator](https://github.com/hasura/ndc-sqlserver/tree/v2.0.2/crates/query-engine/translation/src/translation/query) corroborates the aggregate caveat. It [omits the limit for aggregates](https://github.com/hasura/ndc-sqlserver/blob/v2.0.2/crates/query-engine/translation/src/translation/query/root.rs#L40-L47) and [applies it to rows](https://github.com/hasura/ndc-sqlserver/blob/v2.0.2/crates/query-engine/translation/src/translation/query/root.rs#L280-L285). An aggregate can therefore cover more rows than the returned page.

## Community search

No additional Rust candidate surfaced in the registry, the [public fork list](https://api.github.com/repos/hasura/ndc-sqlserver/forks), GitHub searches for [ndc-sqlserver](https://github.com/search?q=ndc-sqlserver&type=repositories), [ndc-mssql](https://github.com/search?q=ndc-mssql&type=repositories) and [Rust READMEs mentioning the NDC spec and SQL Server](https://github.com/search?q=ndc-spec+%22SQL+Server%22+in%3Areadme+language%3ARust&type=repositories), or crates.io searches for [ndc-sqlserver](https://crates.io/search?q=ndc-sqlserver) and [ndc-mssql](https://crates.io/search?q=ndc-mssql). This search could miss unpublished or differently named projects.
