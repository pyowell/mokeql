# As built: the plugin example's shared-secret header is `mokeql-plugin-auth`

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md), phase A (examples users copy are user-facing). Ticket [#21](https://github.com/pyowell/mokeql/issues/21). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A", row "`hasura-m-auth` (examples)". Patch list rules: [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md).

Below, "the old name" means upstream's spelling of the header, `hasura-m-auth`.

## What changed

| Old | New | Where |
| --- | --- | --- |
| The old name, the header holding a shared secret in the documented `LifecyclePluginHook` example | `mokeql-plugin-auth`, `mokeql_brand::PLUGIN_AUTH_HEADER` | `crates/open-dds/src/plugins.rs`: `LifecyclePluginHook::example()` (the `json!` key is now `(mokeql_brand::PLUGIN_AUTH_HEADER)`) and `test_lifecycle_plugin_hook_parse`, which builds the same hook by hand and checks the example parses to it |
| The same example in the generated metadata JSON Schema | the new name | `crates/open-dds/metadata.jsonschema`, one line; nothing else in it changed |

`PLUGIN_AUTH_HEADER` is the `mokeql-brand` constant that #46 (the metadata converter) added while this ticket was open; this ticket points its doc at the example and adds a spelling test. It is not `x-mokeql-*`, as the spec names it: the engine never reads or sets it. A hook's config names the headers the engine sends its plugin (`config.request.headers.additional`), and the plugin checks them, so the name only lives in examples. Nothing in the engine changes behaviour.

[ADR 0003](../../0003-x-mokeql-headers-only.md) says every header MokeQL reads or sends is `x-mokeql-*`. This one is the exception the spec makes: the engine sends it only because a hook config names it, as it would any name the operator picks, so it is an example, not a name MokeQL defines. `mokeql-brand`'s docs say so. Whether the example should be `x-mokeql-plugin-auth` instead is Paul's to say; the spec's spelling is used.

## Where the old name was, and what is left

A case-insensitive search for the old name on main before this change finds it in:

- `crates/open-dds/src/plugins.rs` (2) and `crates/open-dds/metadata.jsonschema` (1): renamed here.
- `UPSTREAM-CHANGELOG.md` (6 lines): upstream's changelog, moved there unchanged by #22 and allowlisted as history.
- `crates/mokeql-migrate` (#46): the converter spells the old name once (`src/old_names.rs`) so it can rewrite it, and its test fixtures hold it as input and in the expected report.
- `docs/spec/05-caching.md` (2) and `docs/spec/08-rebranding.md` (2): the spec, which this ticket does not edit. 05 describes upstream's caching plugin, which lives outside this repository; 08 names the old name as what is renamed.
- No plugin example crate (`crates/plugins/*-example`) and no other doc names it: the three example plugins check no shared secret.

Ten files hold a longer, different header name that starts with the old name followed by `-token`: a data connector's `headers` entry (sent to the connector, not to a plugin) whose value tests header escaping. They are `static/metadata.json`, seven test metadata fixtures and three plan snapshots, all in `brand-allowlist.toml`; every one but `static/metadata.json` is in the "Test fixtures and snapshots" group that phase B renames. Not renamed here: the ticket names the plugin header, and spec 08 renames fixture text in phase A only where a rename breaks it. Whether that connector header, at least in the dev metadata `static/metadata.json`, should be renamed in phase A is a question for Paul, asked on #21.

## Tests

- `the_example_plugin_auth_header_is_mokeql_plugin_auth` (open-dds `plugins.rs`): the example's `additional` headers are exactly `["mokeql-plugin-auth"]`, spelled out, so a change users would see in the schema fails it.
- `the_plugin_auth_header_is_mokeql_plugin_auth` (`mokeql-brand`): the constant is `mokeql-plugin-auth`, lower case as `HeaderName::from_static` needs.
- `test_metadata_schema` (open-dds `lib.rs`, golden file): the regenerated metadata JSON Schema matches the committed one, with the new name in the example.
- Red first, on a boat sandbox: before the change, the example test failed with `["hasura-m-auth"]`. With it, the open-dds, mokeql-brand and xtask tests pass, regenerating the schema (`UPDATE_GOLDENFILES=1`) leaves it unchanged, and the engine's plugin tests (`crates/engine/tests/plugins.rs`, 5 of 5, run against the example plugin containers started by `just start-docker-test-deps`) pass.

No test expectation changed except the header name in `test_lifecycle_plugin_hook_parse` and the golden schema.

## Upstream files changed

With the notice, new (1): `crates/open-dds/src/plugins.rs`. The noticed table of `MOKEQL_PATCHES.md` goes from 56 files to 57 on the current main, past phase B's trigger of about 50 (ADR 0004, trigger 2); which count that trigger means is already open for Paul from #14.

Without a notice: `crates/open-dds/metadata.jsonschema`. It is listed in a new `NO_NOTICE` group, defined in the MokeQL file `xtask/src/patches/plugin_auth_header.rs`, with this ticket's reason; it is also in #14's and #17's groups, for their own changes, as #17 did.

## Brand counts

`cargo xtask brand-check` passes and no file's count grows: `plugins.rs` goes from 2 to 0 and `metadata.jsonschema` drops by 1. `brand-allowlist.toml` is unchanged, as for the earlier rename tickets.
