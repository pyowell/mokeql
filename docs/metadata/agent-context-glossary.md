# AgentContext and Glossary

## Design constraints

**Binding.** OpenDD [rejects unknown kinds](../research/0031-unknown-metadata-kinds.md).
The [loader](../../crates/mokeql-metadata/src/lib.rs) separates registered kinds
before parsing OpenDD and resolves references afterward. Both v1 context kinds
belong to a subgraph. Bind `AgentContext` by kind and qualified name to a
Model, Command, ObjectType or Relationship. A [relationship](../../crates/metadata-resolve/src/stages/relationships/mod.rs)
needs its source type and name. Resolve each optional `Glossary` field link
against its model's object type. Reject missing or ambiguous bindings at
startup with the object and JSON location. Context excludes example queries.
See [spec 11](../spec/11-metadata-kinds.md) and [#216](https://github.com/pyowell/mokeql/issues/216).

**Visibility.** Apply server and role [McpConfig exposure](mokeql-kinds.md)
and [permissions](../spec/12-permissions.md) before rendering any text, link
or URI. The [role view](../../crates/mcp/src/visibility.rs) requires model
select and type output access, filters fields, checks relationship targets
and includes only executable functions. Use that view for [tool descriptions](../spec/10-mcp-frontend.md),
terms, summaries, lists and reads. [Compact `describe_model`](../adr/0016/as-built/102-compact-mode.md)
returns the card's exact Markdown. Unknown roles see nothing. Hidden and
unknown URIs both return [`-32602`](../adr/0016/as-built/101-context-resources.md).

**Sharing.** [Prebuild lists per role](../adr/0007-own-mcp-layer-on-axum.md).
[Tools and cards](../adr/0023/as-built/205-mcp-config.md) can share content
only when all inputs affecting the bytes or behavior agree, including
visible terms, related targets and effective limits. Even on a [decoded-call
cache hit](../adr/0021-decoded-call-cache-for-mcp-tool-calls.md), the
[planner](../adr/0006-mcp-frontend-inside-the-engine.md) applies the caller's Session.

**Guardrails.** Check every query and aggregate root independently, including
each compact alias. [Required filters](../adr/0016/as-built/97-row-tool-decoders.md)
count flat equalities and root comparisons through AND alone. Positive null
tests count. OR, NOT, relationship predicates and includes cannot satisfy them.
[Key lookups, includes and functions](../adr/0016-crates-mcp-shape.md#guardrails-checked-inside-the-decode)
are exempt from required filters. Never drop a requirement or expose a hidden
field to explain a failure.

Use the smaller of `maxRows` and the role's effective `maxRowLimit`. Keep
the advertised default within it and reject explicit excess. Array includes
use the target's limits. Object includes have no row limit. Key lookups
return at most one row. [Grouped aggregates](../adr/0016/as-built/99-aggregate-tool.md)
default to a limit on groups. Ungrouped aggregates use all matching rows
unless an explicit limit bounds the input.

## Add context to a subgraph

Append these two objects to the `objects` array in the subgraph that declares
`Actors`. This example uses the [Actors fixture](../../crates/engine/tests/mcp_aggregates/actors.json)
with its [connector schema](../../crates/engine/tests/execute/common_metadata/custom_connector_v02_schema.json).

```json
[
  {
    "kind": "AgentContext",
    "version": "v1",
    "definition": {
      "target": { "model": "Actors" },
      "summary": "One credit per performer and film.",
      "whenToUse": "Find the cast of a film.",
      "whenNotToUse": "Count distinct people.",
      "businessRules": ["Count each credit once."],
      "fields": {
        "movie_id": { "meaning": "Film identifier", "synonyms": ["film number"] },
        "name": { "meaning": "Credited spelling" }
      },
      "outsideDocs": [
        { "title": "Credits", "url": "https://example.org/credits", "global": true },
        { "title": "Billing", "url": "https://example.org/billing",
          "description": "How to spell a credit",
          "scope": [{ "model": "Actors", "field": "name" }] }
      ],
      "guardrails": { "maxRows": 20, "requiredFilters": ["movie_id"] }
    }
  },
  {
    "kind": "Glossary",
    "version": "v1",
    "definition": {
      "name": "cinema",
      "terms": [
        { "term": "Credit", "definition": "An appearance in a film.",
          "relatesTo": [{ "model": "Actors" }] },
        { "term": "Billing", "definition": "The name printed in the credits.",
          "relatesTo": [{ "model": "Actors", "field": "name" }] }
      ]
    }
  }
]
```

The role that sees only `id` and `movie_id` can read the Credit term and the
Credits link. The Billing term, its link and the spelling guidance are absent.
Term links and document scopes are conjunctive. An unlinked term is shared
vocabulary. Mark a document global explicitly or give it a nonempty scope.
Links are static references. The server never contacts the site.

## Targets and validation

Each target is local to its subgraph. Use one context per target. For example,
the [articles fixture](../../crates/jsonapi/tests/static/metadata.json) accepts
these additional objects.

```json
[
  {
    "kind": "AgentContext", "version": "v1",
    "definition": {
      "target": { "type": "Article" },
      "summary": "Published stories",
      "fields": {
        "article_id": { "meaning": "Story number", "unit": "serial", "synonyms": ["reference"] }
      }
    }
  },
  {
    "kind": "AgentContext", "version": "v1",
    "definition": {
      "target": { "relationship": { "sourceType": "Article", "name": "Author" } },
      "summary": "Credited writer"
    }
  },
  {
    "kind": "AgentContext", "version": "v1",
    "definition": {
      "target": { "command": "get_article_by_id" },
      "summary": "Find a story",
      "arguments": { "article_id": "Story number" }
    }
  }
]
```

Use these same target shapes in document scopes. A model scope may also
specify a field. Type context applies to models and function results of that
type. A model or command's own column meaning takes precedence. Only visible
relationships contribute text. Write prose for all readers of the target.
Only `AgentContext` and `Glossary` text passes through the whole-word
screen. The catalog checks hidden MCP identifiers case-insensitively,
including preset arguments. An unrelated nested type or a result type used
only by a procedure does not reserve words. A homonym can still suppress a
harmless description. Each withheld string produces a startup warning for
the role and location. Use structured links for access control.

OpenDD descriptions keep their existing formatting and visibility, including
when context is present. Treat them as visible to everyone who sees the
schema element. Only new annotations are escaped for Markdown. Document
URLs keep their original punctuation. See [ADR 0025](../adr/0025-screen-only-mcp-context-prose.md).

Glossary names must be unique across subgraphs because each name has a
single resource URI. Use letters, digits, hyphens and underscores. Terms
are unique within a glossary. A glossary with no visible terms has no URI
or listing for that role.

A model name in a resource URI must identify exactly one visible model.
If two subgraphs expose the same name to a role, narrow exposure before
attaching context or linking that model in a term.

Only model targets can carry guardrails. Use a positive `maxRows` and
comparable scalar fields for `requiredFilters`. If an exposed role can
select the model but cannot read a required field, the metadata fails to
load. The operator gets the object location, filter index, model and role.
No caller receives a field name from that failure. A role excluded from
the model does not block startup.

Both protocol eras read the same prebuilt Markdown. The role's
`maxDescriptionChars` caps metadata descriptions by character. Modern
sizes count UTF-8 bytes. A reload rebuilds the catalog and its role-specific
decoded-call cache. No document fetch, session state or result cache is
needed.

## Known limitation with error locations

Append extension objects after OpenDD objects in each array. The loader reports
extension errors against their original JSON indexes. OpenDD sees the array
after removing extensions, so its diagnostics count only OpenDD objects.
If an extension precedes a malformed OpenDD object, the engine can highlight
an earlier entry in the original input. Moving the extensions to the end
preserves those indexes.
