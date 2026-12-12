---
status: accepted
---

# Rebrand in two phases, keep Apache-2.0 attribution, and guard it with `cargo xtask brand-check`

No user-facing Hasura branding: anything a user sees (headers, claims, schema `$id` URLs, titles and descriptions, the binary name, images we build, docs and examples) is renamed now, in **phase A**. Internal names (the `hasura-authn*` crates and modules, internal connector aliases, test fixtures, dev hosts, doc links in comments) wait for **phase B**, which starts only on a trigger: MokeQL stops merging the upstream split (by decision, or six months without meaningful upstream v3 commits), syncs routinely cost more than a few hours, `MOKEQL_PATCHES.md` passes about 50 upstream files, MokeQL changes OpenDD or NDC in ways upstream won't take, or a 1.0 that commits to a permanent fork. Phase A renames live in one place, a new `crates/mokeql-brand` of constants, so each upstream file changes by one line and goes on the patch list; only tests that break are updated in phase A. Apache-2.0 obligations are kept: `LICENSE` and `NOTICE` at the root, a notice in each modified upstream file plus `MOKEQL_PATCHES.md`, third-party notices kept, no Hasura trademarks beyond plain "based on the Hasura v3 engine". A Rust `cargo xtask brand-check` fails CI when "hasura" appears in a file outside `brand-allowlist.toml` or an allowlisted file goes over its frozen count, and an integration test asserts no "hasura" in the generated JSON Schema, introspection, `--help`, response headers or error bodies.

Decided Nov 9, 2026 (spec v0.5). Spec: [08 Rebranding](../spec/08-rebranding.md).

## Consequences

- Renaming in two phases keeps upstream syncs small while MokeQL tracks upstream ([ADR 0001](0001-standalone-v3-only-repo-from-a-subtree-split.md)).
- Before renaming the global-id column alias, check whether it ends up inside Relay global IDs clients store.
- The copyright holder NOTICE names and a legal review before a public release are Paul's to settle ([#43](https://github.com/pyowell/mokeql/issues/43), open). Upstream names no copyright holder for the v3 engine; the ticket records what each upstream licence file says.

## Notes as built

- [As built: `cargo xtask brand-check` and its allowlist](0004/as-built/13-brand-check.md)
- [As built: every custom connector image is built from this repository](0004/as-built/20-custom-connector-from-source.md)
- [As built: the engine binary is `mokeql`](0004/as-built/19-engine-binary-mokeql.md)
- [As built: the default JWT claims namespace and the JSON Schema `$id` base on a placeholder MokeQL domain](0004/as-built/17-claims-namespace-and-schema-ids.md)
- [As built: docs and examples use `x-mokeql-*`, and the upstream changelog is `UPSTREAM-CHANGELOG.md`](0004/as-built/22-docs-and-examples.md)
- [As built: the plugin example's shared-secret header is `mokeql-plugin-auth`](0004/as-built/21-plugin-auth-header-example.md)
- [As built: user-visible titles and descriptions name MokeQL](0004/as-built/18-titles-and-descriptions.md)
- [As built: phase A ends, with frozen brand-check counts and a test that no output names the brand](0004/as-built/23-end-of-phase-a.md)
- [As built: security policy, v3 issue templates and NOTICE attribution](0004/as-built/193-release-housekeeping.md)
- [As built: `mokeql.com` for JWT claims and JSON Schema IDs](0004/as-built/33-domain-mokeql-com.md)
- [As built: v3 overview and self-hosting guide](0004/as-built/201-self-hosting.md)
- [As built: Linux amd64 releases and startup failures](0004/as-built/204-linux-releases.md)
- [As built: verifying self-hosting on Linux amd64](0004/as-built/215-self-host-verification.md)
