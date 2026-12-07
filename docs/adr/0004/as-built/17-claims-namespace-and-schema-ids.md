# As built: the default JWT claims namespace and the JSON Schema `$id` base on a placeholder MokeQL domain

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md), phase A (schema `$id` URLs and claims are user-facing). Ticket [#17](https://github.com/pyowell/mokeql/issues/17). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A", rows `claims.jwt.…` and "Schema `$id` base". Patch list rules: [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md).

No domain is chosen ([#33](https://github.com/pyowell/mokeql/issues/33), waiting on Paul), so the placeholder stands in for it. Below, "the domain" means that placeholder, which is spelled once in code: `domain!()` in `crates/mokeql-brand/src/lib.rs`, on a line marked `PLACEHOLDER: domain not chosen, see #33`.

## What changed

| Before (upstream) | Now | Where |
| --- | --- | --- |
| claims namespace `claims.jwt.` + upstream's domain | `mokeql_brand::JWT_DEFAULT_NAMESPACE`, `claims.jwt.` + the domain | the JWT crate's `jwt.rs` (`DEFAULT_HASURA_CLAIMS_NAMESPACE` now points at the constant; its name is internal and waits for phase B) and the example auth config in `crates/auth/hasura-authn/src/lib.rs` |
| `$id` base `https://` + upstream's domain + `/jsonschemas/metadata/` | `mokeql_brand::schema_id(name)`: `SCHEMA_ID_BASE`, which is `https://` + the domain + `/jsonschemas/metadata/`, then the name | six sites, not the three the spec lists: `opendds-derive` `container.rs` (every derived type), open-dds `traits.rs` (titled schemas without an id), `permissions.rs` (two), `flags.rs`, and `compatibility_date.rs` |
| `EnvironmentValue`'s `$id`, upstream's domain + `/jsonschemas/EnvironmentValue` | `mokeql_brand::ENVIRONMENT_VALUE_SCHEMA_ID`, same path on the domain | open-dds `lib.rs` |

`mokeql-brand` gains `JWT_DEFAULT_NAMESPACE`, `SCHEMA_ID_BASE` and `ENVIRONMENT_VALUE_SCHEMA_ID`, all built with `concat!` from the one `domain!()` literal, and `schema_id(name)`, the base followed by a definition's name, so each `$id` site stays one line. When Paul picks a domain, that literal changes, the three JSON Schemas below are regenerated (`UPDATE_GOLDENFILES=1`), and the jwt test's spelled-out namespace is updated.

### What "default" means here

v3 has no runtime default claims location: `claimsConfig` (`namespace.location`, or `locations`) is required in every JWT auth config. Upstream's constant fed only the example config the auth config JSON Schema documents (`JWTConfig::example()`, and the `alternativeModes` example in `hasura-authn`) and the tests. So "a JWT under the new namespace authenticates with default settings" is tested against that documented example config; a token keeping its claims under upstream's namespace needs `claimsConfig.namespace.location` pointing there (v3's name for v2's `claims_namespace_path`), as [ADR 0003](../../0003-x-mokeql-headers-only.md) says operators migrating tokens do. Whether the engine should get a real default (an optional `claimsConfig`) is a product question for Paul, not built here.

## Tests

- `the_default_claims_namespace_is_mokeqls` (the JWT crate's `jwt.rs`, offline): with `JWTConfig::example()`, a token whose role claims are under `claims.jwt.` + the domain authenticates; one under upstream's namespace fails with "claims not found in the JWT at /" + the default namespace; with `location` set to upstream's namespace, the same token authenticates. The namespaces are spelled out, so a change clients would notice fails it.
- `metadata_schema_ids_are_mokeql_urls` (open-dds `lib.rs`): every `$id` in the generated metadata JSON Schema (233 of them) starts with `SCHEMA_ID_BASE` or is `ENVIRONMENT_VALUE_SCHEMA_ID`.
- `domain_names_are_built_on_the_domain` (`mokeql-brand`): the constants and `schema_id` are built on the domain, which is lower case and a valid single JSON pointer token.
- Red first, on a boat sandbox: with the JWT constant set back to upstream's value, the jwt test failed; with `EnvironmentValue`'s id set back, the schema test failed. Both pass with the change, as do all 113 tests of the touched crates and xtask.

## Tests that broke, and what changed in them

- The `get_claims` helpers of the JWT crate's `jwt.rs` and `auth.rs` tests seed the token with an empty object under upstream's namespace, then fill the default namespace through a JSON pointer, which no longer finds it. They now seed `mokeql_brand::JWT_DEFAULT_NAMESPACE`. `test_expired_jwt_returns_client_error` still puts its claims under upstream's namespace; it fails at expiry before the claims are read, did not break, and is unchanged (spec 08: only tests that break are updated in phase A).
- open-dds `traits.rs`: eleven expected `$id`s in the derive tests now use `mokeql_brand::schema_id`.
- Golden files, regenerated: `crates/open-dds/metadata.jsonschema` (233 `$id`s), `crates/auth/hasura-authn/tests/auth_config.jsonschema` (37 `$id`s and the example claims location), `crates/query-usage-analytics/query_usage_analytics.jsonschema` (6 `$id`s). Nothing else in them changed. None of the three has an upstream-domain URL left.

## Upstream files changed

With the notice, new (10): `crates/auth/hasura-authn/Cargo.toml`, `crates/auth/hasura-authn/src/lib.rs`, `crates/compatibility/Cargo.toml`, `crates/compatibility/src/compatibility_date.rs`, `crates/open-dds/src/flags.rs`, `crates/open-dds/src/lib.rs`, `crates/open-dds/src/permissions.rs`, `crates/open-dds/src/traits.rs`, `crates/utils/opendds-derive/Cargo.toml`, `crates/utils/opendds-derive/src/container.rs`. Notice reason extended (2): the JWT crate's `jwt.rs` and `auth.rs`. The noticed table of `MOKEQL_PATCHES.md` goes from 35 files to 45, against phase B's trigger of about 50.

Without a notice: the metadata and query-usage-analytics JSON Schemas, listed in a new `NO_NOTICE` group, `xtask/src/patches/domain_names.rs`. The auth config JSON Schema stays listed under #14's group only: listing it again would spell a path in a phase B crate in a new file, which `brand-check` would have to allow.

## Brand counts and the placeholder

`cargo xtask brand-check` passes and no file's count grows: the three schemas lose 277 matches between them, the touched Rust files 20. The JWT crate's `jwt.rs` stays at 115: its two renamed lines drop two, and the new test, which must name upstream's namespace to show it is refused, adds two. `brand-allowlist.toml` is unchanged.

Every hand-written line that spells the placeholder carries the marker, except two lines of `docs/spec/README.md` (the v0.8 summary and the changelog), which name it as a placeholder without the exact marker; this ticket does not edit the spec. The generated JSON Schemas spell it on every `$id` line and cannot hold comments; they are regenerated from the constant.

## Left for other tickets or Paul

- The domain itself ([#33](https://github.com/pyowell/mokeql/issues/33)).
- Descriptions that still name upstream next to these sites, such as the compatibility date's "Hasura DDN" and the "Hasura claims" wording of JWT errors and schema descriptions ([#18](https://github.com/pyowell/mokeql/issues/18) and the other phase A tickets).
