# Preparing authentication for entitlements

[ADR 0031](adr/0031-mandatory-entitlement-stage.md) separates the signed
identity from server-side permissions. Configure an
[entitlement provider](metadata/entitlement-provider.md) to require
[principal-based resolution](learn.md#principals-and-entitlements).
Without a provider, existing JWT mappings, webhook responses, fixed roles
and MCP catalogs keep their current behavior.

## Migrate a JWT configuration

1. Pin the issuer and issue a signed, stable string `sub`. Keep audience,
   expiry and [OAuth scope](mcp-oauth.md) checks in place.
2. In every primary and alternative JWT mode, keep `x-mokeql-default-role`,
   `x-mokeql-allowed-roles`, the optional `x-mokeql-role` selector and, if
   needed, a single string `x-mokeql-user-id`. The ID variable cannot replace
   the verified issuer and subject.
3. Move membership lists out of tokens. For example, remove
   `x-mokeql-projects` from `claimsConfig.locations` and supply it from the
   provider. Keep the filter's variable name. Enable `json_session_variables`
   for arrays. Remove trace mappings for provider targets,
   `x-mokeql-user-id`, `x-mokeql-principal` and the token marker.
4. Attaching a provider rejects other explicit mappings at load. For JSON
   and stringified namespaces the names are known only after verification.
   A load warning explains that the stage discards other custom claims
   before Session and trace mapping.

## Webhook and local identity

See [Trial entitlement filters with a trusted webhook](guides/entitlements-webhook-pilot.md) for a GraphQL example and migration to a provider.
For either webhook format, set `principalIssuer` in the webhook configuration.
It must differ from every JWT issuer. Return `x-mokeql-principal` with a
`subject` only. An optional response `issuer` must match the configured value.
Without a configured issuer the hook cannot establish a principal.

A hook can also return the exact response field `x-mokeql-token-marker`, an
opaque, nonblank string of up to 512 UTF-8 bytes without control characters.
Change it when the token changes. Omit it if unavailable. Never echo client
headers into either field. A configured stage rejects client marker headers
before forwarding to the hook and discards explicit webhook baggage. It
rejects variable aliases for either reserved response field.

With a provider, a missing principal or failed or incomplete resolution
denies the request. HTTP noAuth and [stdio](mcp-stdio.md) have no trusted
principal yet. A static user ID or `--role` cannot authorize either path.
