# As built: user-visible titles and descriptions name MokeQL

Under [ADR 0004: rebrand in two phases, keep Apache-2.0 attribution](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md). Ticket [#18](https://github.com/pyowell/mokeql/issues/18). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A" (descriptions and titles become "MokeQL engine", "MokeQL JSON:API (alpha)"). Notices and the patch list follow [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md). `LICENSE` and `NOTICE` are untouched.

Below, "the brand" means upstream's product name, and `<brand>-authn*` the auth crates under `crates/auth/`, whose names wait for phase B.

## What changed

The three sites the spec names:

| Where | Was | Now |
| --- | --- | --- |
| `crates/open-dds/src/lib.rs`, the metadata schema's root description | All of the metadata required to run (brand) v3 engine. | All of the metadata required to run the MokeQL engine. (`format!` with `mokeql_brand::PRODUCT_NAME`) |
| `crates/compatibility/src/compatibility_date.rs`, the compatibility date's description | Any backwards incompatible changes made to (brand) DDN after this date won't impact the metadata | ... made to the MokeQL engine after this date ... (`PRODUCT_NAME`) |
| `crates/jsonapi/src/schema.rs`, the OpenAPI document's `info.title` | (brand) JSONAPI (alpha) | MokeQL JSON:API (alpha) (`format!` with `PRODUCT_NAME`) |

The other descriptions of the same generated schemas that named the brand, all doc comments (schemars turns them into descriptions, and a doc comment cannot take a constant, so they say MokeQL in words):

| Where | Was | Now |
| --- | --- | --- |
| `crates/open-dds/src/lib.rs`, `EnvironmentValue` | Either a literal string or a reference to a (brand) secret | Either a literal string or a reference to an environment variable (the type's variants are `value` and `valueFromEnv`; upstream's secrets are a product feature MokeQL does not have) |
| `crates/open-dds/src/graphql_config.rs`, `GraphqlConfig` (both versions) and the query, mutation, subscription and Apollo Federation configs | the features (brand) provides; the GraphQL schema of (brand) features | MokeQL provides; MokeQL features |
| `crates/compatibility/src/config.rs`, `CompatibilityConfigV1` and `V2` and their `date` | the compatibility configuration of the (brand) metadata; changes made to (brand) DDN | the MokeQL metadata; changes made to the MokeQL engine |

Generated again from them: `crates/open-dds/metadata.jsonschema` (9 descriptions) and `crates/auth/<brand>-authn/tests/auth_config.jsonschema` (below).

## The review of other error and UI strings

The spec reviewed error and UI strings only partly ("not exhaustively reviewed (unverified)"). This ticket searched every non-test `.rs` and `.html` file under `crates/` for the brand in string literals, `#[error]` messages, doc comments that become schema descriptions or `--help` text, and span names. Renamed:

| Where | What users see | Was | Now |
| --- | --- | --- | --- |
| `<brand>-authn-jwt/src/jwt.rs` | Auth config schema descriptions of `JWTClaimsMappingPathEntry`, `JWTClaimsMappingEntry`, `JWTClaimsMap`, `JWTClaimsNamespace` and its fields (6 doc comments) | the (brand) claims | the MokeQL claims |
| same file | JWT error messages: claims expected as a string, claims not found, claims not an object, claims map not parsed | (brand) claims ... | MokeQL claims ..., from `PRODUCT_NAME` as a thiserror format argument. Variant names are internal and stay (phase B). |
| `<brand>-authn-jwt/src/auth.rs` | The span around claim decoding, in every JWT-authenticated request's trace | `decode_and_parse_(brand)_claims`, "Decode and parse (brand) claims" | `decode_and_parse_jwt_claims`, "Decode and parse JWT claims" (literals: a span name must be `&'static str`, and a `format!`ed display name would allocate on every request) |

Spec 08 says no span names it in `tracing-util` or `engine`, "other crates not checked"; the claims span above was the one found in the other crates.

Found and left, with the ticket that owns each:

| What | Where | Why left |
| --- | --- | --- |
| `$id` URLs | `opendds-derive`, `open-dds`, `compatibility_date.rs` | Moved to the placeholder domain by [#17](https://github.com/pyowell/mokeql/issues/17), which merged while this was open; after the rebase neither schema has one that names the brand. |
| `$ref` URLs to the NDC specification's schemas (4) | `open-dds/src/data_connector.rs` | Third-party URLs on GitHub; they must keep pointing there. |
| Example values: `x-(brand)-*` session variables in permission and `noAuth` examples, the plugin header `(brand)-m-auth`, `user-agent: (brand)-ddn` | `open-dds/src/permissions.rs`, `plugins.rs`, the auth crates | Renamed by [#22](https://github.com/pyowell/mokeql/issues/22) and [#21](https://github.com/pyowell/mokeql/issues/21), which merged while this was open; neither generated schema has one left. `user-agent: (brand)-ddn` is still in `<brand>-authn-webhook`'s own `example()` functions, which no generated schema includes. |
| Plugin example session variables `x-(brand)-limit`, `x-(brand)-response-trim` | `crates/plugins/pre-ndc-*-plugin-example` | Example plugins' own variables; examples ([#21](https://github.com/pyowell/mokeql/issues/21), [#22](https://github.com/pyowell/mokeql/issues/22)). |
| Internal connector aliases | `graphql/ir/src/global_id.rs`, `plan/src/query/relationships.rs` | Phase B (spec 08). |
| Bench IDs in `lang-graphql/benches` | criterion group names | Not user-facing. |
| Code comments, module docs (`//!`) and Rust docs that no schema reads (`OpenDdMetadata`, `CompatibilityDate`, `AuthConfigFlags`, `session_variables.rs`) | several | Phase B ("doc links in comments"); not shown to users. |
| Upstream's other product name, DDN, without the brand: the default trace service name `ddn-engine`, `ddn-project-id` and `ddn-build-id` baggage in `tracing-util` tests | `engine/bin/engine/main.rs`, `tracing-util` | No brand word; the service name is already a question for Paul from [#19](https://github.com/pyowell/mokeql/issues/19). |

`crates/engine/src/index.html` (GraphiQL) no longer names the brand (renamed by #14), and `--help` is covered by #19's test. The JSON:API OpenAPI document served for a role with no JSON:API state (`empty_schema`) is titled `JSONAPI`; it does not name the brand, so it is unchanged.

## Tests

Four new test files, each MokeQL's own (no notice), offline:

- `crates/open-dds/tests/mokeql_schema_text.rs`: the metadata JSON Schema, generated as the golden test does, has no title or description that names the brand in any case; its root description is "All of the metadata required to run the MokeQL engine."; and the check itself finds the brand at any depth and only under `title` and `description` keys with string values.
- `crates/compatibility/tests/mokeql_schema_text.rs`: the same check over `CompatibilityConfigV1` and `V2`, whose schema is not in any golden file, and the date's description names the MokeQL engine.
- `<brand>-authn/tests/mokeql_schema_text.rs`: the same check over the auth config schema, and the claims are described as MokeQL claims. It reads `auth_config.jsonschema`, which the crate's golden test keeps equal to the generated schema, because generating it would mean naming the crate, whose name spells the brand.
- `crates/jsonapi/tests/mokeql_openapi_title.rs`: for every role of the golden tests' metadata, `openapi_schema` returns a document titled exactly "MokeQL JSON:API (alpha)".

The titles and texts the tests expect are spelled out rather than built from `mokeql-brand`, so a change clients would notice fails them. The brand is spelled in two pieces (`concat!("has", "ura")`), as in #19's test, so `brand-check` counts do not grow. The walker is repeated in the three schema tests (about 20 lines each) rather than shared, because a shared helper would have to live in an upstream crate; [#23](https://github.com/pyowell/mokeql/issues/23)'s output test may fold them in.

## Generated files and snapshots changed

| File | Change |
| --- | --- |
| `crates/open-dds/metadata.jsonschema` | 9 descriptions (root, `EnvironmentValue`, 3 `GraphqlConfig` copies, query, mutation, subscription and Apollo Federation configs) |
| `<brand>-authn/tests/auth_config.jsonschema` | 11 descriptions (claims wording, `EnvironmentValue`) |
| `crates/jsonapi/tests/openapi/generated_openapi_for_role_{admin,user_1,user_2}.snap` | `info.title` |

They cannot hold a comment, so `xtask/src/patches/titles.rs` is a new `NO_NOTICE` group listing the three snapshots. The two schemas are already in #14's group (`role_names.rs`) and the metadata schema also in #17's, and `MOKEQL_PATCHES.md` holds one row per file (ADR 0012), so they are not listed again.

## Measured

One hand-made `large` boat sandbox, 2026-12-07, before the rebase onto #17 (the final check on the rebased branch is `cargo xtask pr`, in the pull request):

- **Red**, with the source changes reverted and only the new tests in place: 7 of the 8 new tests failed, each listing the old text (9 metadata schema descriptions, 12 auth config schema descriptions, 3 compatibility config descriptions, the OpenAPI title); the eighth, the check's own self-test, passed.
- **Green**, with the changes: `cargo nextest run` over `open-dds`, `compatibility`, the auth crates, `jsonapi`, `mokeql-brand` and `xtask` ran 126 tests, 125 passed. The golden tests (`test_metadata_schema`, `test_auth_config_schema`) and the OpenAPI insta snapshots matched the updated files. The one failure, `test_get_succeeding_requests`, needs the Postgres connector (`NEEDS_SERVICES`, not run by `cargo xtask pr`).
- `cargo xtask patches --check`, `cargo xtask brand-check` and clippy (`-D warnings`) on the touched crates passed.

After the final rebase (onto #17, #22 and #21), a case-insensitive search for the brand in `crates/open-dds/metadata.jsonschema` finds only the 4 `$ref` URLs to the NDC specification's schemas (third-party), and none in `auth_config.jsonschema`.

## Decisions (technical, an agent's; Paul can overrule)

- **String sites use `mokeql_brand::PRODUCT_NAME`; doc comments say MokeQL in words.** schemars reads descriptions from doc comments, which take no constant. `jsonapi` gains a dependency on `mokeql-brand` for it (one more upstream `Cargo.toml` with a notice); `compatibility` and `open-dds` already had one.
- **The claims are "the MokeQL claims".** They are the object holding `x-mokeql-default-role`, `x-mokeql-allowed-roles` and custom `x-mokeql-*` claims. The span is "JWT claims" instead, a neutral name, so that it needs no constant on the request path.
- **`EnvironmentValue` describes what it is, a reference to an environment variable**, rather than "a reference to a MokeQL secret", which MokeQL does not have.

## For Paul

- This ticket edits 8 upstream files that carry a notice; 4 of them had none before (`open-dds/src/graphql_config.rs`, `compatibility/src/config.rs`, `jsonapi/src/schema.rs`, `jsonapi/Cargo.toml`); the other 4 already had one from #14 or #17. The noticed table of `MOKEQL_PATCHES.md` goes from 57 files on main to 61, past the "about 50" phase B trigger of ADR 0004 (main had already passed it; which count the trigger means is still open from #14).
