# MCP 2026-07-28: stateless Streamable HTTP, Protected Resource Metadata, and rmcp as the conformance client

Date: 2026-12-06. Part of [#29](https://github.com/pyowell/mokeql/issues/29).

## Answer in short

Revision 2026-07-28 exists and is the current one: the site's `/specification/latest` redirects to it, and the spec repo marks it "(latest)" ([docs.json][docs-latest]). It is a big break from 2025-11-25. **There is no `initialize` handshake any more**, no `ping`, no `Mcp-Session-Id`, no GET stream and no `Last-Event-ID` ([changelog][chg]). Every request carries its protocol version and client capabilities in `params._meta`. Servers MUST implement a new `server/discover` method.

1. **Methods.** A server MUST implement `server/discover`. With the `tools` capability it MUST answer `tools/list` and `tools/call`. With `resources` it answers `resources/list` and `resources/read`, plus `resources/templates/list` if it has templates. With `prompts` it answers `prompts/list` and `prompts/get`. `subscriptions/listen` replaces list-changed pushes and `resources/subscribe`. A read-only server can declare `listChanged: false` and leave out `subscribe`, completions, logging, MRTR (`input_required`), tasks and progress. The only client notification is `notifications/cancelled`, and it is used on stdio only.
2. **Version negotiation.** There is no negotiation step. Each request names its version in `_meta["io.modelcontextprotocol/protocolVersion"]`, and on HTTP also in `MCP-Protocol-Version`. The two MUST match (else `400` with `-32020`). An unsupported version gets `400` with `-32022` and `data.supported` / `data.requested`. If the `_meta` fields are missing, the reply is `400` with `-32602`.
3. **Headers.** On every POST the client MUST send `Accept: application/json, text/event-stream`, `MCP-Protocol-Version`, and `Mcp-Method`. It also sends `Mcp-Name` for `tools/call`, `resources/read` and `prompts/get`. The server MUST check that these headers match the body. A request is answered with `Content-Type: application/json` or `text/event-stream`, and a notification with `202`. GET and DELETE SHOULD get `405`. The server MUST validate `Origin` and answer `403` if it is present and invalid. `Mcp-Session-Id` is ignored and never sent.
4. **Tool results.** If a tool declares `outputSchema`, its `structuredContent` MUST conform. A text block that copies `structuredContent` is a **SHOULD**, not a MUST. So structuredContent-only is allowed, but `content` itself is a required field: send `"content": []`. `_meta` keys whose second label is `modelcontextprotocol` or `mcp` are reserved.
5. **Errors.** Use the JSON-RPC codes `-32700`, `-32600`, `-32601`, `-32602` and `-32603`, plus the MCP codes `-32020` (HeaderMismatch), `-32021` (MissingRequiredClientCapability) and `-32022` (UnsupportedProtocolVersion). A missing resource is now `-32602`, and `-32002` is retired. Bad tool arguments go in a tool result with `isError: true`, not in a protocol error. An unknown method gets `404` with `-32601`.
6. **Stateless.** Stateless is now the only mode. A server never mints a session id and handles each POST on its own. Server-to-client requests become MRTR results. Pushes need a `subscriptions/listen` stream. Resumability is gone.
7. **SSE.** The server may always answer `application/json`. SSE is needed only to send notifications (progress, log) before the final response, and for `subscriptions/listen`. There is no GET stream.
8. **Protected Resource Metadata.** MCP servers MUST implement RFC 9728, and the document MUST list at least one `authorization_servers` entry. `resource` must equal the resource identifier that the well-known URL was built from. For `https://host/mcp`, the metadata lives at `/.well-known/oauth-protected-resource/mcp`. A `401` carries `WWW-Authenticate: Bearer resource_metadata="..."`, and insufficient scope gets `403 error="insufficient_scope"`. Servers MUST check that each token was issued for them (audience) and MUST NOT pass tokens through.
9. **rmcp.** rmcp 3.0.0 (2026-07-28) and later speak 2026-07-28. From 3.5.0, `LATEST` is 2026-07-28. Use **3.12.1** (2026-12-02, MSRV 1.88, so fine on 1.94.1). Its features are `client` + `transport-streamable-http-client-reqwest`, and it runs with `ClientLifecycleMode::Discover`. In modern mode it never sends a session id and accepts JSON replies.
10. **Dependencies.** `client` alone pulls neither crate. schemars 1 comes only from rmcp's default `server` feature, so set `default-features = false`. reqwest 0.13 comes from the `*-reqwest` transport feature. As a `[dev-dependencies]` entry under resolver 2, neither crate reaches the engine binary. They do grow `Cargo.lock`, and `cargo xtask pr` compiles reqwest 0.13 in `check`, `clippy --all-targets` and nextest.

**Biggest consequence:** ADR 0007 and spec 10 plan prebuilt `initialize` bytes, and `initialize` no longer exists in 2026-07-28. The prebuilt idea still works for `server/discover` and the list methods. But every request must now parse and validate `_meta` and the mirrored headers before the prebuilt bytes go out. See [Consequences for MokeQL](#consequences-for-mokeql).

---

## 1. Methods and capabilities

The server's capabilities are no longer returned by `initialize`. They come back in `DiscoverResult.capabilities` ([discover][disc], [schema][schema-disc]). "All implementations **MUST** support the base protocol, versioning, and the message patterns", and other components "**MAY** be implemented" ([basic][base-req]). Servers "**MUST NOT** initiate JSON-RPC requests" ([patterns][pat]).

| Method / message | Direction | Rule in 2026-07-28 | Read-only MokeQL |
|---|---|---|---|
| `server/discover` | C→S | **MUST** implement ([discover][disc], [versioning][ver-neg]). Returns `supportedVersions`, `capabilities`, optional `instructions`, `ttlMs`, `cacheScope`, and SHOULD carry `_meta.serverInfo` | Implement |
| `tools/list` | C→S | **MUST** if the `tools` capability is declared. Paginated and cacheable. The set "**MUST NOT** vary per-connection" but "**MAY** vary by the authorization presented on the request" ([tools][tools-cap]). Deterministic order SHOULD | Implement, filtered per role |
| `tools/call` | C→S | Part of the tools feature ([tools][tools-msgs]). MAY return `InputRequiredResult` (MRTR) ([tools][tools-mrtr]) | Implement. Never return `input_required` |
| `resources/list` | C→S | **MUST** if the `resources` capability is declared ([resources][res-cap]). Paginated and cacheable | Implement |
| `resources/read` | C→S | Part of resources. Cacheable. MAY return several contents ([resources][res-msgs]) | Implement |
| `resources/templates/list` | C→S | Defined for parameterised resources. Paginated and cacheable. The spec states no MUST ([resources][res-msgs]) | Implement (`mokeql://model/{name}` and the others) |
| `prompts/list`, `prompts/get` | C→S | `prompts/list` **MUST** if the `prompts` capability is declared ([prompts][prompts-cap]) | Implement if `AgentPrompt` metadata exists. Otherwise leave out the capability |
| `subscriptions/listen` | C→S | Replaces the GET stream and `resources/subscribe`/`unsubscribe`. The server **MUST** acknowledge first and **MUST NOT** send unrequested types ([subscriptions][subs]) | See below |
| `completion/complete` | C→S | Only with the `completions` capability ([schema][schema-unions]) | Leave out |
| `notifications/cancelled` | C→S | The only client notification ([schema][schema-unions]). On stdio the client **MUST** send it. On Streamable HTTP, closing the stream is the cancel and "no `notifications/cancelled` message is expected" ([cancellation][canc], [transport][st-send]). Servers **MAY** ignore unknown or finished ids | Accept and ignore on HTTP (`202`). Honour on stdio |
| `notifications/progress` | S→C | **MAY** be sent if the request has `_meta.progressToken`, and only on that request's stream ([progress][prog]) | Only for streaming tools |
| `notifications/message` | S→C | Logging is deprecated. The server "**MUST NOT** emit `notifications/message` for a request that does not include" `io.modelcontextprotocol/logLevel` ([logging][log]) | Leave out |
| `notifications/{tools,prompts,resources}/list_changed`, `notifications/resources/updated` | S→C | Only on a `subscriptions/listen` stream that asked for them. Each SHOULD be sent if `listChanged` is declared ([tools][tools-lc]) | Leave out at first (`listChanged: false`) |
| `initialize`, `notifications/initialized`, `ping`, `logging/setLevel`, `resources/subscribe`, `resources/unsubscribe`, `notifications/roots/list_changed` | — | **Removed** in 2026-07-28 ([changelog][chg] items 2, 4 and 5). Only a dual-era server answers them | See section 2 and Open questions |

**Capability flags.** `tools.listChanged`, `prompts.listChanged`, `resources.listChanged` and `resources.subscribe` are all optional ([schema][schema-disc]). "Servers that support neither `listChanged` nor `subscribe` may omit both fields" ([resources][res-cap]). `extensions` is new ([changelog][chg] minor 1).

**Pagination.** The cursor is opaque, the server picks the page size, and a missing `nextCursor` means the end. An invalid cursor **SHOULD** give `-32602` ([pagination][pag]). A server may return everything on one page.

**Caching (new and required).** Results of `server/discover`, `tools/list`, `prompts/list`, `resources/list`, `resources/templates/list` and `resources/read` **MUST** carry `ttlMs` (≥ 0) and `cacheScope` (`"public"` or `"private"`) ([caching][cache], [schema][schema-cache]). `"public"` means any gateway may share the cached result "to any user". Lists that vary per user need `"private"`. Every page of one list **MUST** use the same `cacheScope`.

**`resultType`.** Every result **MUST** include `resultType` (`"complete"` for normal results) ([basic][base-result], [schema][schema-result]).

**`subscriptions/listen` for a server with nothing to push.** The spec does not say whether a server that declares no `listChanged` and no `subscribe` must implement the method. The acknowledgment "reflects the subset the server agreed to honor. Notification types the server does not support are omitted" ([subscriptions][subs]). A server that ends a subscription "**SHOULD** respond to the original `subscriptions/listen` request with a completion result before closing the stream" ([subscriptions][subs-close]). So a minimal, conformant answer is an SSE response with three events: an acknowledgment with an empty `notifications` object, the graceful completion result, and then the close. The other option is `404` with `-32601`, which is safer only if no client calls the method blindly. This is listed under Open questions.

## 2. Protocol-version negotiation

**2026-07-28 removed initialization.** "There is no negotiation handshake. Every request carries its protocol version, and the server accepts or rejects each request independently" ([versioning][ver-neg]).

- **Per-request fields.** `io.modelcontextprotocol/protocolVersion` (string) and `io.modelcontextprotocol/clientCapabilities` (object) are **required** in every request's `params._meta`. `clientInfo` is optional and SHOULD be sent, and `logLevel` is optional ([basic][base-perreq], [schema][schema-meta]). "A request missing any required field is malformed; the server **MUST** reject it with JSON-RPC error code `-32602` (Invalid params). On HTTP, the response status **MUST** be `400 Bad Request`."
- **Unsupported version.** The server "**MUST** respond with an `UnsupportedProtocolVersionError` listing the versions it does support": code `-32022`, `data: { supported: [...], requested: "..." }`, and HTTP `400` ([versioning][ver-neg], [transport][st-ver], [schema][schema-errs]). The client SHOULD retry with a version from `supported`.
- **`MCP-Protocol-Version` header.** It is **required** on every POST and "**MUST** match" the `_meta` value. A mismatch is "`400 Bad Request` and a `HeaderMismatch` JSON-RPC error" (`-32020`) ([transport][st-ver]). A missing header is a validation failure (`400`, `-32020`) ([transport][st-val]). The exception: a server that still serves clients older than 2025-06-18 **MAY** treat a missing header as `2025-03-26`. A server that does not support such clients "**MUST** reject a request without the header".
- **Capabilities are per request.** "A server **MUST NOT** rely on capabilities the client has not declared". If a needed client capability is missing, the answer is `-32021` with `data.requiredCapabilities` and HTTP `400` ([basic][base-perreq]). A read-only MokeQL needs no client capability, so it never sends `-32021`.
- **Server identity.** Servers **SHOULD** put `_meta["io.modelcontextprotocol/serverInfo"]` in every result ([basic][base-perreq]).
- **Legacy clients.** 2025-11-25 and earlier are "legacy" ([versioning][ver-compat]). A legacy client sending `initialize` to a modern-only HTTP server "is missing the required headers and is rejected ... with `400 Bad Request`". Such a server "**SHOULD** name the protocol versions it supports in any error it returns to an `initialize` request". A **dual-era** server **MAY** serve both eras on one endpoint. An `initialize` request picks legacy semantics, and a request with modern `_meta` is served statelessly. Under 2025-11-25 a server "**MAY** assign a session ID", so sessions were already optional, and it could answer GET with `405` ([2025-11-25 transports][old-tr]). A dual-era MokeQL can therefore stay stateless.

## 3. HTTP headers and status codes

Sources: [transport: Security][st-sec], [Sending Messages][st-send], [Request Metadata][st-ver], [Standard headers][st-hdr], [Server Validation][st-val], [Backward Compatibility][st-back].

| Item | Rule |
|---|---|
| Endpoint | One MCP endpoint path that supports POST, for example `/mcp` |
| Body | "a single JSON-RPC _request_ or _notification_". No batches. The client MUST NOT send responses |
| `Accept` (request) | The client **MUST** list both `application/json` and `text/event-stream`. The spec gives the server no rule (no 406) for a missing value |
| `Content-Type` (reply to a request) | `application/json` (a single object) or `text/event-stream`. The client **MUST** support both |
| Reply to a notification | `202 Accepted` with no body if accepted. Otherwise an HTTP error status (for example `400`), and the body MAY be a JSON-RPC error with no `id` |
| `MCP-Protocol-Version` | **Required** on every POST and must equal `_meta`. Mismatch or missing: `400` with `-32020`. Unsupported: `400` with `-32022` |
| `Mcp-Method` (new) | **Required** on all requests and mirrors `method` |
| `Mcp-Name` (new) | **Required** for `tools/call`, `resources/read` and `prompts/get`. Mirrors `params.name` or `params.uri`. May arrive as `=?base64?...?=`, and servers "**MUST** decode" it before comparing |
| `Mcp-Param-{Name}` (new, opt-in) | Only if a tool's `inputSchema` marks a property with `x-mcp-header`. The server then **MUST** validate it against the body ([transport][st-xmcp]) |
| Header/body validation | "Servers that process the request body **MUST** reject requests where the values specified in the headers do not match": `400` with `-32020`. A missing required header counts as a failure |
| Unknown method | "**MUST** respond with `404 Not Found` and a JSON-RPC error with code `-32601`" ([transport][st-ver]) |
| `Origin` | "Servers **MUST** validate the `Origin` header on all incoming connections". Present and invalid: **MUST** answer `403`. Local servers SHOULD bind to 127.0.0.1 ([transport][st-sec]) |
| SSE replies | Servers SHOULD send `X-Accel-Buffering: no` ([transport][st-recv]) |
| `Mcp-Session-Id` | Gone. If a client sends one: "ignore it, and do not mint or echo session IDs" (SHOULD) ([transport][st-back]) |
| GET, DELETE on the endpoint | "respond with `405 Method Not Allowed`" (SHOULD) |
| `Last-Event-ID` | "ignore it; streams are not resumable" |
| `Authorization` | "authorization **MUST** be included in every HTTP request". Tokens **MUST NOT** go in the query string ([authorization][auth-tok]) |

The 404 for an unknown session no longer exists. In 2025-11-25 it was a session-expired signal, and sessions are gone now.

## 4. `structuredContent`, `outputSchema`, `_meta`, annotations, `title`, `icons`

**`CallToolResult`** ([schema][schema-ctr], [tools][tools-sc]):

```ts
interface CallToolResult extends Result {   // Result adds resultType (required) and _meta
  content: ContentBlock[];        // required; may be []
  structuredContent?: unknown;    // any JSON value since 2026-07-28 (was object-only)
  isError?: boolean;              // default false
}
```

- **`outputSchema`.** It is optional and may be any JSON Schema 2020-12 (default dialect when there is no `$schema`). It is no longer limited to `type: "object"` ([schema][schema-tool], [changelog][chg] minor 10). "If an output schema is provided: Servers **MUST** provide structured results that conform to this schema. Clients **SHOULD** validate" ([tools][tools-sc]).
- **The text block.** "For backwards compatibility, a tool that returns structured content SHOULD also return the serialized JSON in a TextContent block" ([tools][tools-sc]). That is a **SHOULD**. MokeQL's plan (structuredContent only, text block opt-in) is a documented SHOULD-level deviation and **is spec-compliant**. Two conditions apply. First, `content` must still be present, so send `"content": []`; the schema has `content` with no `?`. Second, clients that read only `content` show the model nothing. rmcp decodes a missing or empty `content` without error ([rmcp model][rmcp-ctr]). Whether Paul's own clients read `structuredContent` is in Open questions.
- **`isError`.** Errors from inside the tool "SHOULD be reported inside the result object, with `isError` set to true, _not_ as an MCP protocol-level error response" ([schema][schema-ctr]). This includes invalid tool arguments: "Invalid tool arguments are instead reported as tool execution errors" ([schema][schema-invalid]). The spec does not say whether an `isError` result must still match `outputSchema`. The safe shape is a text block plus `isError: true`, with no `structuredContent`.
- **`Tool` fields** ([tools][tools-def], [schema][schema-tool]): `name` (SHOULD be 1–128 of `[A-Za-z0-9_.-]`), optional `title`, `description`, `icons`, `inputSchema` (required, `type: "object"` at the root, 2020-12 keywords allowed), `outputSchema`, `annotations`, `_meta`. Display-name precedence is `title`, then `annotations.title`, then `name`.
- **`ToolAnnotations`** ([schema][schema-ann]): `title`, `readOnlyHint` (default **false**), `destructiveHint` (default true, meaningful only if not read-only), `idempotentHint`, `openWorldHint` (default **true**). MokeQL should set `readOnlyHint: true` and `openWorldHint: false` explicitly, as spec 10 already does. Clients **MUST** treat annotations as untrusted unless the server is trusted.
- **Content annotations** (`audience`, `priority` 0–1, `lastModified`) apply to content blocks, resources and templates ([resources][res-msgs], "Annotations").
- **`icons`** are optional on `Implementation`, `Tool`, `Prompt` and `Resource`: `src` (HTTPS or `data:`), `mimeType`, `sizes`, `theme` ([basic][base-icons]). Clients should check that icons come from the same origin.
- **`_meta`** ([basic][base-meta]). Keys are `prefix/name` with a reverse-DNS prefix. "Any prefix where the second label is `modelcontextprotocol` or `mcp` is **reserved**", for example `io.modelcontextprotocol/` and `dev.mcp/`. `com.example.mcp/` is not reserved. The reserved keys are `progressToken`, `io.modelcontextprotocol/{protocolVersion,clientInfo,clientCapabilities,logLevel,serverInfo,subscriptionId}`, and `traceparent`, `tracestate` and `baggage` (W3C trace context, new). MokeQL's own keys should use a prefix such as `dev.mokeql/`.

## 5. Error shapes

Sources: [basic: errors][base-err], [schema codes][schema-codes], [schema error types][schema-errs].

| Code | Name | When | HTTP status (Streamable HTTP) |
|---|---|---|---|
| `-32700` | Parse error | Body is not JSON | Not pinned by the spec. `400` is the natural choice; rmcp 3.12.0 "answer[s] malformed Streamable HTTP bodies with 400" ([rmcp changelog][rmcp-chg]) |
| `-32600` | Invalid request | Not a valid JSON-RPC request, or a `null` id ("the ID **MUST NOT** be `null`" ([basic][base-ids])) | Not pinned; `400` |
| `-32601` | Method not found | Unknown method (also `ping` and `initialize` on a modern-only server) | **`404`** (MUST) |
| `-32602` | Invalid params | Missing required `_meta` (**`400`**, MUST); unknown tool or prompt; missing prompt arguments; bad cursor; **resource not found** (was `-32002`) ([resources][res-err], [prompts][prompts-err]) | `400` for the `_meta` case. Otherwise not pinned |
| `-32603` | Internal error | Server fault (SHOULD for resources and prompts) | Not pinned |
| `-32020` | HeaderMismatch | Header missing, malformed or not matching the body | **`400`** (MUST) |
| `-32021` | MissingRequiredClientCapability | `data.requiredCapabilities` | **`400`** (MUST) |
| `-32022` | UnsupportedProtocolVersion | `data.supported`, `data.requested` | **`400`** (MUST) |

- **Retired codes.** Implementations of 2026-07-28 "**MUST NOT** emit" `-32002` (resource not found) or `-32042` (URL elicitation required, 2025-11-25 only). `-32000`…`-32019` is legacy, and new implementations SHOULD NOT use it. `-32020`…`-32099` is reserved for the spec. App-defined codes SHOULD sit outside `-32768`…`-32000` ([basic][base-err]).
- **Error response shape.** `{jsonrpc, id, error: {code, message, data?}}`. The `id` must match the request, except when it could not be read. `message` SHOULD be one short sentence.
- **Two kinds of tool error.** Protocol errors cover an unknown tool, a malformed `CallToolRequest` and server errors. Tool execution errors (`isError: true`) cover API failures, bad arguments and business rules ([tools][tools-err]). For a missing resource, "Servers **MUST NOT** return an empty `contents` array" ([resources][res-err]).
- **Auth errors** ([authorization][auth-err]). `401` covers "Authorization required or token invalid", `403` "Invalid scopes or insufficient permissions", and `400` "Malformed authorization request". Each carries `WWW-Authenticate` as described in section 8.
- **What MokeQL may leave unpinned.** Except in the cases above, the spec does not fix the HTTP status of a JSON-RPC error inside a `200` reply. Use `200` with the JSON-RPC error body for `-32602` (tool or prompt) and `-32603`. That matches how clients treat it, but it is an interpretation.

## 6. What "stateless" allows

Stateless is no longer an option. It is the protocol. "Servers **MUST NOT** rely on prior requests over the same connection to establish context (e.g., capabilities, protocol version, client identity)". State that spans requests "**MUST** be referenced by an explicit identifier the client passes on each request" ([basic: Statelessness][base-stateless]). Lists "**MUST NOT** vary per-connection" ([tools][tools-cap]).

- **Never issue `Mcp-Session-Id`?** Yes. Sessions were removed, and a server SHOULD "not mint or echo session IDs" ([transport][st-back]).
- **Must it accept or ignore `initialize`?** Not in 2026-07-28: `initialize` is not a method. A modern-only server rejects it with `400` from header validation, or `404` with `-32601` if the headers happen to be present. It SHOULD name its supported versions in that error ([versioning][ver-compat]). Answering `initialize` is needed only for legacy (≤ 2025-11-25) clients, and in that case the server must answer it statelessly (section 2).
- **Each POST answered on its own?** Yes, and this is now required: "A server processes each request independently" ([basic][base-stateless]).
- **What has no direct replacement without sessions**
  - Server→client requests (sampling, elicitation, roots) are gone as requests. A server returns `InputRequiredResult` and the client retries, which is MRTR ([transport][st-recv], [changelog][chg] item 7). Only `tools/call`, `prompts/get` and `resources/read` may return it ([MRTR][mrtr-sup]). Sampling and roots are deprecated. MokeQL needs none of this.
  - Resource subscriptions and list_changed notifications move to a `subscriptions/listen` stream that the client opens per request ([subscriptions][subs]). `ttlMs` is the pull-based alternative ([caching][cache]).
  - Resumability (`Last-Event-ID`, SSE event ids) was removed. A broken stream loses the request, and the client re-issues it with a new id ([changelog][chg] item 9).
  - Cross-call state, such as MokeQL's planned working sets, must be "explicit, server-minted handles passed as ordinary tool arguments" ([changelog][chg] item 1, [tools: Stateful Tools][tools-state]). On an authenticated server, "a handle is a name, not a capability": check authorization on every call.

## 7. When SSE is required

- The server "**MUST** return either `Content-Type: application/json` ... or `Content-Type: text/event-stream`", and the client **MUST** support both ([transport][st-send]). The server chooses per request ([transport, Message Flow][st-recv]). **The server may always answer `application/json`.**
- SSE is the only way to send messages **before** the final response. That covers `notifications/progress` and `notifications/message`, which "**MUST** relate to the originating client request" ([transport][st-recv]). Progress is a MAY: a server that gets a `progressToken` may "choose not to send any progress notifications" ([progress][prog]). So **progress needs SSE, but progress itself is optional**.
- `subscriptions/listen` replies are SSE by nature, because they are long-lived streams.
- **No GET stream exists.** "Removal of the GET stream endpoint", and GET SHOULD get `405` ([transport][st-back]).
- On SSE, closing the stream "**MUST** be treated by the server as cancellation of that request", and the server SHOULD stop work ([transport][st-cancel]). For a plain JSON reply, a dropped TCP connection works the same way in practice.
- Keep-alive comments (`:`) are suggested for long streams, and `X-Accel-Buffering: no` SHOULD be sent ([transport][st-recv]).

## 8. OAuth 2.1 Protected Resource Metadata (RFC 9728) in MCP 2026-07-28

**Scope.** Authorization is "**OPTIONAL** for MCP implementations". When it is supported, HTTP transports **SHOULD** follow the MCP authorization spec, and stdio **SHOULD NOT** (it uses environment credentials) ([authorization][auth-req]). The MCP server is an OAuth 2.1 resource server. MCP cites draft-ietf-oauth-v2-1-13.

**MUST rules for the MCP server (resource server)**

- "MCP servers **MUST** implement OAuth 2.0 Protected Resource Metadata ([RFC9728])" ([authorization][auth-ov]).
- "The Protected Resource Metadata document returned by the MCP server **MUST** include the `authorization_servers` field containing at least one authorization server" ([AS discovery][asd]). This is stricter than RFC 9728, where it is OPTIONAL.
- Servers **MUST** offer at least one of two ways to find the document: (1) `resource_metadata` in `WWW-Authenticate` on `401` (RFC 9728 §5.1), or (2) a well-known URI, either "At the path of the server's MCP endpoint", for example `https://example.com/.well-known/oauth-protected-resource/public/mcp`, or "At the root" ([AS discovery][asd]). Clients **MUST** support both. They try the header first, then the path-suffixed URL, then the root URL.
- Tokens: the server "**MUST** validate access tokens as described in OAuth 2.1 Section 5.2" and "**MUST** validate that access tokens were issued specifically for them as the intended audience, according to RFC 8707 Section 2". "Invalid or expired tokens **MUST** receive an HTTP 401" ([authorization][auth-tok]). Servers "**MUST** reject tokens that do not include them in the audience claim or otherwise verify that they are the intended recipient" ([security][asec-priv]).
- **No passthrough:** "MCP servers **MUST NOT** accept or transit any other tokens" ([authorization][auth-tok]). For upstream calls, the server "**MUST NOT** pass through the token it received from the MCP client" ([security][asec-priv]).

**SHOULD rules**

- Put `scope` in the `WWW-Authenticate` of a `401` (RFC 6750 §3) ([authorization: Scope Selection][auth-scope]).
- On insufficient scope, answer `403 Forbidden` with `WWW-Authenticate: Bearer error="insufficient_scope", scope="...", resource_metadata="..."` and an optional `error_description`. Include **all** scopes the operation needs in one challenge ([authorization][auth-err]).
- Leave `offline_access` out of `scopes_supported` and challenges ([authorization][auth-refresh]).
- `scopes_supported` is "the minimal set of scopes necessary for basic functionality" ([authorization][auth-scope]).

**The metadata document (RFC 9728 §2, §3.2)**

| Field | RFC 9728 | MCP | MokeQL value |
|---|---|---|---|
| `resource` | **REQUIRED** | Canonical server URI ([authorization][auth-res]) | `https://<public host>/mcp` |
| `authorization_servers` | OPTIONAL | **MUST**, at least one | Issuer URL(s) of the configured IdP |
| `scopes_supported` | RECOMMENDED | Minimal scopes; no `offline_access` | For example `["mokeql:read"]` (a product choice) |
| `bearer_methods_supported` | OPTIONAL | Header only (tokens **MUST NOT** go in the query string) | `["header"]` |
| `resource_name` | RECOMMENDED | — | `"MokeQL"` |
| `jwks_uri`, `resource_documentation`, `dpop_*`, … | OPTIONAL | — | Leave out |

- Response: `200 OK`, `application/json`. "Parameters with zero values **MUST** be omitted", and unknown parameters must be ignored ([RFC 9728 §3.2][rfc9728-3]). The document is fetched with GET ([§3.1][rfc9728-3]).
- **Path rule** ([RFC 9728 §3, §3.1][rfc9728-3]): the well-known string is inserted "between the host component and the path". `https://host/mcp` gives `https://host/.well-known/oauth-protected-resource/mcp`, and a host-only identifier gives `/.well-known/oauth-protected-resource`.
- **Validation** ([RFC 9728 §3.3][rfc9728-3]): "The `resource` value returned **MUST** be identical to the protected resource's resource identifier value into which the well-known URI path suffix was inserted". If the URL came from `WWW-Authenticate`, `resource` "**MUST** be identical to the URL that the client used to make the request to the resource server". Otherwise the client discards the document. **So a document at the root path claiming `resource: https://host/mcp` fails the well-known check.** Pick `https://host/mcp` as the resource identifier and serve the document at `/.well-known/oauth-protected-resource/mcp`.
- **`WWW-Authenticate`** ([RFC 9728 §5.1][rfc9728-5], [RFC 6750 §3][rfc6750-3]). The resource server "**MUST** include the HTTP `WWW-Authenticate` response header field" when a request has no credentials or the token does not grant access, and the scheme is `Bearer`. Without credentials, it "**SHOULD NOT** include an error code". Example: `WWW-Authenticate: Bearer resource_metadata="https://host/.well-known/oauth-protected-resource/mcp", scope="mokeql:read"`. Error codes ([RFC 6750 §3.1][rfc6750-3]): `invalid_request` gets `400`, `invalid_token` gets `401`, and `insufficient_scope` gets `403` and MAY include `scope`.
- **Audience and RFC 8707.** Clients **MUST** send `resource=<canonical URI>` in authorization and token requests, "regardless of whether authorization servers support it" ([authorization][auth-res]). RFC 8707 §2: the AS "**SHOULD** audience-restrict issued access tokens to the resource(s) indicated", for example through the JWT `aud` claim, and "may use the exact `resource` value as the audience or it may map from that value" ([RFC 8707 §2][rfc8707-2]). RFC 9728 §7.4 RECOMMENDS audience-restricted tokens ([RFC 9728 §7.4][rfc9728-7]). On the server side, MokeQL must reject a token whose `aud` does not name it.
- **Canonical URI form.** Lowercase scheme and host, no fragment, and no trailing slash unless it matters. Servers SHOULD also accept uppercase scheme and host ([authorization][auth-res]).

## 9. rmcp as the conformance client

**Which releases speak 2026-07-28** (crates.io [versions API][crates-rmcp], [rmcp CHANGELOG][rmcp-chg]):

| rmcp | Date | 2026-07-28 status |
|---|---|---|
| 2.2.0 | 2026-07-08 | Constant `V_2026_07_28` exists (the revision was still a draft); `LATEST` = 2025-11-25 |
| 3.0.0-beta.1 … beta.5 | 2026-07-23 … 07-28 | "add server discovery and negotiation (SEP-2575)"; "update for 2026-07-28 version" |
| **3.0.0** | **2026-07-28** | First stable release with 2026-07-28 support ("recognize 2026 MCP methods"). `LATEST` still 2025-11-25 ([3.0.0 model.rs][rmcp-pv-300]) |
| 3.0.1 / 3.1.0 | 07-29 / 07-31 | "return header mismatch for missing protocol header", "require metadata for modern HTTP requests", "strict stateless protocol metadata validation" |
| **3.5.0** | 2026-09-27 | "update LATEST and add LATEST_WITH_INITIALIZE". `LATEST` = 2026-07-28 ([3.5.0 model.rs][rmcp-pv-350]) |
| 3.12.0 | 2026-11-26 | "answer malformed Streamable HTTP bodies with 400"; chrono becomes an optional default feature |
| **3.12.1** | 2026-12-02 | Latest. `LATEST = V_2026_07_28`, `LATEST_WITH_INITIALIZE = V_2025_11_25`, `NO_INITIALIZE` and `STANDARD_HEADERS` = 2026-07-28 ([model.rs][rmcp-pv]) |

**Recommendation: pin `rmcp = "=3.12.1"`** (or `3.12`). Any release ≥ 3.1.0 has the strict stateless checks. ≥ 3.5.0 makes 2026-07-28 the default, and 3.12.x has three months of fixes for the 2026-07-28 code paths.

**Feature and lifecycle**

- Transport feature: `transport-streamable-http-client-reqwest` = `transport-streamable-http-client` (= `client-side-sse` + `transport-worker`) + `__reqwest`. Plus `client`. Upstream's own discover test uses exactly these features ([Cargo.toml features][rmcp-feat]).
- **The plain `serve()` still does the legacy `initialize` handshake.** `serve_client` uses `ClientLifecycleMode::Initialize` ([client.rs][rmcp-serve-default]). The test must call `serve_with_lifecycle(transport, ClientLifecycleMode::Discover { preferred_versions: vec![ProtocolVersion::V_2026_07_28] })`. That mode sends `server/discover` first and never falls back ([client.rs][rmcp-life]). Upstream's test `discover_http_client_bootstraps_headers_without_initialize` does this against a stateless JSON-reply server ([test][rmcp-test]). `ClientLifecycleMode::Auto` is a second test, for dual-era behaviour.
- **No session id, JSON replies.** In the modern path the worker sets `session_id = None` (`let mut uses_modern_http = !is_legacy_startup; ... if uses_modern_http { None }`) ([streamable_http_client.rs][rmcp-sid]). `allow_stateless` defaults to `true` ([config][rmcp-stateless-default]). The reqwest client sends `Accept: text/event-stream, application/json`, treats `202`/`204` as accepted, and handles both `application/json` and `text/event-stream` replies ([reqwest client][rmcp-reqwest-post]). With no session there is no cleanup DELETE.
- **MSRV.** rmcp 3.x declares `rust-version = "1.88"`, edition 2024 ([workspace Cargo.toml][rmcp-msrv]). reqwest 0.13.5 declares 1.85 ([crates.io][crates-reqwest]). Both are below our 1.94.1.
- **What the test then checks for us:** header mirroring (`Mcp-Method`, `Mcp-Name`), `_meta` on every request, `resultType`, cache hints, `-32022` retry, and `server/discover` parsing. rmcp is one client, not a conformance suite. Hand-written HTTP tests should still cover the `400`/`404`/`405`/`403` status rules, since rmcp's client never sends bad requests.

## 10. Dependencies: schemars 1 and reqwest 0.13

**rmcp 3.12.1 `[features]`** ([Cargo.toml][rmcp-feat], [deps][rmcp-toml-deps]):

```toml
default = ["base64", "chrono", "macros", "server"]
client  = ["dep:tokio-stream"]
server  = ["transport-async-rw", "schemars", "dep:pastey", "uuid"]   # <- schemars 1 ("1.0", optional)
__reqwest = ["dep:reqwest"]                                         # reqwest "0.13.2", default-features = false, ["json","stream"]
transport-streamable-http-client        = ["client-side-sse", "transport-worker"]
transport-streamable-http-client-reqwest = ["transport-streamable-http-client", "__reqwest"]
```

- **schemars 1.** It is pulled **only** through the `schemars` feature. The default feature `server` turns that on, and so does `chrono` through the weak `schemars?/chrono04`, but only if schemars is already on. `client` does not pull it. **With `default-features = false, features = ["client", "transport-streamable-http-client-reqwest"]`, schemars 1 is not used at all.** With default features, it is.
- **reqwest 0.13.** It is pulled through `__reqwest`, which is enabled by `transport-streamable-http-client-reqwest`, `reqwest*` and `auth`. That feature set pulls it, with no TLS backend (`default-features = false`), which is fine for `http://127.0.0.1`. The way to avoid reqwest 0.13 even in tests is `transport-streamable-http-client` alone plus our own `StreamableHttpClient` impl on reqwest 0.12 or hyper. That is more test code to maintain.
- Other crates the client set adds: `sse-stream` and `tokio-stream`, and it reuses `http`, `bytes`, `thiserror 2` and `indexmap`. Some versions are new to our lock: `base64 0.23` (we lock 0.21 and 0.22), `sha2 0.11` (we lock 0.10), `jiff 1` (we lock 0.2), plus `unicode-*` ([rmcp deps on crates.io][crates-rmcp-deps]).

**Does it reach the engine binary? No.**

- Cargo reference, [Feature resolver version 2][cargo-feat-v2]: "Dev-dependencies do not activate features unless building a Cargo target that needs them (like tests or examples)". The [resolver chapter][cargo-res-v2] says "Features enabled on dev-dependencies will not be unified when those same dependencies are used as a normal dependency, unless those dev-dependencies are currently being built ... `cargo test` or `cargo build --all-targets` will unify these features." Our workspace sets `resolver = "2"` (root `Cargo.toml`). A dev-dependency is also never linked into a non-test target. So `cargo build -p engine --release` compiles neither rmcp nor reqwest 0.13 nor schemars 1.
- rmcp's own `[dev-dependencies]` (schemars 1.1, axum 0.8, `serde_json` with `arbitrary_precision`) never reach us: "dev-dependencies in dependencies are always ignored" ([resolver][cargo-res-v2]).

**What still happens**

1. **`Cargo.lock` grows.** The lock is built "as-if all features of all workspace members are enabled" ([resolver: Features][cargo-res-lock]). Adding rmcp adds rmcp, reqwest 0.13 and the crates they need that are not already locked. `--locked` in `cargo xtask pr` means the PR must commit the new lock. The nightly cargo-audit then covers these crates too.
2. **`cargo xtask pr` compiles them.** `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets` and `cargo nextest run --workspace` all build test targets, so rmcp and reqwest 0.13 compile in CI and in every pre-push run. reqwest 0.12 and 0.13 then both build, and so do base64 0.22 and 0.23. In those builds, rmcp's features on shared crates (for example `serde/rc`, `indexmap/serde`, `tokio` `sync`/`macros`/`rt`/`time`) unify with the engine's. That can make shared crates compile twice: once for release-like builds and once for test builds. Expect a moderate one-off compile cost. hyper, http, tokio and tower are already in our graph.
3. **schemars 1.2.1 is already in our `Cargo.lock`**, but only as an optional dependency of `serde_with` 3.21.0. `serde_with`'s `schemars_0_9` and `schemars_1` features are off: the workspace enables only `indexmap_2`, and ndc-models uses `serde_with = "3"` with no features. So today nothing compiles schemars 1. The lock lists it because lock resolution includes optional dependencies that a build may never compile. Keeping rmcp at `default-features = false` keeps it that way, even in test builds.

**Suggested entry** (one crate only, for example the crate that hosts the MCP handler):

```toml
[dev-dependencies]
rmcp = { version = "=3.12.1", default-features = false, features = ["client", "transport-streamable-http-client-reqwest"] }
```

---

## Consequences for MokeQL

Contradictions with, or additions to, spec 10 ("Design for speed", "Transport", "Auth and roles") and ADR 0007:

1. **No `initialize` in 2026-07-28 (contradiction).** Spec 10 item 1 and ADR 0007 prebuild "initialize" bytes. In 2026-07-28 the equivalent is **`server/discover`**, which is MUST. Prebuild `server/discover`, `tools/list`, `resources/list`, `resources/templates/list` and `prompts/list` per role. Each body must include `resultType: "complete"`, `ttlMs`, `cacheScope` and `_meta.serverInfo`, and every page needs its own bytes. Keep `initialize` bytes only if MokeQL goes dual-era (Open question 1).
2. **Not just "write the id around prebuilt bytes" (makes it harder).** Before replying, every POST must: check `Origin`; check `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` against the body (base64-decoding `Mcp-Name`); and check that `params._meta` has `protocolVersion` (supported, equal to the header) and `clientCapabilities`. Errors are `400` with `-32020`, `-32022` or `-32602`. That needs a partial parse of `params` (`_meta`, `name`/`uri`, `cursor`) even for list methods. A small borrowed serde struct is enough. The response bytes can stay prebuilt because the reply does not depend on the client's version (one version) or capabilities (none needed).
3. **`cacheScope` must be `"private"` for per-role lists (addition).** `"public"` lets shared caches serve one role's list to another ([caching][cache]). Spec 10 item 10 ("ETag is the metadata hash") does not map to MCP. MCP's freshness hint is `ttlMs`. An HTTP `ETag` can stay, but MCP clients will not use it. Choose a `ttlMs` that matches hot-reload expectations.
4. **Hot reload versus `listChanged` (decision needed).** Pushing list changes needs a `subscriptions/listen` SSE stream per listening client. That is request-scoped, not a session, so it does not break "no session map". But it does mean holding open streams and fanning out on `ArcSwap`. At first, declare `listChanged: false` and rely on `ttlMs`. Decide how to answer `subscriptions/listen` (Open question 3).
5. **Transport rules to add to spec 10 "Transport".** Answer GET and DELETE `/mcp` with `405`, and notifications with `202`. Answer unknown methods (including `ping`) with `404` + `-32601`. Never send `Mcp-Session-Id`, ignore `Last-Event-ID`, reject batches, and send `X-Accel-Buffering: no` on SSE. "SSE only when a tool streams progress" stays correct. Also note that MCP's stdio needs `notifications/cancelled` handling, which HTTP does not use.
6. **Origin validation is a MUST.** The engine route needs an Origin allowlist (`403` on mismatch) even for "local and trusted" first users. Spec 10 does not mention it. The spec also says local servers SHOULD bind to 127.0.0.1. The engine's bind address is a deploy choice to document.
7. **Lean output is compliant, with one fix.** "`structuredContent` only by default" is a SHOULD-level deviation and allowed. The reply must still carry `"content": []` because `content` is required. Bad arguments (typed serde decode failures) and execution failures must be `isError: true` results with a text block, not `-32602`. `-32602` is only for an unknown tool or a malformed `CallToolRequest`.
8. **`outputSchema` per tool.** If MokeQL declares one, every non-error `structuredContent` MUST match it. Since 2026-07-28 it may be an array schema, which fits row output. Schemas default to JSON Schema 2020-12. Our schemas are hand-built from resolved types (no schemars), so that is consistent with ADR 0007.
9. **Resource errors.** A missing `mokeql://...` resource is `-32602`, never `-32002`.
10. **Working sets** (spec 10, Resources) must be explicit handles in tool arguments or resource URIs, with an authorization check on every use ([tools: Stateful Tools][tools-state]). There is no session to hang them on.
11. **Auth (spec 10 "Auth and roles" item 2, needs correction).**
    - The resource identifier should be `https://<host>/mcp`. The document then lives at **`/.well-known/oauth-protected-resource/mcp`**, not only at `/.well-known/oauth-protected-resource`. A root document must claim `resource: https://<host>` to pass RFC 9728 §3.3.
    - The `401` from the existing `authentication_middleware` must carry `WWW-Authenticate: Bearer resource_metadata="..."` on the `/mcp` route, and a `403` must carry `insufficient_scope`. Today the middleware returns its own error shape.
    - Audience: the existing JWT mode checks `aud` strictly only under `AudienceValidationMode::Required`, which the OpenDD flag `RequireJwtAudienceValidationIfAudClaimPresent` turns on. Under `Optional` it sets `validate_aud = false`, and with no `audience` configured nothing pins the audience (`crates/auth/hasura-authn-jwt/src/jwt.rs`, `AudienceValidationMode`). For MCP over OAuth, `audience` must be configured and set to the canonical URI, validation must be `Required`, and tokens without a matching `aud` must be rejected.
    - No passthrough: `DataConnectorLink` `argumentPresets` can forward request headers to connectors (`HttpHeadersPreset.forward`, `crates/open-dds/src/data_connector/v1.rs`). On the MCP route, forwarding the client's `Authorization` header would be token passthrough, which is a MUST NOT. Strip it or reject that config for MCP.
    - `bearer_methods_supported: ["header"]`, and never accept a token from the query string.
12. **ADR 0007 "keeps ... schemars 1 and reqwest 0.13 out of the build".** That is true for the engine binary, but only with `default-features = false`. It is not true for the CI and pre-push build, where reqwest 0.13 compiles for test targets. The ADR's "Notes as built" should say this precisely.
13. **The rmcp test needs `ClientLifecycleMode::Discover`.** A test written with plain `.serve(transport)` exercises the legacy `initialize` path and fails against a modern-only server.
14. **New error codes and `_meta` keys.** Use `-32020`/`-32021`/`-32022`, and keep MokeQL's own `_meta` keys under a non-reserved prefix (for example `dev.mokeql/`).

## Open questions

1. **Product (Paul): modern-only or dual-era?** A modern-only `/mcp` rejects every client that speaks 2025-11-25 or earlier, and legacy clients have "no fall-forward mechanism" ([versioning][ver-compat]). If Paul's agents or IDE still speak 2025-11-25, MokeQL must also answer `initialize` and `notifications/initialized` (`202`) statelessly and serve 2025-11-25 semantics. That means prebuilt `initialize` bytes per role again, and list bodies without the 2026 fields for legacy peers. Which protocol version do Paul's clients send today?
2. **Product (Paul): do Paul's clients read `structuredContent`?** If any of them shows the model only `content`, structuredContent-only replies look empty to it. Should the text block default to on for those clients, or be chosen per client by `clientInfo`? The spec says behaviour SHOULD NOT depend on `clientInfo` ([basic][base-perreq]), so it would have to be a config flag.
3. **Technical: `subscriptions/listen` without push support.** Acknowledge with an empty filter and complete gracefully over SSE, or return `404` + `-32601`? "MUST support ... the message patterns" ([basic][base-req]) suggests the first, but the spec does not state it. Check how rmcp's client reacts to both.
4. **Technical: HTTP status for JSON-RPC errors the spec does not pin** (parse error, `-32600`, unknown tool, internal error). The proposal is `400` for unparseable or invalid bodies and `200` for the rest. Confirm against rmcp and one other SDK client.
5. **Product (Paul): scopes.** What goes in `scopes_supported`? A single `mokeql:read` scope, or scopes that map to roles? How does a role (`x-mokeql-role`) combine with OAuth scopes in the same token? This matters only once outside agents arrive (#38).
6. **Technical: `ttlMs` value** for lists and discover, given hot reload: a fixed value (for example 60 s) or a config setting?

## Sources

MCP specification 2026-07-28 (site pages; line-level permalinks are to spec repo commit [`1df64b2`][spec-commit]):

- Index, Key Changes (changelog): https://modelcontextprotocol.io/specification/2026-07-28 , https://modelcontextprotocol.io/specification/2026-07-28/changelog
- Base protocol: https://modelcontextprotocol.io/specification/2026-07-28/basic
- Versioning: https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning
- Streamable HTTP: https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http
- Patterns (subscriptions, MRTR, progress, cancellation): https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns
- Authorization: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization (+ `/authorization-server-discovery`, `/security-considerations`)
- Server features: https://modelcontextprotocol.io/specification/2026-07-28/server/discover , `/server/tools`, `/server/resources`, `/server/prompts`, `/server/utilities/pagination`, `/server/utilities/caching`, `/server/utilities/logging`
- Schema: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts
- Previous revision, for comparison: https://modelcontextprotocol.io/specification/2025-11-25/basic/transports

RFCs and OAuth:

- RFC 9728, OAuth 2.0 Protected Resource Metadata: https://www.rfc-editor.org/rfc/rfc9728 (§2, §3, §3.1–3.3, §5.1, §7.4)
- RFC 8707, Resource Indicators for OAuth 2.0: https://www.rfc-editor.org/rfc/rfc8707 (§2)
- RFC 6750, Bearer Token Usage: https://www.rfc-editor.org/rfc/rfc6750 (§3, §3.1)
- OAuth 2.1 draft as cited by MCP: https://datatracker.ietf.org/doc/html/draft-ietf-oauth-v2-1-13 (§5.2, §5.3)

rmcp (tag `rmcp-v3.12.1`, commit [`f68d901`][rmcp-commit]) and crates.io:

- https://github.com/modelcontextprotocol/rust-sdk , https://crates.io/crates/rmcp , https://docs.rs/rmcp/3.12.1
- crates.io API: https://crates.io/api/v1/crates/rmcp/versions , https://crates.io/api/v1/crates/rmcp/3.12.1/dependencies , https://crates.io/api/v1/crates/reqwest/versions , https://crates.io/api/v1/crates/serde_with/3.21.0/dependencies

Cargo reference (cargo 0.95.0 = Rust 1.94):

- https://doc.rust-lang.org/cargo/reference/features.html#feature-resolver-version-2
- https://doc.rust-lang.org/cargo/reference/resolver.html#feature-resolver-version-2 and #features

[spec-commit]: https://github.com/modelcontextprotocol/modelcontextprotocol/tree/1df64b25288f208a4a5f82558f968197053e2cf2
[docs-latest]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/docs.json#L41
[chg]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/changelog.mdx?plain=1#L10-L67
[base-req]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L17-L19
[base-ids]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L46-L49
[base-result]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L70-L85
[base-err]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L103-L155
[base-stateless]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L182-L214
[base-meta]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L322-L364
[base-perreq]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L366-L411
[base-icons]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L455-L505
[ver-neg]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/versioning.mdx?plain=1#L12-L78
[ver-compat]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/versioning.mdx?plain=1#L129-L188
[disc]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/discover.mdx?plain=1#L7-L108
[st-sec]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L54-L68
[st-send]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L70-L105
[st-recv]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L107-L193
[st-cancel]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L233-L240
[st-ver]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L244-L281
[st-hdr]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L286-L297
[st-xmcp]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L360-L574
[st-val]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L586-L636
[st-back]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L656-L693
[tools-cap]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L45-L74
[tools-msgs]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L76-L172
[tools-mrtr]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L174-L234
[tools-lc]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L236-L253
[tools-def]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L287-L337
[tools-state]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L688-L741
[tools-sc]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L501-L520
[tools-err]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/tools.mdx?plain=1#L743-L790
[res-cap]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/resources.mdx?plain=1#L39-L80
[res-msgs]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/resources.mdx?plain=1#L83-L383
[res-err]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/resources.mdx?plain=1#L421-L445
[prompts-cap]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/prompts.mdx?plain=1#L39-L64
[prompts-err]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/prompts.mdx?plain=1#L324-L330
[pag]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/utilities/pagination.mdx?plain=1#L24-L111
[cache]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/utilities/caching.mdx?plain=1#L11-L182
[log]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/utilities/logging.mdx?plain=1#L58-L72
[prog]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/patterns/progress.mdx?plain=1#L20-L99
[canc]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/patterns/cancellation.mdx?plain=1#L11-L80
[subs]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/patterns/subscriptions.mdx?plain=1#L7-L81
[subs-close]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/patterns/subscriptions.mdx?plain=1#L116-L158
[pat]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/patterns/index.mdx?plain=1#L14-L21
[mrtr-sup]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/patterns/mrtr.mdx?plain=1#L182-L192
[auth-req]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L16-L45
[auth-ov]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L60-L80
[auth-scope]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L97-L134
[auth-res]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L215-L252
[auth-tok]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L254-L317
[auth-refresh]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L331-L333
[auth-err]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L335-L397
[asd]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/authorization-server-discovery.mdx?plain=1#L11-L53
[asec-priv]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/security-considerations.mdx?plain=1#L116-L128
[schema-meta]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L63-L108
[schema-result]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L223-L236
[schema-codes]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L311-L316
[schema-invalid]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L361-L370
[schema-errs]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L434-L530
[schema-disc]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L679-L870
[schema-cache]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1082-L1110
[schema-ctr]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1813-L1842
[schema-ann]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1916-L1965
[schema-tool]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1983-L2045
[schema-unions]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L3168-L3213
[old-tr]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2025-11-25/basic/transports.mdx?plain=1#L198-L280
[rfc9728-3]: https://www.rfc-editor.org/rfc/rfc9728#section-3
[rfc9728-5]: https://www.rfc-editor.org/rfc/rfc9728#section-5.1
[rfc9728-7]: https://www.rfc-editor.org/rfc/rfc9728#section-7.4
[rfc8707-2]: https://www.rfc-editor.org/rfc/rfc8707#section-2
[rfc6750-3]: https://www.rfc-editor.org/rfc/rfc6750#section-3
[rmcp-commit]: https://github.com/modelcontextprotocol/rust-sdk/tree/f68d901718a0df0d05ac8d205bc883d93f09aa3e
[rmcp-toml-deps]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/Cargo.toml#L50-L136
[rmcp-feat]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/Cargo.toml#L138-L218
[rmcp-msrv]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/Cargo.toml#L12-L14
[rmcp-pv]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/model.rs#L168-L211
[rmcp-pv-300]: https://github.com/modelcontextprotocol/rust-sdk/blob/4e361b715fc70b8a09f0a8aeaedc160712a3472d/crates/rmcp/src/model.rs#L175
[rmcp-pv-350]: https://github.com/modelcontextprotocol/rust-sdk/blob/0cde3c5cf3e6aff0cc852ce6045f107e95991f48/crates/rmcp/src/model.rs#L177
[rmcp-chg]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/CHANGELOG.md
[rmcp-life]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/service/client.rs#L744-L762
[rmcp-serve-default]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/service/client.rs#L800-L816
[rmcp-sid]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/transport/streamable_http_client.rs#L1294-L1307
[rmcp-stateless-default]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/transport/streamable_http_client.rs#L2239-L2240
[rmcp-reqwest-post]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/transport/common/reqwest/streamable_http_client.rs#L266-L336
[rmcp-test]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/tests/test_discover_http_client_startup.rs#L116-L157
[rmcp-ctr]: https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/model.rs#L4183-L4210
[crates-rmcp]: https://crates.io/api/v1/crates/rmcp/versions
[crates-rmcp-deps]: https://crates.io/api/v1/crates/rmcp/3.12.1/dependencies
[crates-reqwest]: https://crates.io/api/v1/crates/reqwest/versions
[cargo-feat-v2]: https://github.com/rust-lang/cargo/blob/0.95.0/src/doc/src/reference/features.md?plain=1#L347-L373
[cargo-res-lock]: https://github.com/rust-lang/cargo/blob/0.95.0/src/doc/src/reference/resolver.md?plain=1#L313-L335
[cargo-res-v2]: https://github.com/rust-lang/cargo/blob/0.95.0/src/doc/src/reference/resolver.md?plain=1#L357-L416
