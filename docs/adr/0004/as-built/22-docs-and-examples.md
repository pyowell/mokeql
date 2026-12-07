# As built: docs and examples use `x-mokeql-*`, and the upstream changelog is `UPSTREAM-CHANGELOG.md`

Under [ADR 0004: rebrand in two phases, keep Apache-2.0 attribution](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md). Ticket [#22](https://github.com/pyowell/mokeql/issues/22). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A", row "Docs and examples". Notices and the patch list follow [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md); the move of the changelog adds a rule to it, described in [its own note](../../0012/as-built/22-moved-upstream-files.md).

## What changed

| Where | Change |
| --- | --- |
| `docs/roles-and-annotations.md` | The two session variables of its examples use `x-mokeql-*`. Its two links into the old upstream engine repository (a source file at a line that no longer exists, and an old pull request) point at this repository's files instead: `crates/graphql/frontend/src/query.rs`, where a GraphQL request is served, and `crates/graphql/schema/src/types.rs`, where `NamespaceAnnotation` is defined. Notice added. |
| `rfcs/support-for-multiple-auth-configs.md` | The auth mode header is `X-MokeQL-Auth-Mode` (its name since #16), its example session variable `x-mokeql-user-id`, and "the engine" replaces the upstream product name. Notice added. |
| `static/metadata.json` | The model permission of role `user_1` reads `x-mokeql-user-id`. This is the metadata `just run` and the compose `engine` service serve, so its build no longer warns about an old-style session variable (#15). |
| `static/auth/auth_config.json`, `auth_config_v4.json`, `noauth_config_v3.json` | Their `noAuth` mode sets `x-mokeql-user-id`. |
| `crates/open-dds/examples/reference.json` | Its permissions read `x-mokeql-user-id` and `x-mokeql-title-search`. Only the open-dds round-trip and span-path tests read it; neither looks at session variable names. |
| `crates/open-dds/src/permissions.rs` | The 17 session variables of its JSON Schema examples (rules-based and role-based model, type and command permissions) use `x-mokeql-*`. Since #14 the role variable is `x-mokeql-role`, so the examples that compared against the old name showed a variable the engine never sets. Notice extended. |
| `crates/auth/hasura-authn-noauth/src/lib.rs` | The example `noAuth` config sets `x-mokeql-user-id`. Notice added. |
| `crates/auth/hasura-authn/src/lib.rs` | The description of `SessionVariableToTraceAttributeMapping.sessionVariable` gives `x-mokeql-tenant-id` as its example. Notice extended. |
| `crates/open-dds/metadata.jsonschema`, `crates/auth/hasura-authn/tests/auth_config.jsonschema` | The same names, in the golden JSON Schemas generated from those examples and descriptions (already listed in `NO_NOTICE` by #17 and #14). The golden-file tests check that they match generation. |
| `changelog.md` | Moved, unchanged, to `UPSTREAM-CHANGELOG.md`, which `brand-allowlist.toml` already lists with the same count (123). |
| `xtask/src/patches/docs_and_examples.rs` | New `NO_NOTICE` group for the five JSON files above, which cannot hold a comment. |
| `xtask/src/patches.rs` | A `MOVED` rule, so the move passes `cargo xtask patches --check` ([note](../../0012/as-built/22-moved-upstream-files.md)). |

No MokeQL changelog is started: no pre-push step, script or workflow reads one (`cargo xtask pr`, `.github/boat/`, `scripts/`, the justfile and the workflows were checked).

## What is left, and why

Only session variable names (in docs, example metadata and the examples and descriptions of the generated JSON Schemas), the auth mode header and links that pointed at upstream's own repository changed. These stay:

- **`static/metadata.json`**: the dev host of its connector URL (phase B, "dev hosts") and the connector header named after the plugin auth example header (that header belongs to [#21](https://github.com/pyowell/mokeql/issues/21)).
- **`rfcs/aggregations.md`** (a hosted mock and its repository under the upstream organisation), **`rfcs/open-dd-boolean-expression-types.md`** and **`rfcs/open-dd-field-argument-types-changes.md`** (the NDC specification, a third-party dependency published under the upstream organisation): links to where those things live, not names MokeQL renamed.
- **Plugin example crates** (`crates/plugins/pre-ndc-*-plugin-example`): their code reads session variables with the old prefix. They are code, not docs or example metadata, the plugin tests that need the Docker services depend on them, and #21 edits the same crates.
- **Tests and code comments of the auth crates** (JWT, webhook, core): session variables with the old prefix in unit tests and doc comments that do not reach a generated schema. Fixtures and comments wait for phase B.

## Done when, measured

Matches of the brand-check needle (case-insensitive), counted with `grep -oi` over each file, before and after this change on main as of #72:

| Files | Before | After | What the remaining ones are |
| --- | --- | --- | --- |
| `docs/roles-and-annotations.md` | 4 | 0 | |
| `docs/architecture.md`, `docs/errors.md` | 0 | 0 | |
| `README.md` | 9 | 9 | Attribution and origin: "built on" and "based on" the upstream v3 engine, v2 out of scope, the subtree split's source, and the NOTICE paragraph (derived from, copyright, not affiliated) |
| `CONTRIBUTING.md` | 5 | 5 | Origin: how MokeQL syncs with the upstream repository (heading, link, `git remote add upstream`) |
| `docs/agents/issue-tracker.md` | 2 | 2 | Origin: the `upstream` remote and the rule never to write to it |
| `docs/research/0029-…md` | 1 | 1 | A source path in a phase B auth crate |
| `docs/spec/*.md` | 122 | 122 | MokeQL's specification: where MokeQL comes from and what it renames. Not edited (the spec is Paul's) |
| `docs/adr/*.md` and `docs/adr/*/as-built/*.md` | 65 | 65 | Decisions and notes of other tickets about the origin and the renames. Not edited. This note adds 3, all paths of phase B auth crates |

The ticket's "zero apart from attribution lines" holds for the upstream docs in `docs/` and for `README.md` and `CONTRIBUTING.md`, whose every remaining match names the upstream engine as MokeQL's origin. MokeQL's own design records under `docs/spec/`, `docs/adr/`, `docs/research/` and `docs/agents/` keep 190 matches: they describe the rename itself. Whether they count is a question for Paul, listed on the ticket.

## Link check

lychee 0.24.2 (a Rust link checker, prebuilt release binary checked against its published SHA-256), on a boat sandbox, Dec 7, 2026:

- **Offline, every tracked Markdown file** (relative links and paths inside the repository): 723 links, 415 unique, **0 errors**. No file links to `changelog.md` by path, so nothing pointed at the old name.
- **Online, file by file** (`--include-fragments`):

| File | Links | OK | Errors |
| --- | --- | --- | --- |
| `UPSTREAM-CHANGELOG.md` | 106 | 10 | 96 |
| `docs/roles-and-annotations.md` | 2 | 2 | 0 |
| `rfcs/support-for-multiple-auth-configs.md` | 0 | 0 | 0 |
| `README.md` | 8 | 8 | 0 |
| `CONTRIBUTING.md` | 12 | 12 | 0 |
| This note and the ADR 0012 note | 12 | 12 | 0 |

Every link in `UPSTREAM-CHANGELOG.md` is an absolute URL, so the move cannot break one; git records the move as an exact rename (100 % similar), so its links are the same as those in `changelog.md` before. The 96 that fail failed there too: 92 release tags and one compare link of the old upstream engine repository, which now answers 404, one pull request of that repository (404), and two anchors missing from a page of the upstream docs. Fixing them would edit upstream's history and make every sync conflict, so they stay.

## Tests

Offline, in `xtask/tests/patches.rs` (see [the ADR 0012 note](../../0012/as-built/22-moved-upstream-files.md)). The JSON edits are covered by the existing round-trip tests that read those files (`open-dds`: `test_serialize_reference_metadata`, `test_spanned_path`; `engine`: `stage_spans`, which loads `noauth_config_v3.json` and runs as `admin`, so the variable it sets is never read). No test reads the other three `static/` files.

The schema examples are covered by the golden-file tests that generate the two JSON Schemas (`open-dds`: `test_metadata_schema`; the auth crate: `test_auth_config_schema`), which fail if the hand-applied rename in the goldens differs from what the examples now generate, and by the schema validation tests of both crates (`test_validate_json_schema`, `test_validate_auth_config_json_schema`).
