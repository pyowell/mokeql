# As built: release approval, reload and emergency rollback

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#287](https://github.com/pyowell/mokeql/issues/287) · [Management design](280-management-path-design.md#validate-before-publication)

## What publication proves

The [review CLI](286-release-validate-and-diff.md), HTTP and stdio startup,
and Unix reload share [one digest and file index builder](../../../../crates/engine/src/state/entitlements/release/publication.rs).
It hashes the original metadata buffer before reload changes connector
fragments. The provider index comes from the same bounded read used in
the digest. Binding consumes that index even if the path has since changed.
An empty index is distinct from an unreviewed load. Removing the provider
still requires a match on the new metadata.

A pin mismatch stops the candidate before provider credentials, source
probes or live audit files are opened. The [reload worker](../../../../crates/engine/bin/engine/reload.rs)
retains the active generation and increments the existing failure counter.
No digest, membership, probe case or approval path appears in the refusal.
Successful HTTP startup and publication identify a match without printing
the digest. The deployer keeps the exact digest and evidence in protected
receipts and serializes changes while checking each process. The engine
does not authenticate reviewers, detect replay of a previously approved
pair or protect against a deployer that can replace both inputs.

The [rollback procedure](../../../metadata/release-review.md#emergency-rollback)
uses a fresh process. The deployer first isolates traffic and terminates
old readers. Ordinary reload deliberately retains old permissions on
failure, which makes it unsafe as an emergency isolation mechanism.
The replacement requires the prior pin and repeats the CLI's uncached
visibility and source probes on the restored policy before binding live
routes. A failed probe leaves no listener. There is no timer or approval
lookup on requests. Live source changes survive metadata rollback.

## Defaults for Paul to confirm

- Should the engine or deployer enforce the match, and how should approval
  arrive? The engine reads a separate, protected digest file named by
  `MOKEQL_APPROVED_RELEASE_FILE`. Without that setting ordinary loads keep
  today's behavior, with no hashing. Emergency restart requires approval.
- Should coverage extend to startup authentication, listener policy and
  the client CA? G1's release digest is unchanged. Its proposed separate
  deployment digest for issuer, audience, key versions or public fingerprints,
  listener policy and CA fingerprints remains open. Review these separately.
- Does independent review count toward five minutes? Count from the
  rollback decision, including review and verification. Use the original
  UTC timestamp across attempts and cap remaining time with a monotonic
  [deadline](../../../../crates/engine/bin/engine/rollback.rs). A missing reviewer,
  late result or failed verification leaves traffic blocked. The deployer
  owns the external fence, the final live checks and the alert.
