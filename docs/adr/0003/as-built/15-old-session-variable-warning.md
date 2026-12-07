# As built: the metadata build warns when permissions read an old-prefix session variable

Under [ADR 0003: MokeQL names are `x-mokeql-*` only](../../0003-x-mokeql-headers-only.md). Ticket [#15](https://github.com/pyowell/mokeql/issues/15). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A", last bullet. Also follows [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md) (names through `crates/mokeql-brand`) and [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md) (notices and the patch list).

Below, "the old prefix" is upstream's `x-hasura-`.

## What it does

Clients send `x-mokeql-*` session variables, so a permission that reads one with the old prefix never gets the value a client meant for it. `metadata_resolve::resolve` now returns one `Warning::OldSessionVariable` per object, role and variable, for example:

> Permissions of model Articles (in subgraph default) for role user1 read the session variable "x-hasura-user-id", but clients send x-mokeql-* session variables, so it never gets a value from them. Rename it "x-mokeql-user-id".

It is a warning, never an error (no compatibility flag turns it into one), so the build goes on and the engine prints it at start-up with the other warnings. The metadata converter ([ADR 0011](../../0011-one-time-hasura-metadata-converter.md), [#46](https://github.com/pyowell/mokeql/issues/46)) is what fixes such metadata. The text names the upstream brand only inside the quoted variable; the rest is MokeQL's.

What it covers: model, type, command and view permissions, role-based and rules-based. Every place a permission can read a session variable is walked: select filters (with relationship, nested-field, and/or/not predicates), argument presets (a value, or a boolean expression preset), type input field presets, and the conditions of authorization rules. Rules name no role, so their warning says "in an authorization rule" instead. A permission that reads the same variable twice warns once. The prefix matches in any case: the engine keeps the case metadata is written in.

What it does not cover: session variables read outside permissions, which the ticket and spec 08 do not name. At least two places can: the values of a data connector link's `httpHeaders.additional` headers, and a relationship mapping whose source is a `value` expression. The header names a link forwards (`httpHeaders.forward`) are header names, not session variables. The role session variable with the old prefix is covered like any other.

## How

- `crates/metadata-resolve/src/stages/old_session_variables.rs`, new and MokeQL's own: a walk over the unresolved OpenDD permissions in the `MetadataAccessor`, after the permission stages. It destructures every permission, rule, predicate, condition and value type in full, so a field or variant upstream adds fails to compile there until the walk covers it. It reads the metadata once and allocates only for what it finds (and a short string per session variable it checks), at start-up only.
- `mokeql-brand` gains `NAME_PREFIX` (`x-mokeql-`) and `UPSTREAM_NAME_PREFIX`, the old prefix, which the converter can use too.
- Upstream files, each with the notice: `crates/metadata-resolve/src/stages/mod.rs` (the module and one call), `crates/metadata-resolve/src/types/warning.rs` (the variant), `crates/metadata-resolve/Cargo.toml` (the `mokeql-brand` dependency; reason extended).

**Decision (technical, an agent's, Paul can overrule):** a typed walk of the OpenDD permissions rather than serializing them to JSON and searching for `sessionVariable` keys. The JSON search would be shorter and catch future variants without a code change, but it costs a serialization of every permission at each metadata build, inside the 3% instruction-count gate on `iai_metadata_resolve`, and could match text inside literal values.

## Tests

- `crates/metadata-resolve/tests/old_session_variables.rs`, new, offline:
  - The `partial_supergraph` fixture with its permission's `x-mokeql-user-id` put back to the old spelling yields exactly one warning, naming model `Articles`, role `user1`, the old variable and its new spelling; as it is, it yields none.
  - The warning text contains the upstream brand only inside the quoted variable.
  - Nine fixtures, covering every kind above, warn as listed with the old prefix put back on the variables their permissions read, and not at all without it.
- Unit tests in the module: the prefix check (only a prefix, any case), one warning per variable, and the text of a rules-based warning.
- Red check: with the module's call removed, the three tests that expect a warning fail and the one that expects none passes.

## Tests that broke, and what changed in them

The `tests/passing` golden test of metadata-resolve snapshots the warnings `resolve` returns, so the nine passing fixtures whose permissions read a session variable with the old prefix broke. Updating their snapshots to show the new warning would have raised the brand count of each snapshot, which the brand check forbids, so instead the session variables those permissions read are renamed to `x-mokeql-*` in the nine `metadata.json` fixtures, as the converter would. Their `resolved.snap` snapshots change only in the variable names they print and, where rules dedupe conditions by hash, in those hashes. No other expectation changed, and no test was skipped or weakened. The nine are listed in the new test, and with their snapshots (18 files, which cannot hold a notice) in `xtask/src/patches/old_session_variables.rs`, a `NO_NOTICE` group of its own. Seven of the nine snapshots are also in #14's group.

`boolean_expression_type/partial_supergraph` is also an input of the `iai_metadata_resolve` bench; the rename keeps every string the same length.

## Brand counts

`cargo xtask brand-check` passes; the renames lower the counts of the 18 fixture and snapshot files. One new MokeQL file must spell the old prefix, once: `crates/mokeql-brand/src/lib.rs`, the constant, which joins the "MokeQL's own docs and tooling" group of `brand-allowlist.toml` at 1. The new test builds the old names from that constant and spells out only the new ones. No existing count was raised.

## Left for other tickets

- Spec 08's output test ("Check real output") does not exist yet; when it does, this warning is the one place its text may quote an old-prefix name.
- Session variables with the old prefix read outside permissions (connector link `httpHeaders.additional` values, relationship mapping `value` sources): a later warning or the converter, if Paul wants them covered.
- Old-prefix names in other metadata (header forwarding lists, docs and examples) belong to the converter ([#46](https://github.com/pyowell/mokeql/issues/46)) and the docs ticket ([#22](https://github.com/pyowell/mokeql/issues/22)).
