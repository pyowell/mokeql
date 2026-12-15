# Trusted issuer lookup for previews

Preview is **off**. This contract is for the private listener planned in
[#291](https://github.com/pyowell/mokeql/issues/291). No CLI flag,
environment variable or metadata kind enables preview today. An ordinary
JWT issuer or an [entitlement provider](metadata/entitlement-provider.md)
alone does not supply this lookup.

The [lookup defaults](adr/0031/as-built/290-trusted-issuer-lookup.md#defaults-for-paul-to-confirm) await Paul's confirmation.

## Prepare the issuer

Use a dedicated read-only endpoint controlled by the same authority as
the pinned JWT issuer. It must resolve the exact signed subject without
case folding, aliases, email lookup or Unicode normalization. If subjects
can be reused across tenants within one issuer, leave preview off. The
[issuer survey](adr/0031/as-built/290-trusted-issuer-lookup.md#issuer-support)
lists gaps in common directory interfaces.

Provide this JSON to the engine module at binding time, separately from
editable metadata. Use one reviewed binding per issuer, tenant and resource.

```json
{
  "expectedTenant": "north",
  "resource": "reports",
  "roleScopes": {
    "reader": ["mokeql:read"],
    "analyst": ["mokeql:read", "reports:read"]
  },
  "endpoint": {
    "url": "https://issuer.example/preview-identity",
    "bearerToken": {"valueFromEnv": "MOKEQL_PREVIEW_LOOKUP_TOKEN"}
  }
}
```

Pin the resource that the scopes apply to. List every allowed default
role and all scopes required for that role. Include the [protected MCP
read and role scopes](mcp-oauth.md) for MCP. This policy cannot grant
roles or override frontend checks. The operator still needs a signed
`mokeql:preview` scope on the real token.

Give the endpoint its own read-only bearer credential. Supply the token
alone in the named environment variable when binding. Rebind on rotation.
The [API source rules](metadata/entitlement-provider.md#api-example)
apply, including the case-sensitive `MOKEQL_` prefix, HTTPS, literal and
resolved address checks and optional `endpoint.allowPrivateAddresses`.
No caller credentials, proxies, redirects or retries. Restrict issuer
logs because request bodies identify users.

## Wire contract

The engine sends one JSON POST per subject. `userId` is the opaque JWT
subject, as in the entitlement API. The endpoint is dedicated to the
configured resource.

```json
{"issuer":"directory","userId":"reader-a"}
```

Return HTTP 200 with one uncompressed JSON object. Return 404 for an
unknown subject. A successful reply for the example binding looks like this.

```json
{
  "issuer": "directory",
  "userId": "reader-a",
  "tenant": "north",
  "active": true,
  "defaultRole": "analyst",
  "resource": "reports",
  "scopes": ["mokeql:read", "reports:read"],
  "x-mokeql-user-id": "employee-7"
}
```

Supply the trusted string `x-mokeql-user-id` that the issuer would map
for this identity. It cannot replace the subject. If ordinary authentication
for this deployment omits that mapping, keep preview off. Never invent
a Session variable for the preview. Do not send arbitrary
session variables, tokens, group memberships or entitlement lists.

All fields are required. Match issuer, subject, tenant, resource and role
exactly. Only an active identity can pass. Scopes are distinct,
case-sensitive OAuth scope tokens. Empty lists, combined tokens in one
element, `offline_access`, missing required scopes, extra fields,
duplicate keys, trailing input and multiple matches deny. The reply must
fit in 65,536 bytes, including whitespace. The lookup gets at most 500 ms
including connection, transfer and validation, shortened to the time
remaining on the preview attempt. Any error denies without partial output,
retry or reuse of prior evidence.
