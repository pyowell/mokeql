# As built: reviewed operator grants and revocation

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#289](https://github.com/pyowell/mokeql/issues/289) · [Management design](280-management-path-design.md#operator-grants)

## Review

The [operator guide](../../../operator-grants.md) defines v1. An operator
grant names one exact principal, one frontend, a tenant and enumerated
target subjects in that issuer. The grant cannot establish identity.
The target is selected before the issuer lookup, so overlapping targets
for one operator and frontend are ambiguous even across tenants.

The offline `release grant-diff` command validates the candidate and
compares it with the base. The base may contain expired grants to allow
removal. A changed grant needs a new ID. Review compares adjacent versions.
Deployment history owns uniqueness across removals and restarts.
The [release digest](../../../../crates/engine/src/state/entitlements/release/publication.rs)
covers the same bounded buffer that supplied the grants. Only private
review output includes digests. Ordinary failures expose fixed classes.

## G4 handoff

Preview stays off. The [internal publisher](../../../../crates/engine/src/state/entitlements/release/operator_grants/runtime.rs)
has no production caller. Ordinary startup, metadata reload and requests
never construct or consult it. G4 should own one publisher per pinned
issuer and expected tenant outside the metadata generation.

- Serialize changes with admission. Pass the authenticated reviewer from
  the trusted deployment channel and the independent grant pin to
  `OperatorGrants::reload`. It cancels old attempts before file I/O and
  stays closed on failure. It requires an exact reviewer issuer match
  against the deployment pin, even for an empty file, and rejects any
  operator in the candidate as reviewer. The deployment process authenticates approval,
  verifies the base and prevents replay of an old file and its old pin.
- Call `begin` afresh for the verified operator, frontend and target on
  every attempt. Copy `evidence()` into the protected intent with the
  requested pair. After durable intent verify both identities with
  [G8](290-trusted-issuer-lookup.md) using the grant tenant. Keep the
  metadata version, token and journal checks from the [design](280-management-path-design.md#bind-two-independent-permission-checks).
- Race pending work against `cancelled()`. Use `dispatch` and consuming
  `release` for the final synchronous handoffs. Both hold a watch read
  lock across the expiry and publication check and the handoff. Keep I/O
  and awaits outside the lock. A receiver retains its initial version even
  if the same bytes are later reapproved. A stale attempt cannot hand off
  a result, even if work wins the race with the cancellation signal.

The rollback test exercises G2's approval and probes on restored provider
bytes, checks the pending attempt and fresh admissions, then reconstructs
the publisher from the separate grant inputs. Replaying old grants against
the current pin fails.

## Defaults for Paul to confirm

- Should expiry and a ticket be mandatory? Require both and include them
  in attempt evidence. G4 must pass them to the protected journal. Check
  UTC time and cap the grant lifetime with a monotonic deadline. Allow
  at most 24 hours from validation to expiry. An unexpired file and pin
  can be replayed after restart unless the deployer checks revision history.
- Should a rejected reload preserve the old grants? Cancel pending attempts
  and deny new attempts until a successful reload. Reject the whole file
  on reload or restart if even one grant has expired.
- Use one issuer and tenant per file and cap it at 65,536 bytes. Keep
  review output to digests and counts. Require a private source diff.
  The [character policy](../../../operator-grants.md#defaults-for-paul-to-confirm)
  permits literal provider-prefixed subjects and rejects invisible formatting.
- Should grant reload follow the metadata version? Keep it separate so
  revocation leaves ordinary entitlement caches and WebSockets alone.
- How should a single-tenant issuer prove tenant membership? Require an
  explicit expected tenant and exact issuer evidence for both principals
  as in G8. Deny when either is missing.
