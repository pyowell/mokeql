# 11 New metadata kinds

Part of [MokeQL spec v0.8](README.md).

## New metadata kinds

> **Paul's decisions (Dec 5, 2026):** context metadata covers business rules, the glossary, guardrails, outside docs, and relationships and column definitions; it does **not** cover example queries ([#40](https://github.com/pyowell/mokeql/issues/40)), so AgentContext has no `examples` and model cards carry none. MokeQL metadata may diverge from stock Hasura v3 metadata ([#41](https://github.com/pyowell/mokeql/issues/41), [ADR 0010](../adr/0010-metadata-may-diverge-from-stock-v3.md)). How outside docs are referenced is not designed yet.

Four additive kinds. Existing kinds stay as they are. Each targets objects by name, and resolution fails if a target is missing, the same way Relationships are checked today.

| Kind | Level | Attaches to | Purpose |
|---|---|---|---|
| McpConfig | Supergraph | Whole server | Name, instructions, transports, tool mode, exposure, limits, per-role write allowlists |
| AgentContext | Subgraph | Model, Command, ObjectType, Relationship | Business meaning and rules, when to use, field (column) definitions, synonyms, relationships, guardrails, outside docs; no example queries |
| Glossary | Subgraph | Terms linked to models and fields | Shared business vocabulary |
| AgentPrompt | Subgraph | Server prompts, role-filtered | Reusable MCP prompts |

[ADR 0031](../adr/0031-mandatory-entitlement-stage.md#proposed-metadata) proposes an optional supergraph `EntitlementProvider` kind for all auth paths in Phase 6, with one source, principal key, session mappings, TTL, size limits and timeout validated at startup and reload.

```yaml
kind: McpConfig            # MokeQL kind, supergraph level
version: v1
definition:
  serverName: acme-data
  instructions: |
    You are querying Acme's order data. Prefer aggregate tools
    over pulling raw rows. All amounts are USD cents.
  transports:
    http: { path: /mcp }      # streamable HTTP
    stdio: { enabled: true }
  toolMode: auto              # auto | compact | perModel
  compactThreshold: 25        # auto: compact above this many models
  exposure:
    include: ["*"]            # models/commands, glob by subgraph:name
    exclude: ["internal:*"]
  limits:
    defaultRowLimit: 50
    maxRowLimit: 1000
  roles:
    operator:
      writeProcedures: []     # Phase 6 only, omitted also means read-only
  response:
    structuredOnly: true      # no duplicate text block
    maxDescriptionChars: 400  # fewer tokens per tools/list
  cache:
    results: off              # opt-in per model with ttl
```

### Phase 6 write allowlist

Extend [McpConfig](../metadata/mokeql-kinds.md) only under
`definition.roles.<role>.writeProcedures`. Each entry names one exact
qualified procedure Command in `command`, a boolean `destructive` (defaults
true) and a nonempty `touches` array of qualified models including indirect
effects. No inheritance, wildcards or global allow. Exposure and OpenDD
permissions can only narrow the list. Startup and reload reject unknown
roles, Commands or models, functions, duplicates, conflicting effects,
unsafe connector capabilities and grants outside permissions. Keep the last
valid catalog on reload failure. See the [example and validation rules](../adr/0030-selective-mcp-writes.md#what-a-role-can-call).

### Context, glossary and prompt examples

```yaml
kind: AgentContext           # MokeQL kind, subgraph level
version: v1
definition:
  target:
    model: Orders             # or command: / type: / relationship:
  summary: One row per customer checkout, including cancelled ones.
  whenToUse: Revenue, order counts, fulfilment status questions.
  whenNotToUse: Product catalogue questions; use Products.
  fields:
    status:
      meaning: "placed -> paid -> shipped -> delivered; cancelled is terminal"
      synonyms: [state, order state]
    total_cents:
      meaning: Gross order value in USD cents, tax included.
      unit: USD_cents
  # no examples: example queries are not part of context (Paul, Dec 5, 2026)
  guardrails:
    maxRows: 200
    requiredFilters: [created_at]   # agent must bound by date
    # PII: hide columns with TypePermissions, not runtime masking
```

```yaml
kind: Glossary
version: v1
definition:
  name: commerce
  terms:
    - term: GMV
      definition: Sum of total_cents for non-cancelled orders.
      relatesTo: [{ model: Orders, field: total_cents }]
    - term: Active customer
      definition: Customer with an order in the last 90 days.
```

```yaml
kind: AgentPrompt
version: v1
definition:
  name: weekly_revenue_report
  description: Summarise revenue for a week and flag anomalies.
  arguments:
    - name: week_start
      type: Date
      required: true
  template: |
    Using aggregate_orders, report GMV for the week starting
    {{week_start}} by day, compare to the prior week, and list
    any day more than 20% below the prior-week average.
  permissions:
    roles: [analyst, admin]
```

### How to add kinds without fighting upstream

**A: sidecar loader (recommended for MVP)**

- Split MokeQL kinds out of the metadata JSON before `open_dds` parses it
- Parse and resolve them in `crates/mokeql-metadata` against the resolved Metadata
- Zero edits to `open-dds` or `metadata-resolve`

**B: new variants in open-dds**

- Add variants to `OpenDdSubgraphObject` / `OpenDdSupergraphObject`
- Schema, docs and LSP tooling get them for free
- Every upstream change to those enums risks a merge conflict

Unverified: whether the engine rejects unknown `kind` values today. If it does, option A also keeps a stock Hasura engine from erroring on a MokeQL metadata file, which is worth testing first.

Since Paul decided MokeQL metadata may diverge from stock v3 (Dec 5, 2026, [ADR 0010](../adr/0010-metadata-may-diverge-from-stock-v3.md)), keeping a stock engine loading MokeQL metadata is no longer a reason for option A; the choice between A and B now rests on upstream merge cost and tooling. The research ticket on unknown kinds ([#31](https://github.com/pyowell/mokeql/issues/31)) still informs it.
