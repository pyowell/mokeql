# As built: role-filtered context and guardrails

[ADR 0025](../../0025-screen-only-mcp-context-prose.md) · [#216](https://github.com/pyowell/mokeql/issues/216)

The [loader](../../../../crates/mokeql-metadata/src/lib.rs) resolves subgraph
targets after OpenDD resolution. See the [metadata guide](../../../metadata/agent-context-glossary.md)
for examples and the rule for a hidden required filter.

The [role view](../../../../crates/mcp/src/visibility.rs) checks linked targets,
then screens just the surviving context text. It skips unattached types and
procedure-only results when collecting names. Excluded terms leave no listing,
URI or contribution to size or ETag. One model key covers visible input and
the effective limits used by tools and cards. Both protocol eras read prebuilt
resources. Query and aggregate roots use the existing guardrail decoders,
and planning still uses the caller's Session.

[Startup tests](../../../../crates/engine/tests/mcp_context.rs) exercise mixed
metadata. [MCP tests](../../../../crates/mcp/tests/agent_context.rs) cover both
tool modes, OpenDD compatibility, operator warnings, role order, warm calls,
and hidden resources.
