# SQL Server connector audit

2026-12-12 · [#206](https://github.com/pyowell/mokeql/issues/206) · [Map #1](https://github.com/pyowell/mokeql/issues/1) · [Rust-only policy](../adr/0002-rust-only.md) · [Decision](../adr/0024-defer-sql-server-verification.md)

**Both frontends read the same SQL Server row and related artist.** The Rust release passed a [one-off verification](#one-off-verification), but we judge that it fails the maintenance gate in #206. More than 15 months have passed since the last commit to the default branch. The vendor's proposed security fixes have yet to ship. The JDBC connector requires a Java driver.

## One-off verification

Paul approved one synthetic-data run on December 12, 2026. All seven HTTP requests below returned 200 with the expected results. The two reads returned exactly the same row. We checked both results against the inserted values and against each other.

| Component | Observed in this run |
| --- | --- |
| MokeQL | 3.0.0, debug build at [`b4e54f511`](https://github.com/pyowell/mokeql/commit/b4e54f5113620116ac1b831f41a5da3869544c05), Linux amd64, Rust 1.94.1 |
| SQL Server | 2022 Developer, build `16.0.4335.5`, Microsoft's `mssql/server:2022-latest`, digest `sha256:aa8b3d8c1fcfbc2613c30c9f47df4cdb83cca7d1af3793809be23d9268dc8aff` |
| Rust connector | `ndc-sqlserver:v2.0.2` (treated as **unmaintained** for this decision), manifest list digest `sha256:65046bf5d6b55e91cda331fc361217eca99018e34e294515decf0fc22817c6ae`. Its live `GET /capabilities` reported NDC `0.1.6` and relationship support. |

The containers shared an isolated network in a disposable sandbox. We removed both containers and deleted the sandbox after the comparison. The digests identify the observations only.

### Synthetic SQL

We checked the server version with `SELECT SERVERPROPERTY('ProductVersion') AS version;` and ran this batch with `sqlcmd`.

```sql
CREATE DATABASE Probe206;
GO
USE Probe206;
GO
CREATE TABLE dbo.Artist (
  ArtistId int PRIMARY KEY,
  Name nvarchar(80) NOT NULL
);
CREATE TABLE dbo.Album (
  AlbumId int PRIMARY KEY,
  Title nvarchar(80) NOT NULL,
  ArtistId int NOT NULL REFERENCES dbo.Artist(ArtistId)
);
INSERT INTO dbo.Artist VALUES (1, N'Copper Finch'), (2, N'Luna Azul');
INSERT INTO dbo.Album VALUES
  (11, N'Summer', 1), (12, N'Café 月', 2), (13, N'Winter', 1);
GO
```

### Mapping and startup

The matching v2.0.2 Rust CLI's `update` command discovered both tables. The connector's `GET /schema` exposed the primary keys and the foreign key from `Album.ArtistId` to `Artist.ArtistId`. We used those live schema and capability responses in a v0.1 `DataConnectorLink` named `db`.

We adapted the [two relevant models in the relationship fixture](../../crates/engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json) in a temporary metadata file. In subgraph `default`, `Artist` and `Albums` mapped to collections `Artist` and `Album`. Column names stayed unchanged. We defined the object relationship `Album.Artist` and reverse array `Artist.Albums` on `ArtistId`, mapped equality to `_eq` for `int` and `nvarchar`, and allowed the [no-auth admin role](../../static/auth/noauth_config_v3.json) to select every field and row.

**Setup warning.** The fixture's nullable fields triggered five type warnings because the connector reported all five columns as non-null. The first startup still passed `/health`. After changing the temporary OpenDD types to `Int!` and `String!`, the server restarted without warnings. All requests below used that corrected mapping.

### GraphQL

We posted each query to `/graphql` as JSON in the `query` field.

```graphql
query Inspect { __schema { queryType { name fields { name } } } __type(name: "Album") { fields { name } } }
query Read { Album(where: {AlbumId: {_eq: 12}}) { AlbumId Title Artist { Name } } }
```

Introspection returned query root `Query` with fields `Album`, `AlbumByID`, `Artist`, `ArtistByID`. Type `Album` exposed `AlbumId`, `Artist`, `ArtistId`, `Title`. The filtered relationship read returned this body.

```json
{"data":{"Album":[{"AlbumId":12,"Title":"Café 月","Artist":{"Name":"Luna Azul"}}]}}
```

### MCP

Each line below was a separate POST to `/mcp` with `Content-Type: application/json`, `Accept: application/json, text/event-stream`, `MCP-Protocol-Version: 2026-07-28` and `Mcp-Method` equal to `method`. For IDs 3–5, `Mcp-Name` matched `params.uri` or `params.name`.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
{"jsonrpc":"2.0","id":2,"method":"resources/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},"uri":"mokeql://schema"}}
{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},"uri":"mokeql://model/Albums"}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},"name":"query_albums","arguments":{"album_id":12,"fields":["AlbumId","Title"],"include":{"Artist":{"fields":["Name"]}}}}}
```

| ID | Result |
| --- | --- |
| 1 | Four tools in per-model mode — `query_artist`, `get_artist_by_artist_id`, `query_albums`, `get_albums_by_album_id`. |
| 2 | Three Markdown resources — `mokeql://schema` (442 bytes), `mokeql://model/Artist` (791), `mokeql://model/Albums` (841). |
| 3 | The schema listed both models and both directions of the relationship. |
| 4 | The Albums card described `AlbumId: Int!` (unique), `Title: String!` and `ArtistId: Int!`, all sortable with `_eq` and `_is_null`. It listed the filterable, single-row `Artist` relationship and limits of 50 rows by default and 1,000 maximum. |
| 5 | `query_albums` filtered on the flat argument `album_id` and included `Artist.Name`. The JSON-RPC response follows. |

```json
{"jsonrpc":"2.0","id":5,"result":{"resultType":"complete","content":[],"structuredContent":{"rows":[{"AlbumId":12,"Title":"Café 月","Artist":{"Name":"Luna Azul"}}]}}}
```

**Limits.** No endpoint request failed. The test covered one equality filter, an object relationship and a Unicode value for a single unrestricted role. It did not exercise role isolation, reverse relationship reads, decimals, dates, times, `uniqueidentifier`, null values, sorting, paging, aggregates or native queries. The aggregate caveat below comes from source inspection.

## Candidates and upkeep

The [registry snapshot](https://github.com/hasura/ndc-hub/tree/d5eda144423f833f34329b4debb5137508f73421/registry) lists two SQL Server connectors. Both downloaded package archives matched their registry SHA-256 checksums. We ran only the Rust image.

### ndc-sqlserver v2.0.2 (registry name sqlserver) — defer adoption

- The registry returned HTTP 200 for an anonymous request for the `ghcr.io/hasura/ndc-sqlserver:v2.0.2` manifest. The manifest list (digest `sha256:65046bf5d6b55e91cda331fc361217eca99018e34e294515decf0fc22817c6ae`) includes Linux amd64 and arm64 images. MokeQL [accepts NDC v0.1.6](../../crates/metadata-resolve/src/stages/data_connectors/types.rs#L141-L179), so a sandbox experiment with synthetic data is feasible.
- The [release manifest](https://github.com/hasura/ndc-hub/blob/d5eda144423f833f34329b4debb5137508f73421/registry/hasura/sqlserver/releases/v2.0.2/connector-packaging.json) identifies a [Rust workspace pinning NDC models v0.1.6](https://github.com/hasura/ndc-sqlserver/blob/v2.0.2/Cargo.toml). The [release README](https://github.com/hasura/ndc-sqlserver/blob/v2.0.2/README.md#license) declares Apache-2.0, compatible in principle. The [v2.0.2 tree](https://api.github.com/repos/hasura/ndc-sqlserver/git/trees/v2.0.2?recursive=1) lacks the linked `LICENSE.txt`, and none of its nine Cargo manifests declares a `license` field. The [repository API](https://api.github.com/repos/hasura/ndc-sqlserver) returned `null` for `license`. Confirm redistribution materials before packaging.
- The [latest release](https://github.com/hasura/ndc-sqlserver/releases/tag/v2.0.2) shipped July 30, 2025. [Six subsequent commits](https://github.com/hasura/ndc-sqlserver/compare/v2.0.2...c2ccf40aba9020ca4553c06b87f412b4b4e7ef34) updated dependencies, CI and the toolchain. The [last default-branch commit](https://github.com/hasura/ndc-sqlserver/commits/main/) was August 26, 2025.
- The [open tracker entries](https://api.github.com/repos/hasura/ndc-sqlserver/issues?state=open&per_page=100) comprised **0 issues and 16 pull requests**. A member of the upstream organization opened [PR #214](https://api.github.com/repos/hasura/ndc-sqlserver/pulls/214) on November 17, 2026, as part of the vendor's security sweep across connectors outside `ndc-jdbc`. The author says a new release tag will publish the patched image after merge.
- As of December 12, the PR had [no submitted reviews](https://api.github.com/repos/hasura/ndc-sqlserver/pulls/214/reviews) since it was [marked ready on November 23](https://api.github.com/repos/hasura/ndc-sqlserver/issues/214/timeline). The [failed dependency check](https://github.com/hasura/ndc-sqlserver/actions/runs/44202631227/job/134460364743) blocks a normal merge because [branch protection](https://api.github.com/repos/hasura/ndc-sqlserver/branches/main) requires it for non-admins.
- The [author’s lockfile audit](https://github.com/hasura/ndc-sqlserver/pull/214) reports 37 dependency advisories, with 20 remaining after the proposed updates. We did not independently audit the image.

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
