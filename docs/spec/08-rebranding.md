# 08 Rebranding: removing Hasura

Part of [MokeQL spec v0.8](README.md).

## Rebranding: removing Hasura

A case-insensitive grep for "hasura" across `v3/` at ef1cd49 finds 2,218 occurrences in 669 files. 1,267 are under `tests/` directories, 114 in snapshots, 333 in the generated `open-dds/metadata.jsonschema`, 122 in `changelog.md`, and 441 in non-test Rust.

| Category | Verified examples | Phase |
|---|---|---|
| Session role and JWT claims (these change meaning) | Role variable `x-hasura-role` (`open-dds/src/session_variables.rs` line 41); JWT claims `x-hasura-default-role` and `x-hasura-allowed-roles` (`auth/hasura-authn-jwt/src/jwt.rs` lines 280–283, 417–421); default claims namespace `claims.jwt.hasura.io` (`jwt.rs` line 25; v2 used `https://hasura.io/jwt/claims`) | A |
| Other session variables | No prefix rule: `resolve_session` turns headers into session variables by name (`hasura-authn-core/src/lib.rs` lines 319–335). `x-hasura-user-id` (292 hits) exists only in metadata and tests | A (docs, examples) |
| HTTP headers | `X-Hasura-Auth-Mode` default (`engine/bin/engine/main.rs` line 81); `x-hasura-connector-name` sent to connectors (`execute/src/ndc.rs` line 28); `hasura-m-auth` in plugin examples (`open-dds/src/plugins.rs` lines 44, 496); `x-hasura-role` in GraphiQL (`engine/src/index.html` lines 79, 85) | A |
| Env vars | No `HASURA_*` env vars; the only match is the Rust const `DEFAULT_HASURA_CLAIMS_NAMESPACE`. CLI env names are neutral (`METADATA_PATH`, `AUTH_MODE_HEADER`...) | None to rename |
| Metadata and JSON Schema | `$id` base `https://hasura.io/jsonschemas/metadata/` (`utils/opendds-derive/src/container.rs` line 169, `open-dds/src/traits.rs` line 236, `permissions.rs` lines 1103, 1143); descriptions mentioning Hasura (`open-dds/src/lib.rs` line 191, `compatibility/src/compatibility_date.rs` line 88). No OpenDD kind or field name contains it | A |
| User-visible strings | JSON:API title `Hasura JSONAPI (alpha)` (`jsonapi/src/schema.rs` line 135); other error and UI strings not exhaustively reviewed (unverified) | A |
| Crate and module names | `hasura-authn`, `-core`, `-jwt`, `-noauth`, `-webhook` (`crates/auth/*/Cargo.toml`) and about 90 `hasura_authn_core::` imports | B |
| Internal connector aliases | `hasura_global_id_col` (`graphql/ir/src/global_id.rs` line 4), `__hasura_phantom_field__` (`plan/src/query/relationships.rs` line 617); sent to connectors, likely never shown to clients (hypothesis) | B |
| Tracing | No span or attribute names contain it in `tracing-util` or `engine` (other crates not checked) | None found |
| Docs | `README.md` (17), `CLAUDE.md` (1), `changelog.md` (122, upstream history), `rfcs/` (14), `docs/roles-and-annotations.md` (4); doc links in comments | A for docs, B for comments |
| Docker, nix, CI | Images `ghcr.io/hasura/ndc-postgres` and `ghcr.io/hasura/v3-custom-connector` (`docker-compose.yaml` lines 149, 167, 222); `nix/docker-entrypoint.sh` says it is vendored from hasura/lux; no CI inside `v3/` | A, except third-party images |
| Third-party dependencies | Git deps `hasura/ndc-spec`, `hasura/jsonapi-rust`, `hasura/jwk-rs` (`v3/Cargo.toml` lines 70, 71, 113, 118); `Cargo.lock` (32) | Allowlist |
| Test fixtures | Dev hosts `local-dev.hasura.me` and `local.hasura.dev`, session variables in fixtures, snapshots | B, unless a phase A rename breaks them |

### Phase A: user-facing, now

| Old | New | Site |
|---|---|---|
| `x-hasura-role` | `x-mokeql-role` | One const, `session_variables.rs` line 41 |
| `x-hasura-default-role`, `x-hasura-allowed-roles` | `x-mokeql-default-role`, `x-mokeql-allowed-roles` | serde renames in `jwt.rs` |
| `claims.jwt.hasura.io` | `claims.jwt.mokeql.example` (PLACEHOLDER: domain not chosen, see #33) | `jwt.rs` line 25 (domain to decide) |
| `X-Hasura-Auth-Mode` | `X-MokeQL-Auth-Mode` | `main.rs` line 81 |
| `x-hasura-connector-name` | `x-mokeql-connector-name` | `execute/src/ndc.rs` line 28 (whether connectors read it is unverified) |
| `hasura-m-auth` (examples) | `mokeql-plugin-auth` | `plugins.rs` examples, docs |
| Schema `$id` base | `https://mokeql.example/jsonschemas/metadata/` (PLACEHOLDER: domain not chosen, see #33) | 3 Rust sites; regenerate `metadata.jsonschema` |
| Hasura in descriptions and titles | MokeQL engine, MokeQL JSON:API (alpha) | `lib.rs` line 191, `compatibility_date.rs` line 88, `schema.rs` line 135 |
| Binary `engine` | `mokeql` | `[[bin]] name` in `crates/engine/Cargo.toml` |
| `ghcr.io/hasura/v3-custom-connector` | Our own image, built from `crates/custom-connector` | `docker-compose.yaml` line 222; ndc-postgres stays as a third-party image |
| Docs and examples | `x-mokeql-*` session variables everywhere; new README; upstream changelog moved to `UPSTREAM-CHANGELOG.md` | Docs only |
| New MokeQL settings | `MOKEQL_*` env vars (`MOKEQL_CACHE`, `MOKEQL_ADMIN_SECRET`...) | New code |

> **Domain placeholder (Dec 5, 2026):** Paul does not own a domain yet ([#33](https://github.com/pyowell/mokeql/issues/33), open). Until he picks one, `mokeql.example` stands in for it, marked `PLACEHOLDER: domain not chosen, see #33` wherever it is used, so no rename waits on it; replacing it is one brand constant and a JSON Schema regeneration.

> **One-time converter (Paul, Dec 5, 2026, [#34](https://github.com/pyowell/mokeql/issues/34)):** MokeQL ships a one-time converter (`mokeql migrate` or similar) that rewrites `x-hasura-*` session variables, claim settings and the other Hasura names in existing metadata to their MokeQL forms ([ADR 0011](../adr/0011-one-time-hasura-metadata-converter.md)). The engine itself still accepts no old names.

> **Decision: clean break, no aliases**: Old names are not accepted. Nothing critical needs an alias: JWT auth already lets an operator point at any claim location through `claims_namespace_path` or `claims_mappings` (`jwt.rs` line 364). Anyone migrating Hasura tokens can map them explicitly, and MokeQL itself carries no compatibility code.

- Make the renames in one place: a new `crates/mokeql-brand` holds `ROLE_SESSION_VARIABLE`, `AUTH_MODE_HEADER`, `CONNECTOR_NAME_HEADER`, `JWT_DEFAULT_NAMESPACE`, `JWT_DEFAULT_ROLE_CLAIM`, `JWT_ALLOWED_ROLES_CLAIM`, `SCHEMA_ID_BASE` and `PRODUCT_NAME`. Upstream files change by one line each to use them, and each site goes on `MOKEQL_PATCHES.md`.
- serde `rename` only takes string literals, so the two JWT claim names stay literal at their sites, with a unit test asserting they equal the brand constants.
- Only tests that break get updated in phase A; other fixture text waits for phase B so syncs with upstream stay small.
- Metadata build warns when permissions reference an `x-hasura-*` session variable, since clients will now send `x-mokeql-*`.

### Phase B: internal, later

Rename the `hasura-authn*` crates and modules, the internal connector aliases, test fixtures and dev hosts, and doc links in comments. Wait for any one of these triggers:

1. MokeQL stops merging the upstream v3 split, by decision or because upstream v3 has had no meaningful commits for six months.
2. Weekly syncs routinely cost more than a few hours of conflict work, or `MOKEQL_PATCHES.md` passes about 50 upstream files.
3. MokeQL changes OpenDD or the connector protocol in ways upstream won't take.
4. A 1.0 release that commits to a permanent fork.

Before renaming the global-id column alias, check whether it ends up inside Relay global IDs that clients store (unverified).

### Legal and attribution

| Apache-2.0 requirement | What MokeQL does |
|---|---|
| §4(a): give recipients a copy of the license | `LICENSE` at the repo root, copied from upstream (`v3/` has none) |
| §4(b): modified files carry prominent notices that you changed them | A one-line header in each upstream file MokeQL edits, plus `MOKEQL_PATCHES.md` |
| §4(c): keep copyright, patent, trademark and attribution notices | Keep third-party notices: the GraphQL Contributors copyright in `engine/src/index.html` and the Apollo MIT license in `lang-graphql/tests/LICENSE-MIT`. Upstream Rust files carry no copyright headers (verified) |
| §4(d): reproduce the NOTICE file if there is one | Upstream has none at the root or in `v3/` (verified). Add one anyway, as good practice, crediting the Hasura v3 engine and its Apache-2.0 license |
| §6: no trademark rights, except to describe where the work came from | Product name MokeQL; no Hasura logo; plain statements like based on the Hasura v3 engine are fine |

- License text: https://www.apache.org/licenses/LICENSE-2.0
- I found no public Hasura trademark policy. Hasura is a registered mark (Canada 2180807; logo US registration 8238721), and the site terms reserve trademark rights (https://hasura.io/legal/website-terms-of-use).
- The copyright holder to name in NOTICE is unverified: the repo's `LICENSE-community` names Hasura Technologies Private Limited, while the Apache `LICENSE` names no one.
- This is not legal advice; have a lawyer review NOTICE and the product name before a public release.

### CI guard

1. **`cargo xtask brand-check`.** A small Rust `xtask` crate walks tracked files (the `ignore` crate respects `.gitignore`) and counts case-insensitive "hasura" matches per file.
2. **Allowlist with frozen counts.** `brand-allowlist.toml` lists globs and a maximum count per file: `LICENSE`, `NOTICE`, `UPSTREAM-CHANGELOG.md`, `Cargo.lock`, third-party dependency lines, and, until phase B, `crates/auth/hasura-*` and test fixtures. Counts are frozen when phase A ends.
3. **Fail on growth.** The build fails if a file outside the allowlist matches, or an allowlisted file goes over its count. Phase B lowers counts toward zero.
4. **Check real output.** A Rust integration test builds a sample engine and asserts no "hasura" in the generated JSON Schema, GraphQL introspection, CLI `--help`, response headers or error bodies. This catches leaks wherever they come from.
