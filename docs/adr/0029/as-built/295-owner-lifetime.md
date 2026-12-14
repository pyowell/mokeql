# As built: working-set owner lifetime

[ADR 0029](../../0029-mcp-working-sets.md) · [#295](https://github.com/pyowell/mokeql/issues/295)

## Existing signals

Both [ordinary HTTP](../../../../crates/engine/src/middleware.rs#L192) and
[OAuth](../../../../crates/engine/src/mcp_route/oauth.rs#L157) put `Identity`
in request extensions. Its [verified issuer and subject](../../0030/as-built/258-principal-and-journal.md#authentication)
identify the principal across credentials. HTTP noAuth and stdio lack a
verified principal.

- [JWT verification](../../../../crates/auth/hasura-authn-jwt/src/jwt.rs#L727)
  allows skew for ordinary requests. OAuth requires `exp > now`.
  [`Verified`](../../../../crates/auth/hasura-authn-jwt/src/jwt.rs#L513)
  omits the hard expiry. The [verification cache](../../../../crates/auth/hasura-authn-jwt/src/verified_token_cache.rs#L413)
  caps its own deadline at the earlier of `exp` and its maximum lifetime.
- [Ordinary JWT](../../../../crates/auth/hasura-authn/src/lib.rs#L986)
  and [OAuth](../../../../crates/auth/hasura-authn/src/lib.rs#L126) compute a
  [full-token SHA-256 marker](../../../../crates/auth/hasura-authn-jwt/src/auth.rs#L61)
  on verification hits and misses for the configured entitlement stage.
  [Webhooks](../../../../crates/auth/hasura-authn-webhook/src/webhook.rs#L431)
  can supply an optional `x-mokeql-token-marker` but no trusted expiry.
- The [entitlement cache](../../0031/as-built/261-entitlement-cache.md#authorization-and-invalidation)
  can [share one grant list across two markers](../../../../crates/engine/src/state/entitlements/cache.rs#L220).
  Neither cache establishes
  [owner liveness](../../0029-mcp-working-sets.md#owner-lifetime-and-immediate-drop).
  No built-in auth mode supplies the [HTTP MCP handler](../../../../crates/engine/src/mcp_route.rs#L125)
  with coordinated logout or revocation signals.

## HTTP owner credential

The [opt-in POST route](../../../../crates/engine/src/mcp_route/owner.rs)
accepts a trusted single-node authority. The handler gets an optional
`Credential` request extension alongside the resolved Session. Absence
makes the request ineligible for working sets. The ordinary route installs
no owner layer. Stdio has no route to this extension.

- On ordinary HTTP, the verified issuer identifies one configured JWT
  mode, including alternatives. `authenticated_jwt` extracts bytes from
  the unchanged headers of that same request. It requires prior verification.
  On protected HTTP, capture the marker
  and expiry from the verified bearer before discarding it. Preserve
  audience, scope and role checks on both cache hits and misses.
- Use the entitlement stage's full-token marker. The stage consumes it
  during lookup, so when both are enabled the owner layer computes the
  same digest again with `token_digest`. This keeps the shared verification
  cache, authentication result and ordinary request path unchanged.
- Read the hard deadline from the same signed payload on the opt-in
  path only. Use the earlier of JWT `exp`, the authority's token deadline
  and any enclosing login deadline. Check wall time and cap the wait
  with a monotonic deadline. There is no expiry leeway.
- Look up the verified principal and full-token digest on **every**
  request. The authority must supply a synchronized view of effective
  revocations, including the enclosing login marker and signal where
  applicable. Unknown credentials and a replacement still catching up
  get no lifetime. The engine retains no bearer or per-session registry.
- `same_owner` compares the principal and a keyed digest of the fixed-size
  token and optional login markers. Each mount gets a fresh key. Ticket B
  must separately check the final role, typed variables and metadata version.
  Recheck the stored lifetime with `while_live` at admission and each
  publication, page commit or renewal. Do I/O before the short synchronous
  commit. Closing a signal waits for an active commit and fences later ones.
  The authority must close outstanding signals before acknowledging
  revocation, logout or loss of coordination.
- Await `ended` for idle retirement even without traffic. Dropping the
  authority's sender also ends access. Ending an HTTP request, losing a
  connection or evicting either cache does nothing to the signal. Ticket B
  owns reclamation and quotas. This ticket adds no store, tools or routing
  between nodes.

The [HTTP tests](../../../../crates/engine/tests/mcp_owner.rs) replace
the route while retaining the two warm caches and the authority. Replaying
the revoked token still reaches the ordinary handler with no credential.
The [OAuth test](../../../../crates/engine/tests/mcp_oauth.rs) checks
scope enforcement and removal of the bearer header.

## Defaults for Paul to confirm

- Should any current mode qualify with only a hard expiry? Leave all
  current modes ineligible. A plain JWT, including OAuth, needs an
  authoritative revocation and logout source in addition to `exp`.
  A webhook marker alone also falls short. Only tests supply an authority.
- Should refresh transfer ownership? Bind to the original token. A
  replacement cannot read or drop its sets. Orphans count against the
  principal's quota until idle expiry or loss of the original credential,
  whichever comes first.
