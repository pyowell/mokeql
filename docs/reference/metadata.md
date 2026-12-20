# Metadata reference

[Documentation](../README.md) · [OpenDD definitions](../../crates/open-dds/src/lib.rs) · [MokeQL registry](../../crates/mokeql-metadata/src/lib.rs)

## Metadata

The [Notes example](../../crates/engine/tests/mokeql_names/metadata.json)
uses `version`, named `subgraphs` and optional [`flags`](../../crates/open-dds/src/flags.rs).
Each object supplies `kind`, `version` and `definition`. Object versions
are independent of the file version. See [placement by document version](../metadata/mokeql-kinds.md)
for supergraph objects. An invalid initial file stops startup. A rejected
[metadata version](../learn.md#metadata-version) leaves the current one active.

## AuthConfig

A separate [authentication](../learn.md#roles-and-session-variables) file
selects the primary mode under `definition.mode`. Use a fixed `noAuth`
role only in isolation. For shared access see [JWT and webhook identity](../auth.md),
[v4 OAuth configuration](../mcp-oauth.md#enable-protection) and
[role selection](http.md#x-mokeql-role).

## OpenDD objects

The linked Rust definitions give version-specific fields and examples.
These entries describe what each object contributes to the resolved graph.

### DataConnectorLink

Binds a [connector](../learn.md#data-connectors) name to its URL, headers,
schema and capabilities. Check [connection settings](../../crates/open-dds/src/data_connector.rs)
when discovery works but row reads fail.

### ObjectType

Declares named fields and mappings between a [row](../learn.md#models-and-commands)
and its connector representation. See [types](../../crates/open-dds/src/types.rs).

### ScalarType

Names an indivisible value type for [schema](../learn.md#schema) fields
and arguments. See [scalar definitions](../../crates/open-dds/src/types.rs).

### DataConnectorScalarRepresentation

Maps a [connector](../learn.md#data-connectors) scalar to its
[OpenDD representation](../../crates/open-dds/src/types.rs).

### Model

Names a [collection of objects](../learn.md#models-and-commands). Its
[source and GraphQL mappings](../../crates/open-dds/src/models.rs)
determine the collection and query field names.

### Command

Maps typed inputs and a result type to a [function or procedure](../learn.md#models-and-commands).
[Command mappings](../../crates/open-dds/src/commands.rs) can rename arguments.

### Relationship

Names a path from a source type to a target [model or command](../learn.md#models-and-commands).
[Mappings](../../crates/open-dds/src/relationships.rs) define which values connect them.

### BooleanExpressionType

Defines comparable fields or operators for [model](../learn.md#models-and-commands)
filters. See [boolean expressions](../../crates/open-dds/src/boolean_expression.rs).

### ObjectBooleanExpressionType

Describes the older object filter form tied to a [connector](../learn.md#data-connectors).
See [object expressions](../../crates/open-dds/src/types.rs).

### OrderByExpression

Declares how a [model](../learn.md#models-and-commands) can sort by fields
and relationships. See [ordering](../../crates/open-dds/src/order_by_expression.rs).

### AggregateExpression

Defines aggregation functions and operands exposed for a [model](../learn.md#models-and-commands).
See [aggregates](../../crates/open-dds/src/aggregates.rs).

### ModelPermissions

Grants [roles](../learn.md#roles-and-session-variables) select access with
row filters and argument presets. [Filter example](../guides/entitlements-webhook-pilot.md).

### TypePermissions

Controls output fields and input presets by [role](../learn.md#roles-and-session-variables).
See [permission definitions](../../crates/open-dds/src/permissions.rs).

### CommandPermissions

Controls execution and argument presets by [role](../learn.md#roles-and-session-variables).
See [command permissions](../../crates/open-dds/src/permissions.rs).

### GraphqlConfig

Sets [schema](../learn.md#schema) conventions such as root types and
query argument names. See [GraphQL settings](../../crates/open-dds/src/graphql_config.rs).

### LifecyclePluginHook

Configures a plugin at a supported request [stage](../learn.md#end-to-end-latency).
Check [hook definitions](../../crates/open-dds/src/plugins.rs) and the
[effect of a cache hit](../metadata/cache-policy.md#runtime).

### View

Names a [SQL expression](../../crates/open-dds/src/views.rs) in
[metadata](../learn.md#opendd-metadata). This does not mount an HTTP SQL endpoint.

### ViewPermissions

Declares [role](../learn.md#roles-and-session-variables) access for a view.
See [view permissions](../../crates/open-dds/src/permissions.rs).

### SqlSchemaAlias

Maps a [subgraph](../learn.md#opendd-metadata) to a SQL catalog and schema.
See [supergraph alias fields](../../crates/open-dds/src/sql_schema_aliases.rs).

## MokeQL kinds

### McpConfig

Supergraph v1. Narrows [per-role catalogs](../learn.md#per-role-catalog)
and controls discovery mode, row limits and descriptions.
[Defaults and validation](../metadata/mokeql-kinds.md#what-a-role-sees).
Nonempty [procedure grants](../metadata/mokeql-kinds.md#write-procedures) fail validation.

### EntitlementProvider

Supergraph v1. Supplies [entitlements](../learn.md#principals-and-entitlements)
from a file, model or API. See [source schemas, limits and revocation](../metadata/entitlement-provider.md).

### AgentContext

Subgraph v1. Attaches [context and guardrails](../learn.md#context-resources-and-guardrails)
to resolved targets. Only models accept guardrails.
[Target validation](../metadata/agent-context-glossary.md#targets-and-validation).

### Glossary

Subgraph v1. Publishes terms and optional field links as
[context resources](../learn.md#context-resources-and-guardrails).
[Term example](../metadata/agent-context-glossary.md#add-context-to-a-subgraph).

### AgentPrompt

Subgraph v1. Defines a [prompt](../learn.md#prompts-and-skills) by name,
description, arguments, template and role list.
[Template syntax and limits](../metadata/agent-prompts.md#declare-and-render-arguments).

### CachePolicy

Subgraph v1. Opts one model into [result caching](../learn.md#result-cache).
See [TTL and key fields](../metadata/cache-policy.md) and
[runtime eligibility for GraphQL and MCP](../metadata/cache-policy.md#runtime).
