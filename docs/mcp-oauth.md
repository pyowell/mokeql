# OAuth for HTTP MCP

Your identity provider issues access tokens. MokeQL validates them as the
[resource server](spec/10-mcp-frontend.md#auth-and-roles). Use the same public
HTTPS endpoint for [MCP 2025-11-25][legacy] and [MCP 2026-07-28][discovery].

## What a token authorizes

The **protected resource** is the public HTTPS URL of the MCP endpoint. One
audience covers discovery, tool lists and calls in both protocol eras. An MCP
context resource such as `mokeql://schema` is content served by that endpoint.

A **scope** is a permission string in the access token's space-separated
`scope` claim. Every POST needs `mokeql:read`. A **role** selects a per-role
catalog and the engine's existing data permissions. The role selected by
`x-mokeql-role` or by default must be allowed by the signed claims. Extra
scopes can narrow access to that role. They can never grant a role.

The **principal** pairs the exact configured issuer with the access token's
signed, top-level `sub`. A missing or unusable subject leaves the principal
absent. A role or user session variable cannot supply it. MokeQL rejects
`x-mokeql-principal` as a client header or mapped session variable.

## Enable protection

By default the HTTP route keeps its existing authentication mode and publishes
no OAuth document. Set `MOKEQL_MCP_OAUTH_RESOURCE` when starting the engine,
or set `definition.mcpOAuth.resource` in auth v4. If you supply both, the values
must agree. Use a canonical lowercase HTTPS host, a literal path ending in
`/mcp`, and no user information, query or fragment. Restart after changes.

```json
{
  "version": "v4",
  "definition": {
    "mode": {
      "jwt": {
        "issuer": "https://id.example.com",
        "key": { "jwkFromUrl": "https://id.example.com/keys" },
        "tokenLocation": { "type": "BearerAuthorization" },
        "claimsConfig": {
          "namespace": { "claimsFormat": "Json", "location": "/claims" }
        }
      }
    },
    "mcpOAuth": {
      "resource": "https://api.example.com/team/mcp",
      "roleScopes": [
        { "role": "reader", "scope": "mokeql:read" },
        { "role": "analyst", "scope": "reports:read" }
      ]
    }
  }
}
```

Use the provider's exact HTTPS issuer and trusted HTTPS JSON Web Key Set
(JWKS) URL. Configure asymmetric signing. A published symmetric key cannot
authenticate an issuer. Incompatible modes, fixed keys and incomplete settings fail startup.
Key retrieval uses the existing JWT client on first use. Alternative modes
remain available to ordinary routes. They cannot select another verifier
for protected MCP. Configure GraphQL's JWT audience separately as appropriate.

Omit `roleScopes` to require just `mokeql:read` for any allowed role. When
present, this nonempty list restricts MCP to the named roles. Give each role
one entry. A token with `scope` equal to `mokeql:read reports:read` can use
`analyst` only if `claims.x-mokeql-allowed-roles` also contains `analyst`.
Repeating the minimum scope for `reader` requires it only once. The signed
`claims.x-mokeql-default-role` applies when the request selects no role.

The signature, exact issuer, explicit resource audience (string or member
of an array), integer expiry and any integer not-before time are checked
without clock skew. Synchronize clocks. The ordinary JWT audience and skew
settings cannot relax these checks. The existing bounded verified-token cache
shares its byte cap across the two policies, with separate keys. Each hit
checks time bounds and resolves the current role and its scopes again.
Set `mode.jwt.verifiedTokenCache.enabled` to `false` to disable reuse.
The cache reuses verification until the earlier of `exp` or `maxLifetime`
(30 seconds by default). A disabled account may retain access during that
window. Key refresh is separate. On a successful refresh, removal or change
of a key invalidates cached verifications. The existing JWKS client can keep
using last-good keys for up to 24 hours after retrieval during an outage.
No OAuth session map or result cache is created.

## Check discovery through the proxy

Terminate TLS at the trusted proxy and keep the engine port private.
Offer hybrid key exchange as described in [ADR 0022](adr/0022-hybrid-post-quantum-by-default.md).
Forward public `POST /team/mcp` to internal `POST /mcp`. Forward the metadata
GET below with its entire path unchanged. Preserve `Origin`, `Authorization`,
MCP headers and the response challenge. Redact credentials and request queries
in access logs. MokeQL strips Authorization, Cookie and Proxy-Authorization
before dispatching a protected request to tools.

Configure the [public URL and trusted issuer][policy] explicitly. Keep any
external path prefix, even if the proxy strips it before forwarding requests.
Never derive these values from incoming `Host` or forwarded headers.

| Public resource | Public metadata path on the same host |
| --- | --- |
| `https://api.example.com/mcp` | `/.well-known/oauth-protected-resource/mcp` |
| `https://api.example.com/team/mcp` | `/.well-known/oauth-protected-resource/team/mcp` |

Allow unauthenticated `GET` on the metadata path. Expect `200 OK` with
`application/json`. Check that `resource` matches the public endpoint exactly.
[RFC 9728 §3][metadata] requires clients to discard mismatches, so a document
at the bare well-known path cannot stand in for the path-specific document.

Both revisions require at least one [issuer URL][fields] in
[`authorization_servers`][discovery]. Check that `bearer_methods_supported`
is `["header"]` and [`scopes_supported`][scopes] lists only the minimum scopes
for basic access. Leave [`offline_access`][errors] out of
resource metadata and challenges.

## Check access and challenges

```http
POST /team/mcp HTTP/1.1
Host: api.example.com
Authorization: Bearer <redacted>
Content-Type: application/json
MCP-Protocol-Version: 2025-11-25

{"jsonrpc":"2.0","id":1,"method":"tools/list"}
```

Without credentials, expect this challenge.

```http
HTTP/1.1 401 Unauthorized
WWW-Authenticate: Bearer resource_metadata="https://api.example.com/.well-known/oauth-protected-resource/team/mcp", scope="mokeql:read"
```

Clients send the public endpoint as `resource` in both authorization and token
requests. Configure the issuer to include that exact URL in the JWT `aud` claim
for [MokeQL][policy]. Send `Authorization: Bearer <redacted>` on every protected
POST, including discovery. Keep tokens out of [query strings][tokens] and
never [forward the caller's token][audience] to a connector.

Preserve `WWW-Authenticate` through the proxy. On a `401`, clients follow the
absolute [`resource_metadata` URL][challenge] in the Bearer challenge. If absent,
they try the [path-specific URL, then the host root][discovery].

| Condition | HTTP status | [Bearer challenge][bearer] |
| --- | --- | --- |
| No credentials | 401 | Omit `error`. |
| Invalid or expired token, including a wrong audience | 401 | `error="invalid_token"` |
| Valid token lacks a required scope | 403 | `error="insufficient_scope"` with `resource_metadata` and every required scope in one space-separated `scope` value. |
| Malformed authorization request, such as multiple token delivery methods | 400 | `error="invalid_request"` |

MCP recommends including [`scope` on the initial 401][scopes]. When present,
use the [challenge scopes][errors] for the current operation. If a `403` lacks
`insufficient_scope`, check the [Origin policy and allowed role][policy] before
requesting more scopes.

[policy]: https://github.com/pyowell/mokeql/issues/212
[fields]: https://www.rfc-editor.org/rfc/rfc9728.html#section-2
[metadata]: https://www.rfc-editor.org/rfc/rfc9728.html#section-3
[challenge]: https://www.rfc-editor.org/rfc/rfc9728.html#section-5.1
[bearer]: https://www.rfc-editor.org/rfc/rfc6750.html#section-3
[legacy]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2025-11-25/basic/authorization.mdx?plain=1#L79-L127
[discovery]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/authorization-server-discovery.mdx?plain=1#L11-L53
[scopes]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L97-L134
[tokens]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L215-L317
[audience]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/security-considerations.mdx?plain=1#L116-L128
[errors]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/authorization/index.mdx?plain=1#L331-L397
