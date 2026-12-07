# As built: `mokeql migrate`, the one-time metadata converter

Under [ADR 0011: a one-time converter migrates metadata written for the upstream engine](../../0011-one-time-hasura-metadata-converter.md). Ticket [#46](https://github.com/pyowell/mokeql/issues/46). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "One-time converter". Also follows [ADR 0003](../../0003-x-mokeql-headers-only.md) (the names it writes), [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md) (names from `crates/mokeql-brand`, the brand check), [ADR 0002](../../0002-rust-only.md) and [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md) (notices and the patch list).

Below, "the old prefix" is upstream's `x-` prefix that `mokeql_brand::UPSTREAM_NAME_PREFIX` holds, and "old names" are upstream's spellings of the names phase A renamed.

## What it does

`mokeql migrate <PATH>` reads an OpenDD metadata or auth config JSON file, or every `.json` file under a directory (names starting with a dot skipped), and rewrites the old names in it:

| Where (JSON member names) | Rewrite |
| --- | --- |
| a `sessionVariable` string, anywhere: permissions, presets, authorization rules, relationship mappings, connector argument presets, trace attribute mappings | old prefix to `x-mokeql-`, the rest of the name kept |
| each string of a `forward` list (headers a connector link, webhook or hook forwards) | old prefix to `x-mokeql-` |
| keys of `sessionVariables` (noAuth) and of `claimsConfig.locations` (JWT claim mappings, including the default and allowed role claims) | old prefix to `x-mokeql-` |
| `claimsConfig.namespace.location` | upstream's default claims namespace token to `mokeql_brand::JWT_DEFAULT_NAMESPACE` (today the `mokeql.example` placeholder, #33) |
| `$schema`, `$id`, `$ref` | upstream's metadata schema URLs to `SCHEMA_ID_BASE` and `ENVIRONMENT_VALUE_SCHEMA_ID` |
| keys of `additional` (headers a hook, link or webhook adds) | upstream's plugin example header to `mokeql_brand::PLUGIN_AUTH_HEADER`, `mokeql-plugin-auth` (new constant) |

Nothing inside a `literal` is rewritten. It prints one line per change (file, JSON pointer into the input, old, new), then one line per key or string that still holds an old name but is left as is, then a summary:

```text
tests/fixtures/upstream/metadata.json: /subgraphs/0/objects/10/definition/permissions/rulesBased/0/allow/condition/equal/left/sessionVariable: "x-…-role" -> "x-mokeql-role"
tests/fixtures/upstream/metadata.json: /subgraphs/0/objects/8/definition/headers/x-…-dev-token: left as is: "x-…-dev-token"
3 files: 18 changes, 4 names left as is; nothing written (pass --output or --in-place to write).
```

"Left as is" means a string holding the old prefix, upstream's claims namespace, its schema URL root or its plugin header, in a place the converter does not own: a literal value, a JWT claim path (tokens decide those), a header another service reads (a connector link's `headers`), or a key whose new name the same object already has. Other text naming the upstream brand (descriptions, dev host URLs) is not a name and is not reported.

Without `--output` it only reports. `--output <PATH>` writes a copy (a file for a file, a directory for a directory, which may not be inside the input; no copy may land on an input file); `--in-place` rewrites the input files that change. Everything is read and converted before anything is written, so an unreadable or non-JSON file stops the run with nothing written. Exit status: 0 when nothing is left as is, 1 when something is (the files are still written), 2 on an error. Converting converted metadata changes nothing.

`mokeql --help` lists the command and `mokeql migrate --help` explains it; neither names the upstream brand (spec 08, "CI guard"): the help describes the old names ("the upstream prefix", "the upstream default JWT claims namespace") and only the report quotes them, from the user's files, as #15's warning quotes a variable.

## How

- `crates/mokeql-migrate`, new and MokeQL's own: `convert` (one JSON document, `src/convert.rs`), `run` and `main` (files, report, exit status, `src/lib.rs`), `Args` (clap), and `src/old_names.rs`, upstream's spellings, the one MokeQL source file besides `mokeql-brand` that spells them on purpose.
- `mokeql-brand` gains `PLUGIN_AUTH_HEADER`. The other new names were already there (#14, #16, #17).
- Upstream files, each with its notice extended: `crates/engine/bin/engine/main.rs` (the subcommand: `migrate` is a clap subcommand beside the engine's options, which are required only without one, so the image's `METADATA_PATH` and `AUTHN_CONFIG_PATH` do not get in its way), `crates/engine/Cargo.toml` and the workspace `Cargo.toml`. `MOKEQL_PATCHES.md` regenerated.

**Decisions (technical, an agent's, Paul can overrule):**

- The walk reads plain JSON and recognizes a name by the member that holds it, not by parsing OpenDD and auth config types. It takes every metadata and auth config version, and files that are neither (a user's JSON Schema), keeps members in their order and needs no change when upstream adds a variant that holds a `sessionVariable`. The cost: a member named `sessionVariable` or `forward` in a user's own JSON outside a `literal` is rewritten too.
- A changed file is written as `serde_json` pretty-prints it (two-space indent, one array item a line); an unchanged file is copied byte for byte. Paths in the report point into the input.
- JWT claim paths (`claimsConfig.locations.*.path.path`) are left as is and reported: they point into tokens, and mapping old claims explicitly is how ADR 0003 lets an operator read tokens issued for upstream. The namespace in `claimsConfig.namespace.location` is rewritten, as the ticket says, since tokens read that way must carry the `x-mokeql-*` role claims anyway.
- Outgoing headers other than the plugin header (connector link `headers`, `additional` keys with the old prefix) are left as is and reported: the service that receives them decides their names.

## Tests

- `crates/mokeql-migrate/tests/fixture.rs`, offline: the fixture `tests/fixtures/upstream` (OpenDD metadata, an auth config, a JSON Schema referring to upstream's) converts to the hand-written `tests/fixtures/expected`, as values and byte for byte when written; the run prints the hand-written `tests/fixtures/report.txt` (18 changes, 4 names left as is); a second run over the output with `--in-place` changes and writes nothing; dry runs write nothing; the input is never the output without `--in-place`; a directory is not written inside itself, and a copy never lands on an input file (an output that is an ancestor of the input); a non-JSON file stops the run before any write; only `.json` files are read.
- Unit tests in `src/convert.rs`: each rule, any case, keys keeping their place, taken names, `literal`, pointer escaping, idempotence.
- `crates/engine/tests/mokeql_migrate.rs`, offline: the original fixture metadata yields 4 old-prefix session variable warnings from the metadata build (#15) and the converted one none; the converted metadata and auth config load through `engine::resolve_metadata`, and the original auth config does not; the binary: `mokeql migrate --help` explains it without naming the upstream brand, `mokeql --help` lists it, the written copy and exit 1 with names left as is, exit 0 and 2, all with the image's environment set.

## Done when

- Fixture and second run: the tests above.
- Warnings: 4 with the original fixture, 0 converted (test above).
- On boat, against the dev stack's metadata, `mokeql migrate static` (`static/metadata.json`, 580 KB, and the five auth configs in `static/auth/`) took 0.09, 0.06 and 0.07 s wall in three runs (`/usr/bin/time`, the debug build the tests use, a `large` sandbox, 24 MB peak memory). It reports 6 files, 4 changes (the user-id session variable of one model permission and of three noAuth configs) and 1 name left as is (a connector link header that begins with the old plugin header's name), and exits 1.

## Brand counts

`cargo xtask brand-check` passes. As the ticket asks, `brand-allowlist.toml` gets a group of its own for the converter: `old_names.rs` (5) and the fixture files, which spell old names on purpose (inputs 12, 11 and 3; expected copies 4 and 4, the names left as is; the report 32). The new tests spell no old name (the fixture folder is `upstream`; the help test spells the brand in two pieces, as #19's does), and the help names none. No existing count was raised.

## Left for Paul or other tickets

- **Question for Paul:** JWT claim paths. The ticket says the default claims namespace becomes MokeQL's; the converter does that in `claimsConfig.namespace.location`, but leaves JSON pointers inside `claimsConfig.locations.*.path.path` (which may start with the old namespace and end in an old claim name) as they are and reports them, so metadata using claim mappings always exits 1. Rewriting them would make MokeQL read the new names from tokens, which the token issuer must then change; leaving them keeps reading tokens issued for upstream, as ADR 0003 suggests. Which one Paul wants is a product choice; the converter can follow either with a small change.
- The plugin header is renamed in metadata as the ticket says, but a plugin that checks the old header must be told the new one; the help says so. Upstream's plugin examples are #21.
- The auth mode header name is a command-line setting (`--auth-mode-header`, `AUTH_MODE_HEADER`), not metadata, so the converter only renames it where metadata lists header names (`forward` lists). Compose files and environments are not converted.
- YAML metadata (`.hml`) is not read: the engine reads JSON.
