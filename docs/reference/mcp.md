# MCP reference

[Documentation](../README.md) · [HTTP route](http.md#mcp) · [Child process](cli.md#mcp-stdio) · [Dispatcher](../../crates/mcp/src/handle.rs)

## Protocol versions

Signatures below show JSON-RPC methods with their `params` members.
Send `jsonrpc` equal to `2.0` and a request `id`. Notifications omit
the ID and receive no JSON-RPC reply. Check `error` before using `result`.

For the modern [transport](../learn.md#transports), include
`io.modelcontextprotocol/protocolVersion` and
`io.modelcontextprotocol/clientCapabilities` in `params._meta` on each
request. Over HTTP, match `MCP-Protocol-Version` and `Mcp-Method` to
the version and method. Mirror the tool or prompt name in `Mcp-Name`
for calls and prompt retrieval. Mirror the URI for resource reads.
[Complete HTTP exchange](../self-hosting.md#discover-tools-call-one-and-read-a-model-card).

List methods return one page. Omit `cursor`. A supplied cursor yields
`-32602`. An unavailable method yields `-32601`. Rediscover after a
role or [metadata version](../learn.md#metadata-version) change.

### server/discover

`server/discover({})` returns supported versions and capabilities for
the modern [protocol era](../learn.md#transports), 2026-07-28.

### initialize

`initialize({protocolVersion, capabilities, clientInfo})` returns the
negotiated version and capabilities for the 2025-11-25
[protocol era](../learn.md#transports). See the [legacy session](../../crates/engine/tests/mcp_stdio.rs).

### notifications/initialized

`notifications/initialized` acknowledges the legacy
[handshake](../learn.md#transports). Send without an ID.

### ping

`ping({})` returns an empty object on the [legacy transport](../learn.md#transports).

## Methods

### tools/list

`tools/list({})` returns `tools` with names, descriptions and input schemas
from the [per-role catalog](../learn.md#per-role-catalog). Treat the returned
schema as the signature for each generated tool.

### tools/call

`tools/call({name, arguments})` invokes one visible [tool](../learn.md#tools).
Unknown and hidden names yield `-32602`. Check `result.isError` for
argument and execution failures. Read error text in `content` and successful
data in `structuredContent`. [Example](../self-hosting.md#discover-tools-call-one-and-read-a-model-card).

### resources/list

`resources/list({})` returns the visible [resource](../learn.md#context-resources-and-guardrails)
descriptors in `resources`. Use their exact URIs.

### resources/templates/list

`resources/templates/list({})` returns `resourceTemplates` for
parameterized [context resources](../learn.md#context-resources-and-guardrails).

### resources/read

`resources/read({uri})` returns `contents`. Read the first item's `text`
for a [model card](../learn.md#context-resources-and-guardrails).
Unknown and hidden resource URIs yield `-32602`.

### prompts/list

`prompts/list({})` returns `prompts` with declared arguments when the role
has [prompts](../learn.md#prompts-and-skills).

### prompts/get

`prompts/get({name, arguments})` returns rendered [prompt](../learn.md#prompts-and-skills)
messages. Send values as strings. Unknown names or invalid
[arguments](../metadata/agent-prompts.md#declare-and-render-arguments) yield `-32602`.

### skills/list

`skills/list({})` returns manifests when the role has visible
[skills](../learn.md#prompts-and-skills). Check the advertised extension first.

### skills/get

`skills/get({uri})` returns one [skill](../learn.md#prompts-and-skills)
manifest. Unknown URIs yield `-32602`. Read the file with [resources/read](#resourcesread).

## Per-model tools

These signatures describe families. Supply only advertised arguments.
All use [tools/call](#toolscall) and its error contract.
See the [argument tables](../../crates/mcp/src/tools.rs).

### `query_<model>`

`query_<model>({fields, where, order_by, limit, offset, include, args, …})`
returns `rows`. Select fields by their metadata names. Use `args` for
model inputs, `include` for related rows and advertised
[flat arguments](../learn.md#tools) for equality. [Limits](../metadata/mokeql-kinds.md#what-a-role-sees)
apply even when `limit` is absent.

### `get_<model>_by_<key>`

`get_<model>_by_<key>({key fields, fields, include, …})` returns a single
`row` or null. Supply every advertised key component. See the
[Albums lookup](../self-hosting.md#discover-tools-call-one-and-read-a-model-card)
in [per-model mode](../learn.md#per-model-mode).

### `aggregate_<model>`

`aggregate_<model>({aggregates, where, group_by, limit, offset, …})`
returns `aggregates` or `groups`. Each aggregate names a function and,
when needed, a field. Grouping depends on [connector](../learn.md#data-connectors)
support. [Grouped and ungrouped calls](../../crates/engine/tests/mcp_aggregate_call.rs).

### Function tools

`<function tool>({named inputs, fields, …})` returns `result` for an
allowed [command](../learn.md#models-and-commands). Use the listed name
and arguments. [Function examples](../../crates/engine/tests/mcp_command_tools.rs).

## Compact tools

### list_models

`list_models({})` returns summaries of visible models and functions in
[compact mode](../learn.md#compact-mode). It accepts no model selector.

### describe_model

`describe_model({model})` returns the [model card](../learn.md#context-resources-and-guardrails).
Use the exact model name. A hidden or unknown model fails the call.

### query

`query({request})` takes a v1 OpenDD query request with a `queries` map.
Results follow its aliases. [Guardrails](../learn.md#context-resources-and-guardrails)
apply inside nested selections. Commands are rejected.
[Complete nested request](../../crates/engine/tests/mcp_compact.rs).

### call_command

`call_command({command, arguments, fields})` runs a permitted
[function](../learn.md#models-and-commands) and returns `result`.
Use the command name from [list_models](#list_models). Omit field selection
for scalar output. Only roles with callable functions see this tool.

## Resource URIs

### mokeql://schema

Lists visible [models](../learn.md#models-and-commands), fields and relationships.

### mokeql://model/{name}

Returns one [model card](../learn.md#context-resources-and-guardrails)
with field descriptions, arguments and relationships.

### mokeql://context/{model}

Returns visible [context metadata](../learn.md#context-resources-and-guardrails)
for a model with published context.

### mokeql://glossary/{name}

Returns a visible [glossary](../learn.md#context-resources-and-guardrails)
resource. See [binding rules](../metadata/agent-context-glossary.md#targets-and-validation).

### skill://{name}/SKILL.md

Returns a [skill file](../learn.md#prompts-and-skills) with optional
arguments omitted. [File format](../metadata/agent-prompts.md#read-a-skill).

## Single-node HTTP extensions

These entries require a trusted owner host. They are absent from the stock
binary and stdio. See [eligibility and errors](../adr/0029/as-built/298-http-working-set-pages.md).

### create_working_set

`create_working_set({tool, arguments, pageSize})` saves one permitted
model read as a [working set](../learn.md#working-sets). Page size is optional.
Read `structuredContent.uri`. Invalid nested queries fail.

### mokeql://working-set/{handle}

Pass the returned URI to [resources/read](#resourcesread). Follow `nextUri`
until null. [Working set](../learn.md#working-sets) pages are private to the
owner and absent from lists.

### drop_working_set

`drop_working_set({uri})` takes the original [working set](../learn.md#working-sets)
URI and returns `structuredContent.dropped` on success.
[Isolation and error tests](../../crates/engine/tests/mcp_working_sets.rs).
