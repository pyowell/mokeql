# As built: opt-in access audit

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#263](https://github.com/pyowell/mokeql/issues/263)

## Defaults for Paul to confirm

- Leave access auditing off unless a provider declares `accessAudit`.
- Record UTC Unix milliseconds, metadata generation, issuer and opaque
  subject, keyed digest, sorted qualified models, outcome and a bounded
  reason on denial. The [operator reference](../../../access-audit.md)
  defines the exact format, nulls and redaction rules.
- Use a separate file pair with the [write journal's protections](../../0030/as-built/258-principal-and-journal.md).
  This keeps high-volume reads out of write recovery and preserves the
  write schema, failure counter, mandatory policy and file locks.
- Fail closed on journal failure. Leave rotation and retention to the
  operator. There is no automatic expiry.

## Where the decision is recorded

Binding selects the ordinary cache or an
[audited resolver](../../../../crates/engine/src/state/entitlements/audit.rs).
The ordinary cache specializes its observer to a no-op. The access-only
HTTP middleware is installed at route construction. Neither result cache
entries nor Sessions carry audit state. The existing metric exporter
serves both configurations. No new labels or counters are emitted.

A denial goes straight to the journal. In particular, a lookup that
begins after retirement records `reload`. As in [ticket C](261-entitlement-cache.md),
a read already in the source may finish on the old generation. The ADR's
statement about in-flight reads does not cover the 403 for a request
still awaiting admission or authentication when its cache retires.

For an HTTP success, a request-local slot holds the redacted record
until the Session and operation are known. The middleware resolves model
tags before result reuse or connector dispatch. This duplicates some
frontend work on the audited path. It covers result hits without storing
per-user tags or requiring a fresh connector plan. GraphQL uses normalized
IR usage, MCP uses role-visible decoded calls and JSON:API uses its
typed query. Effective permission predicates contribute their relationship
targets. WebSocket initialization has no operation. Operations and
subscription polls scope their request to the authorization recheck.
A stage outcome is independent of later session, operation or connector errors.

The [access writer](../../../../crates/engine/src/write_journal/access.rs)
uses a bounded queue and acknowledges each request after both syncs.
A weak registry allows overlapping generations to revalidate the same
locked file pair through its worker. It permits at most 32 live pairs.
A random key per live writer makes guessing low-cardinality entitlement
sets from archived digests harder. Digests can still correlate equal grants
within that lifetime. Restrict access to both files.

## Paired request latency on boat

Run `cargo test --release --locked -p engine --test access_audit paired_access_latency -- --ignored --nocapture`.
Three loopback listeners in one release binary serve the same GraphQL
`{ __typename }` request with a verified JWT and a one-row file source.
Each uses a persistent client connection. Rotate the first arm every
round, warm 100 requests and time 2,000 per arm from client send through
the entire response body. Verify every result and all 2,100 access lines.
This measures a warm entitlement hit with no data connector. The audited
arm includes operation resolution and both file syncs.

The initial run overlapped compilation. Off measured 195/518 µs at
p50/p99, on 6,757/15,003 µs and the second off control 236/531 µs.
