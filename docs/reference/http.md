# HTTP reference

[Documentation](../README.md) · [Routes](../../crates/engine/src/routes.rs) · [Startup options](cli.md#startup-options)

## GraphiQL

`GET /` returns the GraphiQL HTML page. Requests sent from it still use
the configured [authentication](../learn.md#roles-and-session-variables).

## /graphql

`POST /graphql` accepts a JSON object with `query` and optional
`operationName`, `variables` and `extensions`. The [schema](../learn.md#schema)
determines valid operations. Check `errors` even on HTTP 200 and even
when `data` is present. [Try an introspection request](../quick-start.md#graphql).

`GET /graphql` with a WebSocket upgrade uses `graphql-transport-ws`.
Send `connection_init`, wait for `connection_ack` and send `subscribe`
with an operation ID and GraphQL payload. Match `next`, `error` and
`complete` by ID. Reconnect after [permission changes](../metadata-reload.md#when-a-change-takes-effect).

### persistedQuery

`extensions.persistedQuery` accepts `version: 1` and `sha256Hash`, the hex
SHA-256 of the exact query text. For a [persisted query](../learn.md#tier-1-cache-and-persisted-queries),
omit `query` on lookup. On `PersistedQueryNotFound` send both text and hash.
[Registration and reload test](../../crates/engine/tests/metadata_reload.rs).

## /v1/explain

`POST /v1/explain` accepts a GraphQL request. Inspect `explain` for the
plan or `errors` for failure. Restrict access to [connector](../learn.md#data-connectors)
and plan details.

## /v1/rest

`GET /v1/rest/{subgraph}/{model}` returns JSON:API `data`.
Use [schema](../learn.md#schema) names exactly. For example, append
`?page%5Blimit%5D=1` for one row. A route hidden from the role can
return 404. Check `errors` before consuming results.

## /v1/jsonapi

`GET /v1/jsonapi/{subgraph}/{model}` uses the same
[model](../learn.md#models-and-commands) handler as [`/v1/rest`](#v1rest).
Both prefixes support the [schema request](#__schema).

### __schema

`GET /v1/jsonapi/__schema` or `GET /v1/rest/__schema` returns the
role's [OpenAPI schema](../learn.md#schema). Look under `paths` for
`/v1/rest` URLs. A missing role catalog or schema generation failure
can produce an empty document. [Router](../../crates/engine/src/routes/jsonapi.rs).

## /mcp

`POST /mcp` accepts one JSON-RPC message over [Streamable HTTP](../learn.md#transports).
Send `Content-Type: application/json` and accept both `application/json`
and `text/event-stream`. GET and DELETE return 405. See the
[Origin check](cli.md#--cors-allow-origin), [method envelopes](mcp.md#protocol-versions) and
[OAuth challenges](../mcp-oauth.md#check-access-and-challenges).

### /.well-known/oauth-protected-resource

`GET /.well-known/oauth-protected-resource{resource-path}` returns the
configured [HTTP MCP](../learn.md#transports) resource metadata when
OAuth is enabled. Include the public prefix, as in the
[proxy check](../mcp-oauth.md#check-discovery-through-the-proxy).

## /health

`GET /health` returns 200 below the [connection bound](../learn.md#admission-control)
and an empty 503 at the bound. A successful probe says nothing about
connector availability. Keep this unauthenticated route private.

## /metrics

`GET /metrics` returns Prometheus text, including [capacity](../learn.md#admission-control)
and [reload counters](../metadata-reload.md#when-a-change-takes-effect).
It has no engine authentication. Restrict access even with role labels off.

## /metadata

`GET /metadata` returns the file selected by [`--introspection-metadata`](cli.md#--introspection-metadata)
without authentication. It does not track the active [metadata version](../learn.md#metadata-version).
Without the file the route is absent.

## /metadata-hash

`GET /metadata-hash` returns a base64-encoded hash of the same optional
file without authentication. For [release approval](../learn.md#release-review-and-preview)
use the [review digest](cli.md#diff) instead.

## `/*path`

The [router](../../crates/engine/src/routes.rs) sends any HTTP method on
an otherwise unmatched non-root path to the [pre-route handler](../../crates/plugins/pre-route-plugin/src/execute.rs).
More specific paths take precedence even when they reject the method.

The first [hook](metadata.md#lifecyclepluginhook) whose `matchPath` regex
matches the path and whose `matchMethods` includes the incoming method
handles the request. Supported incoming methods are GET, POST, PUT,
DELETE and PATCH. The hook calls its configured URL with GET or POST
at this [stage](../learn.md#end-to-end-latency).

| Outcome | HTTP response |
| --- | --- |
| No hooks configured, or no match for a supported method | 404 with an empty body |
| Unsupported incoming method with hooks configured | 400 |
| Hook returns 200 | 200 with the hook body and configured response headers |
| Hook returns 400 or 500 with valid JSON | Same status with the JSON under `error` |
| Hook returns any other status | 500 |
| Request construction, transport or response decoding fails | 400 |

## Request and response headers

### x-mokeql-role

Request an allowed [role](../learn.md#roles-and-session-variables).
Omit for the default. See [JWT claims](../self-hosting.md#configure-authentication).

### x-mokeql-auth-mode

Select an alternative [authentication](../learn.md#roles-and-session-variables)
mode by identifier. Missing and unknown identifiers select the primary mode.
[Configure the header name](cli.md#--auth-mode-header).

### Server-Timing

Reports [stage durations](../learn.md#end-to-end-latency) in milliseconds.
`admission_wait` records queue time. `total` ends before the response body write.

### x-mokeql-overload-reason

On HTTP 503 with `Retry-After: 1`, this header identifies the
[capacity limit](../learn.md#admission-control).

| Value | Meaning |
| --- | --- |
| `connection_bound` | The node reached its connection limit. A new connection past the limit gets one response and closes. |
| `queue_full` | All waiting slots are taken. |
| `wait_timeout` | The request exceeded the admission wait limit. |

[Diagnose the rejection](../self-hosting.md#distinguish-a-full-node-from-a-busy-one).

### x-mokeql-cache

Covered [result cache](../learn.md#result-cache) reads report `hit`, `miss`
or `bypass;reason=…`. Replies include `Age` in seconds and
`Cache-Control: private, max-age=N`. A [bypass](../metadata/cache-policy.md#runtime)
sets max-age to zero.
