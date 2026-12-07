# As built: phase A ends, with frozen brand-check counts and a test that no output names the brand

Under [ADR 0004: rebrand in two phases, keep Apache-2.0 attribution](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md). Ticket [#23](https://github.com/pyowell/mokeql/issues/23). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "CI guard", items 2 and 4. Notices and the patch list follow [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md).

Below, "the brand" means upstream's product name, the word `cargo xtask brand-check` counts.

## The output test

`crates/engine/tests/no_upstream_brand.rs`, new, offline (so `cargo xtask pr` and Checks run it). It builds a sample engine in the test process and fails when any of its output names the brand in any case, listing every mention with its source and context.

**The sample.** The dev metadata, `static/metadata.json` (what `just run` and the compose `engine` service serve: 17 models, 29 relationships, the roles `admin` and `user_1`, Apollo federation), with its data connector link pointed at a closed local port and the link's headers dropped. Authentication is JWT, with a no-auth alternative mode (`guest`, as `admin`) and a webhook mode whose hook is at a closed port. The router is the binary's: base routes, JSON:API, CORS for any origin, compression. `the_sample_names_no_brand` checks that the metadata, auth config and token name no brand, so any mention found comes from the engine.

**What it checks.**

| Test | Output |
| --- | --- |
| `the_generated_json_schemas_do_not_name_the_brand` | The metadata, auth config and query usage analytics JSON Schemas, generated in the test (not read from the golden files) |
| `introspection_and_served_schemas_do_not_name_the_brand` | GraphiQL's full introspection query as `admin` and as `user_1`, the Apollo federation SDL (`_service { sdl }`), and the OpenAPI documents at `/v1/jsonapi/__schema` and `/v1/rest/__schema` |
| `the_command_line_help_and_errors_do_not_name_the_brand` | `mokeql --help`, `-h`, `--version`, `migrate --help`; and the output of an unknown option, a missing metadata path, `migrate` of a missing path, metadata that does not resolve (the fancy error report), and a file that is not metadata |
| `response_headers_and_error_bodies_do_not_name_the_brand` | Status, headers and body of 30 requests with internal errors exposed: GraphiQL, health, CORS preflight, a successful query; no token, a bad token, an unknown auth mode, an unreachable webhook, a role the token does not allow; bodies that are not JSON, lack a query, exceed the body limit or have no content type; a syntax error, an unknown field, argument or operation, a wrongly typed variable, a field the role may not see, a subscription over HTTP, a WebSocket GET without upgrade; queries, a query by key and an explain whose connector is down; an explain of a bad query; JSON:API with the connector down, an unknown model and no token; an unknown route and a method a route does not take |
| `censored_error_bodies_do_not_name_the_brand` | The same 30 with internal errors censored |

Each of the 25 requests meant to fail must get an error (a non-2xx status or a GraphQL `errors` member), so error bodies are really seen; all 25 did on the first run.

**The one exception**: URLs starting `https://raw.githubusercontent.com/<brand>/ndc-spec/`, the NDC specification's own JSON Schemas, which the metadata JSON Schema references for a connector's schema and capabilities (four `$ref`s). The NDC specification is a third-party dependency (spec 08). The exception is a whole URL prefix, so the brand elsewhere in the same text still counts (`only_the_third_party_urls_are_not_counted`).

The test spells the brand in two pieces (`concat!("has", "ura")`), as #19's `mokeql_binary.rs` does, so the check itself adds no match. Its one allowlist line, in "Phase B: their names elsewhere", is the import of the auth config type from a crate that keeps its name until phase B. That test stays as it is: it also checks `Usage: mokeql` and the version line, which this one does not.

## It fails when output names the brand

In the test file, red by construction:

- `an_error_body_naming_the_brand_fails_the_check`: a query selecting a field named after the brand gets a real validation error from the sample engine whose body echoes that name; the check finds it and `assert_no_brand` panics on that body.
- `the_check_finds_the_brand_in_any_case_with_its_context`, `the_assertion_fails_on_a_mention` (`should_panic`).

On a boat sandbox, as the ticket's test branch, without pushing it: the validation error `no such field on type {type_name}: {field_name}` in `crates/graphql/lang-graphql/src/validation/error.rs` was changed to start with the brand (`"<Brand>: no such field …"`) and the test run again. Eight passed and two failed, `response_headers_and_error_bodies_do_not_name_the_brand` and `censored_error_bodies_do_not_name_the_brand`, each with three mentions:

```
3 output(s) name the upstream brand:
an unknown field, body: …{"data":null,"errors":[{"message":"validation failed: <Brand>: no such field on type Query: NoSuchField"}]}…
a field the role may not see, body: …{"data":null,"errors":[{"message":"validation failed: <Brand>: no such field on type Query: AuthorMany"}]}…
an explain of a bad query, body: …{"explain":null,"errors":[{"message":"validation failed: <Brand>: no such field on type Query: NoSuchField"}]}…
```

Without the change, 10 of 10 pass.

## A leak the test found, renamed

The auth webhook's schema examples (`AuthHookConfigV3` and its GET, POST and header variants in `crates/auth/<brand>-authn-webhook/src/webhook.rs`, and the auth config examples in `crates/auth/<brand>-authn/src/lib.rs`) set the header `user-agent` to upstream's product name followed by `-ddn`. They reach the generated auth config JSON Schema as six example values. They now say `mokeql`; the golden `auth_config.jsonschema` changes on those six lines only. Both source files already had the notice, which now says so; the schema is already in `NO_NOTICE` (#14's `role_names.rs`), and `MOKEQL_PATCHES.md` holds one row per file, so it gets no second row (as #18 did). These are example values an operator copies, not something the engine sends by itself.

## The allowlist, frozen

`brand-allowlist.toml` is rewritten from that day's counts (2026-12-07, after the renames of #14 to #22 and #46): every path's number is its file's count, so `brand-check` reports no headroom; files at zero are gone. 710 entries became 587 (586 paths and the As-built glob). Each group is a kind of file spec 08 lets keep the name:

| Group | Paths | Matches | Spec 08 |
| --- | --- | --- | --- |
| Apache-2.0 attribution | 2 | 5 | `NOTICE`; Legal and attribution (the vendored `nix/docker-entrypoint.sh` names its source). `LICENSE` has no match, so no line |
| Upstream changelog | 1 | 123 | `UPSTREAM-CHANGELOG.md`. `changelog.md` (moved by #22) is gone |
| Third-party dependencies | 12 | 70 | `Cargo.lock` and dependency lines: git dependencies, both lockfiles, the ndc-postgres images, links to and `$ref`s of the NDC specification, and RFC links to where things published under the upstream organisation live |
| Phase B: the auth crates | 11 | 220 | Crate and module names: `crates/auth/<brand>-*` |
| Phase B: their names elsewhere | 82 | 115 | Crate and module names: files whose only matches are those crates' names, as dependencies or imports |
| Phase B: internal names | 5 | 7 | Internal connector aliases: the global ID column and phantom field aliases, and the lexer, parser and validation bench IDs |
| Phase B: comments | 12 | 19 | Docs, "B for comments": comments, doc comments and doc links that reach no output (the output test is what says so) |
| Phase B: unit tests in source files | 3 | 13 | Test fixtures, inside `src/` |
| Phase B: test fixtures | 409 | 668 | Test fixtures and snapshots |
| Pending Paul | 3 | 5 | See "Not decided here" |
| MokeQL's own docs and tooling | 39 + glob | 243 | Legal and attribution, §6 (plain statements of origin), the spec and ADRs that describe the rename, and the guards that name what they refuse |
| `mokeql migrate` | 7 | 71 | ADR 0011 |

Mixed files carry a comment saying what their matches are (`crates/execute/src/ndc/client.rs`: NDC links, the NDC version header comment and test URLs; `docker-compose.yaml`: two third-party images and the dev host).

The ticket's "Done when" lists LICENSE, NOTICE, the changelog, `Cargo.lock`, third-party dependency lines, and until phase B the auth crates and test fixtures. The groups beyond that list are the spec's own other categories that wait for phase B (crate imports, internal aliases, comments, dev hosts), MokeQL's own design records (spec 08's §6 statements, and the spec itself, which this ticket may not edit), and the converter ADR 0011 decided. None is a user-facing name: the output test checks that.

## Decisions (technical, an agent's; Paul can overrule)

- **The As-built glob stays**, at 10 per file, for new notes only: existing notes now have exact lines at their counts. Without it, every parallel ticket's note that names a rename would edit the allowlist (#13's reason for it).
- **Headroom is reported, not refused.** A rename that lowers a count still passes without touching the allowlist, as #13 built it; the header asks the renaming pull request to lower or drop the line. Failing on headroom would make every rename edit this file, which parallel tickets would conflict on. brand-check's report of such lines now asks to lower or drop them.
- **The sample drops its connector link's headers.** One is named after upstream's plugin auth example header (below); it is sent only to the connector, never to a client.
- **The exit status of a startup failure is not asserted.** `mokeql` prints "Error while starting up the engine" and still exits 0 (`main.rs` prints the error and returns). The test checks what it prints, which names no brand; the exit status is a separate, existing bug.
- **The NDC exception applies to every output**, not only the JSON Schemas: it is a whole URL prefix, which no error or header has any reason to carry otherwise.

## Known limits

- GraphQL over WebSocket is checked only as far as a GET without upgrade: the `graphql-ws` protocol's own messages (connection init, auth and subscription errors sent over the socket) are not.
- Every connector call fails, so no response with rows is checked; rows come from the connector, not the engine.

## Not decided here

Frozen at today's counts, for Paul (the "Pending Paul" group):

- `static/metadata.json`: its connector header named after upstream's plugin auth example header (asked on #21, PR #91), and its dev host.
- `crates/plugins/pre-ndc-request-plugin-example` and `-response-plugin-example`: their code reads session variables with the old prefix (left by #22).

Also open from #21's review: when to rename the connector headers, how the plugin header is spelled (`mokeql-plugin-auth` or `x-mokeql-…`), and which count ADR 0004's phase B trigger of about 50 patched files means. Counts as they stand after this ticket: 61 upstream files carry the notice (unchanged by it), and the "cannot carry the notice" table has 253 rows.

## Verified on boat

One hand-made `large` sandbox, deleted afterwards:

- `cargo nextest run -p engine --test no_upstream_brand`: 10 of 10 passed in 0.21 s; with the brand in the validation error, 8 passed and 2 failed as above.
- `cargo xtask brand-check`: 2,744 files checked in 630 ms, 587 with the name (586 after the rebase and review fixes), none over the allowlist and no headroom.
- `cargo clippy -p engine -p xtask -p <brand>-authn -p <brand>-authn-webhook --all-targets --locked -- -D warnings`: clean.
- `cargo xtask patches`: regenerated `MOKEQL_PATCHES.md` (three notices reworded).
