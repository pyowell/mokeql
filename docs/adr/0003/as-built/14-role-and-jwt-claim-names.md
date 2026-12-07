# As built: `x-mokeql-role` and the `x-mokeql-*` JWT role claims, through `mokeql-brand`

Under [ADR 0003: MokeQL names are `x-mokeql-*` only](../../0003-x-mokeql-headers-only.md). Ticket [#14](https://github.com/pyowell/mokeql/issues/14). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A". Also follows [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md) (phase A renames go through `crates/mokeql-brand`) and [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md) (notices and the patch list).

Below, "the old name" means upstream's spelling of a renamed name, given once in the first table.

## What changed

| Old | New | Where |
| --- | --- | --- |
| role session variable and header `x-hasura-role` | `x-mokeql-role` | `SESSION_VARIABLE_ROLE` in `crates/open-dds/src/session_variables.rs`, now `mokeql_brand::ROLE_SESSION_VARIABLE`. Every reader goes through that const: the request headers (`authorize_identity`), the auth webhook's response, a role claim inside the JWT, the session `build_session` makes, and the rules metadata-resolve builds from permissions. |
| JWT claims `x-hasura-default-role`, `x-hasura-allowed-roles` | `x-mokeql-default-role`, `x-mokeql-allowed-roles` | The serde renames of the decoded claims struct (claims in a namespace) and `JWTClaimsMap` (the `claimsMappings` keys of the auth config) in the JWT crate's `jwt.rs`, and the claim names in its "Required claim ... not found" errors, which now use the constants. |
| GraphiQL's default role header | `x-mokeql-role: admin` | `crates/engine/src/index.html`, HTTP and WebSocket. |
| The webhook's "role session variable not found / not a string" errors | name the variable from the const | The webhook crate's `webhook.rs`. |

No alias: the old names select no role and authenticate no JWT. The default claims namespace is unchanged; moving it is another ticket ([#17](https://github.com/pyowell/mokeql/issues/17), [#33](https://github.com/pyowell/mokeql/issues/33)).

`crates/mokeql-brand` is new and MokeQL's own: no dependencies, four constants (`PRODUCT_NAME`, `ROLE_SESSION_VARIABLE`, `JWT_DEFAULT_ROLE_CLAIM`, `JWT_ALLOWED_ROLES_CLAIM`). The other constants the spec lists join it with the tickets that rename their sites. serde's `rename` takes only literals, so the two claim names stay literal at their fields, and `role_claim_names_are_the_brand_constants` (in `jwt.rs`) serializes both structs and compares their keys with the constants.

## Tests

- `crates/engine/tests/mokeql_names.rs`, new, offline (no services): builds the engine's own router (`resolve_metadata`, `build_state`, `get_base_routes`) on a small metadata with JWT auth, and introspects the query root each role sees (`notes` for `user`; `notes` and `articles` for `editor`). Its data connector is never called.
  - `x-mokeql-role: editor` selects `editor`; without the header the `x-mokeql-default-role` claim applies.
  - The old role header set to `editor` selects nothing: the request runs as the default role.
  - `x-mokeql-role: intruder` (not in `x-mokeql-allowed-roles`) is refused with 401, so the header is read.
  - A JWT with only the old role claims does not authenticate, with or without `x-mokeql-role`: an error status, no data, and an error naming the missing `x-mokeql-default-role` claim.
  The names are spelled out in the test, not taken from `mokeql-brand`, so a change clients would notice fails it.
- `role_claim_names_are_the_brand_constants` (above), and `mokeql-brand`'s own test that every name is lower case and `x-mokeql-*`.

## Tests that broke, and what changed in them

Only tests that broke were updated (spec 08, "Only tests that break get updated in phase A"):

- **Unit tests that spelled the role name**: the core auth crate (`build_session` puts the role under the const), the JWT crate's `auth.rs` (a role claim in the JWT), the webhook's mocked responses, and `authorization-rules` `condition.rs` (conditions on the role session variable of a built session). They now use the const or `x-mokeql-role`.
- **`crates/graphql/graphql-ws/tests`**: the `connection_init` and header role, which the dev auth webhook echoes back as session variables.
- **196 `session_variables.json` fixtures** that select a role other than `admin` (engine execute 189, graphql frontend 3, plan 3, jsonapi 1). The test harnesses read the role from these files with the const and fall back to `admin`, so under the old key those tests would quietly run as `admin`. The key is renamed in all of them; I did not run each under the old key to see which fail outright, since every one of them stops testing the role it names. The 49 fixtures that only select `admin` still test what they say and keep upstream's text until phase B. Metadata fixtures that name the old role variable (in predicates of metadata-resolve tests, and in connector header forwarding lists) did not break and are unchanged.
- **Generated outputs**: the auth config JSON Schema (the `claimsMappings` keys, a golden file), the example in the `SessionVariableName` description there and in `crates/open-dds/metadata.jsonschema` (the doc comment in `session_variables.rs` gave the old name, a header that no longer works), and 25 metadata-resolve `resolved.snap` insta snapshots, which print the role session variable in the rules they resolve. In those snapshots the rule hashes change with the name, and in two (`boolean_expression_type/partial_supergraph`, `missing_subgraph_when_ignoring_unknown_subgraphs`) two rules ordered by those hashes swap places.

No test was skipped or weakened. Execute expected outputs did not change: in update mode the golden writer rewrote 268 `expected.json` files, but only in formatting (a dropped final newline, arrays on several lines); the comparison is semantic, and those rewrites were thrown away.

## Upstream files changed

With the notice (13): `Cargo.toml` (notice reason extended), `crates/auth/authorization-rules/src/condition.rs`, `crates/auth/hasura-authn-core/src/lib.rs`, `crates/auth/hasura-authn-jwt/Cargo.toml`, `crates/auth/hasura-authn-jwt/src/auth.rs`, `crates/auth/hasura-authn-jwt/src/jwt.rs`, `crates/auth/hasura-authn-webhook/src/webhook.rs`, `crates/engine/Cargo.toml` (notice reason extended; `jsonwebtoken` as a dev-dependency for the new test), `crates/engine/src/index.html`, `crates/graphql/graphql-ws/tests/common.rs`, `crates/graphql/graphql-ws/tests/mod.rs`, `crates/open-dds/Cargo.toml`, `crates/open-dds/src/session_variables.rs`. With `Cargo.lock`, 26 upstream files now carry a notice (13 before), against phase B's trigger of about 50.

Without a notice, because they cannot hold a comment line (223): the 196 `session_variables.json` fixtures, the two JSON Schemas and the 25 snapshots above. The exact list is `xtask/src/patches/role_names.rs`, and `MOKEQL_PATCHES.md` lists each with its reason:

| Directory | Files |
| --- | --- |
| `crates/engine/tests/execute/models` | 83 |
| `crates/engine/tests/execute/commands` | 30 |
| `crates/engine/tests/execute/relationships` | 26 |
| `crates/engine/tests/execute/remote_relationships` | 21 |
| `crates/engine/tests/execute/aggregates` | 11 |
| `crates/engine/tests/execute/relay` | 10 |
| `crates/engine/tests/execute/session_variables` | 3 |
| `crates/engine/tests/execute/input_types` | 2 |
| `crates/engine/tests/execute/` `deprecated`, `description`, `subscriptions` | 1 each |
| `crates/graphql/frontend/tests` | 3 |
| `crates/plan/tests` | 3 |
| `crates/jsonapi/tests` | 1 |
| `crates/metadata-resolve/tests/passing/**/resolved.snap` | 25 |
| `crates/auth/hasura-authn/tests/auth_config.jsonschema`, `crates/open-dds/metadata.jsonschema` | 2 |

To list them, `NO_NOTICE` (`xtask/src/patches.rs`) now holds groups of files that share a reason, and this ticket's group is a module of its own: [As built: `NO_NOTICE` rules in groups](../../0012/as-built/14-no-notice-groups.md), which also asks Paul which count phase B's trigger of about 50 files watches (26 noticed, 250 with the files listed without a notice).

## Brand counts

`cargo xtask brand-check` passes. No upstream file's count grows; the renames lower the counts of the files above (their `brand-allowlist.toml` limits are left as they are, as renames need). Two MokeQL files keep the name and join the "MokeQL's own docs and tooling" group of the allowlist, at 1 each: `crates/engine/tests/mokeql_names.rs` (the old prefix the test sends, to show it is refused) and `xtask/src/patches/role_names.rs` (the path of the auth config JSON Schema, in a phase B crate). This note stays within the allowance for As-built notes: the old names once each and the upstream paths it must list.

## Left for other tickets

- User-visible text that still names the upstream product around these names: the JWT error "Error in parsing the ... claims map" (a JWT without the new role claims gets it, with status 500, as upstream), and auth config schema descriptions of the claims ([#18](https://github.com/pyowell/mokeql/issues/18)).
- Docs and examples that name the old role variable or other old-style session variables: the `permissions.rs` examples in `metadata.jsonschema`, `docs/roles-and-annotations.md`, `static/auth/*` ([#22](https://github.com/pyowell/mokeql/issues/22)). Code comments wait for phase B.
- The metadata-build warning for permissions that name an old-style session variable ([#15](https://github.com/pyowell/mokeql/issues/15)).
