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
- Fail closed on journal failure. [Online rotation](282-access-audit-rotation.md)
  is automatic. Retention stays with the operator.

## Where the decision is recorded

Binding selects the ordinary cache or an
[audited resolver](../../../../crates/engine/src/state/entitlements/audit.rs).
The ordinary cache specializes its observer to a no-op. The access-only
HTTP middleware is installed at route construction. Neither result cache
entries nor Sessions carry audit state. The existing metric exporter
serves both configurations. See [availability](281-access-audit-availability.md)
for the audited writer's health metrics.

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
typed query. Model filters and effective model and Command argument
presets contribute their relationship targets. Compact MCP queries follow
nested object fields to resolve each relationship. WebSocket initialization
has no operation. Operations and subscription polls scope their request
to the authorization recheck.
A stage outcome is independent of later session, operation or connector errors.

The [access writer](../../../../crates/engine/src/write_journal/access.rs)
uses a bounded queue and acknowledges each request after both syncs.
A weak registry allows overlapping generations to revalidate the same
locked file pair. Reload checks a snapshot of the open segment and the
latest seal, then rechecks the live files. [Recovery](281-access-audit-availability.md)
uses backoff and a verified trial append.
The registry permits at most 32 live pairs.
A random key per live writer makes guessing low-cardinality entitlement
sets from archived digests harder. Digests can still correlate equal grants
within that lifetime. Restrict access to both files.

## Paired request latency on boat

Run `RUSTFLAGS="-Clinker-features=-lld" cargo test --release --locked -p engine --test access_audit paired_access_latency -- --ignored --nocapture`.
The table reports client-observed **p50 / p99 in microseconds** for
the rebased implementation `5f0811894` on boat. No other
build or benchmark was running in the sandbox during the latency test.

| Workload | Off | On | Second off control |
| --- | ---: | ---: | ---: |
| GraphQL `__typename` | 43.5 / 96.1 | 590.3 / 1126.4 | 48.5 / 103.6 |
| GraphQL `notes { id }` | 111.3 / 204.3 | 774.0 / 1222.1 | 117.2 / 207.1 |
| MCP `query_notes` | 79.5 / 127.1 | 659.2 / 1026.8 | 89.2 / 133.5 |

Three loopback listeners in one release binary use a verified JWT, a
one-row file source and persistent HTTP connections. Each round rotates
the starting listener. After 100 warmups, each arm times 2,000 requests
from client send through the entire response body. The test checks each
reply and all 2,100 access lines per workload. The two model reads go
through a synthetic local NDC connector. The first row isolates a warm
entitlement hit without a connector. The on arm includes operation
resolution and both syncs.

These figures describe warm, serial requests on this storage. They do
not measure production disks, concurrent load or the Chinook workload.
The second off arm checks same-binary variation. The on path is sensitive to disk
and machine load. Before rebasing, a separate idle sandbox measured
158 / 376 µs off, 1,594 / 5,074 µs on and 166 / 379 µs for the control on
GraphQL `__typename`. An earlier run during compilation measured
195 / 518 µs off, 6,757 / 15,003 µs on and 236 / 531 µs for its control.
Compare paired arms within a run. The machines and builds differed.

## Instruction gate

The unmodified `cargo xtask bench-gate` passed on boat comparing
`1045dcbe9` with `5f0811894`. All 136 baseline cases and 138 head cases
were nonzero. The largest increase was 1.041% in `iai_coalesce` against
the 3% limit. The largest Tier 1 increase was 163,553 to 163,716
instructions (+0.100%). MCP tools/list held at 8,191 and 4,869 (legacy).
Uncovered MCP went from 239,328 to 239,764 (+0.182%). With audit off,
the file source went from 90,201 to 90,251 (+0.055%), the model source
from 202,505 to 202,608 (+0.051%) and the API source from 184,176 to
184,268 (+0.050%). The two added audit-on cases measured 99,298
instructions for a hit and 105,603 for a fill. Both freeze the
maintenance clock and drain the JWT cache before measurement.
