---
status: proposed
---

# Screen only MCP context prose

OpenDD descriptions belong to the schema. The same descriptions can appear
in GraphQL introspection. Filtering those strings on MCP alone can remove
ordinary words like “name” from existing catalogs and adds a role-by-role
scan even when there is no MCP context.

Keep OpenDD descriptions and their Markdown formatting unchanged. Apply
the whole-word check only to new `AgentContext` and `Glossary` text after
checking structured links and permissions. Skip the check entirely when
neither kind is present. A withheld string produces an operator warning
that identifies the role and source without repeating the rejected text.

The screen can suppress a homonym and cannot infer meaning from prose.
Authors must scope references explicitly and treat OpenDD descriptions
as public to readers of their containing schema element. See [spec 12](../spec/12-permissions.md)
and [ADR 0023](0023-load-mokeql-kinds-alongside-opendd.md).

This is the proposed default for [#216](https://github.com/pyowell/mokeql/issues/216).
Paul can revise it before merge.

## Notes as built

- [As built: role-filtered context and guardrails](0025/as-built/216-role-filtered-context.md)
