# As built: entitlement stage after authentication

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#259](https://github.com/pyowell/mokeql/issues/259)

## Where the stage runs

[Authentication](../../../../crates/auth/) accepts one `EntitlementStage`
on the resolved auth configuration. The [test adapter](../../../../crates/engine/tests/entitlements/fixture.rs)
implements `EntitlementResolver`. The resolver receives the
[verified principal](../../0030/as-built/258-principal-and-journal.md),
optional token marker and metadata generation supplied at installation.
Only the test and benchmark attach a provider. Without one, a branch skips
the stage, including marker extraction and hashing.

- [GraphQL and explain](../../../../crates/engine/src/routes.rs),
  [JSON:API](../../../../crates/engine/src/routes/jsonapi.rs) and
  [ordinary MCP](../../../../crates/engine/src/mcp_route.rs) share
  [authentication middleware](../../../../crates/engine/src/middleware.rs).
  Both primary and alternative modes resolve before Session construction.
- [Protected MCP](../../../../crates/engine/src/mcp_route/oauth.rs) enters
  after resource-bound verification on every POST, including discovery.
  Origin, credential stripping, allowed roles and scopes still apply.
- [WebSocket init](../../../../crates/graphql/graphql-ws/src/protocol/init.rs)
  binds the verified principal alongside the existing Session and headers
  when configured. [Operations and subscription fetches](../../../../crates/graphql/graphql-ws/src/protocol/subscribe.rs)
  reauthenticate and compare the principal and entire Session. Denial or
  a changed binding closes the connection with 4403 before reuse.
- [Stdio](../../../../crates/engine/bin/engine/mcp_stdio.rs) keeps its
  fixed Session without a provider. With one, it authenticates each message
  and exits on denial before writing a reply. HTTP noAuth and stdio lack
  a verified principal pending [#239](https://github.com/pyowell/mokeql/issues/239).

## Trusted values

Engine-verified JWTs use SHA-256 of the full token after verification, on
hits, misses and with the [verification cache](../../0020/as-built/156-verified-token-cache.md)
off. Its policy-specific lookup key would distinguish the same token on
different routes. Webhooks may return a trusted `x-mokeql-token-marker`
or omit it. Tokenless paths have no marker. Neither the marker nor the
principal enters the Session. See the [migration guide](../../../auth.md)
for the claim allowlist and hook contract. Loading a namespace emits a
warning about discarded claims. Trace mappings cannot export the user ID,
principal, marker or provider targets.

`FailurePolicy::Deny` is the default and only supported policy. Resolution
must supply every declared target, with no extra or null values. Targets
must be unique, normalized `x-mokeql-*` names outside identity, marker, role
and trace mappings. Trusted variables override role and client input, even
under emulation. The [planner](../../../../crates/plan/src/query/permissions.rs)
continues to cast JSON arrays element by element. An empty list is distinct
from a missing variable.

[Route tests](../../../../crates/engine/tests/entitlements.rs) and
[protected MCP tests](../../../../crates/engine/tests/mcp_oauth.rs) exercise
the same stage as the [instruction bench](../../../../crates/engine/benches/iai_entitlements.rs).
Its hit and miss cases refer to JWT verification. The [verifier bench](../../../../crates/auth/hasura-authn-jwt/benches/iai_jwt_verify.rs)
also measures the digest separately from provider resolution. [Tickets B and C](../../0031-mandatory-entitlement-stage.md#proposed-build-tickets)
own sources, type and size checks, caching, result-key isolation, generation
publication and production enablement.
