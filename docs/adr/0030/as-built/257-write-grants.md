# As built: Per-role MCP write grants

[ADR 0030](../../0030-selective-mcp-writes.md) · [#257](https://github.com/pyowell/mokeql/issues/257)

**Grant resolution.** [Startup](../../../../crates/engine/src/state.rs) and
[reload](../../../../crates/engine/bin/engine/reload.rs) resolve the sidecar
before building the MCP catalog. Reload reports the failed stage and keeps
the current generation. The [grant compiler](../../../../crates/mokeql-metadata/src/write_grants.rs)
checks each exact procedure against the role’s
[effective exposure](../../../../crates/mokeql-metadata/src/lib.rs) and
[CommandPermissions](../../../spec/12-permissions.md). The existing
[function filter](../../../../crates/mcp/src/visibility.rs) also keeps
[compact `call_command`](../../../../crates/mcp/src/compact.rs) read-only.

**Connector eligibility.** The [resolved NDC capabilities](../../../../crates/metadata-resolve/src/stages/data_connectors/types.rs)
for v0.1 and v0.2 cannot verify additive effects, a side-effect-free preview, an atomic check for
target changes or a receipt committed with the write. Mutation explain
support alone proves none of these. Both bundled custom connectors
([v0.1](../../../../crates/custom-connector-ndc-v01/src/schema.rs),
[v0.2](../../../../crates/custom-connector/src/schema.rs)) advertise neither
transactional mutations nor mutation explain. Until a connector can supply
the [required guarantees](../../0030-selective-mcp-writes.md#what-a-role-can-call),
every nonempty grant must fail validation, even with `destructive: true`.

**Catalog sharing.** Each role gets its own [tool list](../../../../crates/mcp/src/catalog.rs).
Per-model tools and [cards](../../../../crates/mcp/src/cards.rs) share a
[build key](../../../../crates/mcp/src/tools.rs) that includes a unique index
for each explicit role override. That index lasts one build. Only roles
that name the same procedure with identical effects can share its compiled
grant. The order of `touches` does not matter. The modern `tools/list`
validator for a granted role includes the role, canonical grants and
read-only variant. [Legacy replies](../../../../crates/mcp/src/handle/legacy.rs)
reuse the list members without an ETag. Absent or empty
[allowlists](../../../spec/11-metadata-kinds.md#phase-6-write-allowlist)
retain v1 bytes and validators in both tool modes. Dispatch stays disabled.
