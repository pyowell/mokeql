# Configure MCP in the metadata file

For per-user permission variables from a model or file, see [EntitlementProvider](entitlement-provider.md).

Add one `McpConfig` object to `supergraph.objects` in the JSON file passed to
`--metadata-path`. Keep the existing subgraphs and any other supergraph objects.
For example, a graph with the models `Articles` and `Authors`, the function
`get_article_by_id` and the role `reader` could add this object.

```json
{
  "kind": "McpConfig",
  "version": "v1",
  "definition": {
    "exposure": {
      "include": ["default:Articles", "default:Authors", "default:get_article_by_id"]
    },
    "compactThreshold": 25,
    "limits": { "defaultRowLimit": 20, "maxRowLimit": 100 },
    "response": { "maxDescriptionChars": 200 },
    "roles": {
      "reader": {
        "exposure": { "exclude": ["default:Authors"] },
        "limits": { "defaultRowLimit": 5, "maxRowLimit": 10 }
      }
    }
  }
}
```

The object's version is independent of the document version. OpenDD v2
already has a supergraph. In v1 and v3 add `"supergraph": {"objects": [...]}`
at the top level with only MokeQL kinds inside. A bare array has no
supergraph. OpenDD-only files need no changes. Restart the server to apply
changes.

## What a role sees

All fields inside `definition` are optional. The following defaults also apply
when the file has no `McpConfig`.

| Field | Default | Effect on `/mcp` |
| --- | --- | --- |
| `exposure.include` | All | Keep only matching models and commands. An empty array keeps none. |
| `exposure.exclude` | None | Remove matching models and commands, even if included. |
| `compactThreshold` | 25 | Use compact mode when the number of visible models exceeds this value. Zero selects compact mode for any positive count. |
| `response.maxDescriptionChars` | 400 | Truncate metadata descriptions by Unicode character. Generated help stays intact. |
| `limits.defaultRowLimit` | 50 | Supply the row limit when a query omits it. |
| `limits.maxRowLimit` | 1000 | Reject a requested limit above this value. |
| `roles` | Empty | Override these fields by OpenDD role name. Omitted fields inherit the server setting. |
| `roles.<role>.writeProcedures` | `[]` | Role-only procedure grants, [not yet dispatchable](#write-procedures). |

Exposure uses case-sensitive globs over `subgraph:name` in OpenDD spelling.
For example, `sales:*` matches every model and command in `sales`.
Each selector must match at least one object. If a model and a command
share a qualified name, the selector matches both. Use type permissions
for fields. A path such as `default:Articles.title` is invalid.

Exposure only narrows OpenDD permissions. A role's include list cannot
restore something the server excluded. Procedures stay unavailable.
An excluded model disappears from discovery, cards and queries, including
relationships to that model. With model exclusions, compact queries must
follow relationships the catalog can verify. A relationship inside a
nested field or argument without a known source model is refused.

Numeric values must be nonnegative integers. Row limits fit in 32 unsigned
bits. The maximum must be at least 1 for single-row key lookups, and the
effective default must be at most the maximum. Set both if
lowering the maximum below the inherited default. Limits apply to row
queries, array includes and groups. An ungrouped aggregate still uses all
matching rows unless given a limit. Command results have no row limit.

## Write procedures

**Not yet dispatchable.** An absent or empty list keeps MCP read-only,
including for administrators. No current connector can guarantee a safe
preview, an atomic check for changed targets and a receipt committed with
the write. A nonempty list therefore fails startup or reload today. A failed
reload keeps the last valid catalog. Neither tool mode lists or calls writes.

This example shows the declaration for a future eligible connector. Put it
inside `definition`.

```json
{
  "roles": {
    "operator": {
      "writeProcedures": [
        {
          "command": "sales:cancelOrder",
          "touches": ["sales:Orders", "stock:Reservations"],
          "destructive": true
        }
      ]
    }
  }
}
```

- `command` names one procedure using exact, case-sensitive `subgraph:name`
  spelling. Both exposure filters and the role's `CommandPermissions` must
  allow it. GraphQL permission alone never grants MCP access. There is no
  global list, inheritance or glob matching.
- `touches` must list every affected model, including changes through triggers
  and cascades. Use distinct qualified names and include at least one model.
  Declaring a model grants no read access to it.
- `destructive` defaults to `true`. Only a connector that verifies additive
  effects can support `false`. All roles granting the same command must agree
  on this flag and the set of affected models.

Duplicate keys within `McpConfig`, repeated commands within a role, and ambiguous or overlong
`write_<subgraph>__<command>` names are errors. The tool name limit is 128
characters. See [ADR 0030](../adr/0030-selective-mcp-writes.md).

## Validation

Unknown kinds, versions, settings, roles and unmatched selectors stop
startup. A missing setting inherits its default. Explicit nulls are invalid.
The OpenDD schema alone cannot validate MokeQL kinds. See [ADR 0023](../adr/0023-load-mokeql-kinds-alongside-opendd.md).
