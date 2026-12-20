# Learn MokeQL

An app needs a list of notes. An editor needs articles too. A third client
asks for the same data through MCP. How do you keep a change in access
from reaching one client and missing another?

Follow the [Notes example](../crates/engine/tests/mokeql_names/metadata.json)
through MokeQL. You can inspect what each client sees in the
[quick starts](quick-start.md).

## OpenDD metadata

A table name alone cannot tell a client which operations belong in an API.
OpenDD metadata describes the operations and the data they use. A
**subgraph** groups named objects. Here the subgraph is `default`.
A **supergraph** holds settings that span subgraphs. A **MokeQL kind**
adds settings alongside [OpenDD objects](reference/metadata.md).

### Metadata converter

An existing deployment may use different names for the same settings.
The metadata converter ([`migrate`](reference/cli.md#migrate)) reports
what it can rewrite and what needs review. Convert the files once and
update their producers together. The running engine expects MokeQL names.

## Data connectors

How can the server describe a collection before a database accepts
connections? A [`DataConnectorLink`](reference/metadata.md#dataconnectorlink)
records the connector schema, capabilities and address. The engine builds
from that description. At request time it sends operations to a data
connector using the Native Data Connector protocol (NDC).

The example points at an unused port. Listing names succeeds. Reading
rows needs a live connector that agrees with the description.

## Models and commands

Two lists backed by the same collection can have different audiences.
A [`Model`](reference/metadata.md#model) gives a collection a name, a row
type and operations. Notes and Articles both read the `rows` collection.
The connector name alone cannot distinguish the two lists. Compare the
`source` and `graphql` values in the [Notes definition](../crates/engine/tests/mokeql_names/metadata.json).

```json
{
  "dataConnectorName": "db",
  "collection": "rows",
  "argumentMapping": {}
}
```

```json
{
  "selectMany": { "queryRootField": "notes" },
  "selectUniques": []
}
```

Articles uses the same source but names its query field `articles`.

A [`Relationship`](reference/metadata.md#relationship) lets a selection
follow a mapping, such as an album's artist ID to its artist.

For an operation with a specific argument list and result type, a
[`Command`](reference/metadata.md#command) maps to a connector function
or procedure. These distinctions determine which operations a client
can discover.

## Roles and session variables

A caller who can read Notes may still have no access to Articles.
Authentication supplies an identity. A **role** selects a set of
permissions. **Session variables** supply request values to those rules.
For example, a filter can compare an owner field with `x-mokeql-user-id`.

Giving both lists distinct names still leaves an access problem. Who can
ask for Articles? Its [`ModelPermissions`](reference/metadata.md#modelpermissions)
definition grants selection only to `editor`.

```json
{
  "modelName": "Articles",
  "permissions": [
    { "role": "editor", "select": { "filter": null } }
  ]
}
```

The corresponding Notes definition grants selection to both `user` and
`editor`. The null filter adds no row restriction for the listed role.
[`TypePermissions`](reference/metadata.md#typepermissions) controls the
fields each role can read. Check both when a field disappears.

## Principals and entitlements

Two users with the same role can belong to different projects. A
**principal** identifies one caller by verified issuer and subject.
An **entitlement** is a fact such as membership in project 7.

An [entitlement provider](reference/metadata.md#entitlementprovider)
maps those facts to session variables. When configured, resolution is
mandatory. A known user with an empty membership can pass a filter that
returns zero rows. A missing principal cannot pass resolution. This is
why a fixed local role cannot test a protected identity.

## Schema

An editor's query fails validation for `user` even though both lists
read the same collection.

```graphql
{ articles { id } }
```

How can a client discover which names it can use? A **schema** describes
the available operations and their types. Ask [`/graphql`](reference/http.md#graphql)
for the query fields before requesting rows.

```graphql
{ __schema { queryType { fields { name } } } }
```

The [same query](../crates/engine/tests/mokeql_names.rs) returns `notes`
for `user` and both `articles` and `notes` for `editor`.
The [JSON:API schema](reference/http.md#__schema) names the corresponding
collection by subgraph and model. A missing operation and an operation
that returns no rows tell you different things.

## Tools

An MCP client needs a callable operation with named inputs. A **tool**
pairs a name with an input schema. The Notes model yields
[`query_notes`](reference/mcp.md#query_model). A **compiled tool** uses
the same field and limit tables to describe inputs and decode calls.

A **flat argument** lets a caller filter by equality without building a
filter tree. For example, when the Albums tool advertises `artist_id`,
passing 1 selects that artist's albums. Read the advertised schema first.

## Per-role catalog

How much should a client load before its first call? The **MCP catalog**
groups the **per-role catalogs**. Each holds the tools, readable resources
and prompts visible to one role. [`tools/list`](reference/mcp.md#toolslist)
returns that role's tool descriptions. Keep discovery results private to
the caller.

For example, copying an editor's [`tools/call`](reference/mcp.md#toolscall)
parameters into a session for `user` fails with `-32602`.

```json
{"name":"query_articles","arguments":{}}
```

Discovery for `user` lists only [`query_notes`](reference/mcp.md#query_model).
These [call parameters](../crates/engine/tests/mcp_stdio.rs) select the
visible field. Fetching the row still needs a live connector.

```json
{"name":"query_notes","arguments":{"fields":["id"]}}
```

### Per-model mode

For a small catalog, a client can pick a [query](reference/mcp.md#query_model)
or [key lookup](reference/mcp.md#get_model_by_key) directly. A permitted
function can have its own tool too. MCP is read-only. Selective writes
are [designed but unimplemented](adr/0030-selective-mcp-writes.md).

### Compact mode

A long list can crowd out the question a client needs to answer.
Compact mode lets it [list models](reference/mcp.md#list_models),
[inspect one](reference/mcp.md#describe_model) and
[query it](reference/mcp.md#query). The [discovery settings](reference/metadata.md#mcpconfig)
apply per role. A missing per-model tool can therefore mean a change
of mode. [Check which case applies](guides/missing-tool.md).

## Context resources and guardrails

A field name rarely explains a business rule. **Context metadata** adds
definitions, relationships and rules. A **context resource** makes that
text readable on demand. Start with the [schema overview](reference/mcp.md#mokeqlschema)
and follow a [model card](reference/mcp.md#mokeqlmodelname).

Prose can ask for a filter. A **guardrail** enforces it. For example,
[`AgentContext`](reference/metadata.md#agentcontext) can require an artist
filter on Albums. A guardrail only narrows a role's access.

## Prompts and skills

When a client needs reusable instructions, an
[`AgentPrompt`](reference/metadata.md#agentprompt) renders text from
declared arguments. A weekly report can require a week. A template
that needs no input can also supply a [skill file](reference/mcp.md#skillnameskillmd).
The client decides how to use the text.

## Transports

A shared service needs to authenticate each caller. A trusted local editor
can launch a child process with one fixed role. Choose
[Streamable HTTP](reference/http.md#mcp) for the first case and
[stdio](reference/cli.md#mcp-stdio) for the second.

**Dual-era** means the same HTTP endpoint recognizes the
[discovery handshake](reference/mcp.md#serverdiscover) and the older
[initialization handshake](reference/mcp.md#initialize). Each request
carries enough information to choose the protocol era.

### Working sets

Rows can change between page requests. A working set freezes one authorized
result in order so its creator can read private pages. Working sets require
a single-node HTTP deployment with a trusted owner. They are disabled in
the stock binary and unavailable over stdio.

<details>
<summary>Why a saved page needs more than a role</summary>

Two callers can share a role. The [owner node](adr/0029/as-built/298-http-working-set-pages.md)
checks the creator's identity and can revoke access to the saved pages.

</details>

## Metadata version

Changing a file while requests run raises a question. Which permissions
apply? A **metadata version** is one validated publication in one process.
The schema and catalogs change together. A failed [reload](metadata-reload.md)
leaves the previous version serving. An open WebSocket can retain old
permissions until it closes.

## Release review and preview

A valid change can still widen access. [Release review](reference/cli.md#release)
compares a base with a candidate. Validation tests the expected permissions
before publication.
A [private preview](reference/cli.md#preview) lets an authorized operator
test a read as another user. An operator grant limits who can ask.
The read also has to fit the operator's own access.

## Audit records

Did a caller reach the engine, receive grants or attempt a preview?
The [HTTP log](audit.md#http-audit-log), [access journal](access-audit.md)
and [preview journal](preview-journal.md) answer different questions.
A grant decision alone cannot prove that a caller received a row.

## End-to-end latency

A fast plan can still leave the client waiting. **End-to-end latency**
runs from the first request byte sent to the last response byte received
by the client. A **stage** accounts for one part of that interval.
[`Server-Timing`](reference/http.md#server-timing) helps locate expensive
stages. **Engine overhead** excludes connector and database time.

### Admission control

An idle connection uses a slot even when it sends no work. Admission
control separately bounds active requests and waiting work. A full queue
can reject a read while the [health probe](reference/http.md#health)
still succeeds. The [overload reason](reference/http.md#x-mokeql-overload-reason)
distinguishes the limits.

### Tier 1 cache and persisted queries

Repeated parsing costs time even when the rows change. A tier 1 cache
reuses work determined by request inputs. A [persisted query](reference/http.md#persistedquery)
lets a client send a hash after the server learns the text. The
persisted-query store holds that text. The rows can still change.

### Request coalescing

Two identical connector reads can arrive before either completes.
A **flight** is one in-progress call. A **joined request** waits for
its result. [Request coalescing](reference/cli.md#--coalesce) saves
the second call only while the first is running.

### Result cache

Reusing rows after a call finishes requires a freshness decision.
The result cache is opt-in per model through
[`CachePolicy`](reference/metadata.md#cachepolicy). A read that spans
several models needs coverage for all of them. Role and session variables
separate results. Allow for external changes until expiry. Use the
[global kill switch](reference/cli.md#--cache) to bypass reuse across models.
