# As built: private preview listener and two Sessions

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#291](https://github.com/pyowell/mokeql/issues/291) · [Management design](280-management-path-design.md) · [Operator guide](../../../preview-listener.md)

The [private listener](../../../../crates/engine/src/state/entitlements/preview/deployment.rs)
requires the default-off `private-preview` Cargo feature and explicit
configuration on a Unix HTTP process. Public routes, middleware,
discovery, metrics and stdio have no preview branch. Failure to bind the
private socket leaves the public listener running. The existing locked
tokio-rustls dependency supplies native TLS for this socket. It uses the
workspace's current classical ring provider. The hybrid target in ADR
0022 remains open for this hop. No additional package or license is needed.

The [gateway](../../../../crates/engine/src/state/entitlements/preview/gateway.rs)
requires the authenticated TLS leaf, an exact signed operator principal,
scope and grant for the frontend and enumerated target. Only the target
subject comes from the body. After durable intent G8 checks both principals
and their grant tenant. The operator enters the ordinary audited entitlement
stage with the digest of the verified token. Its cache can lag by one TTL.
The target enters an independent resolver with storage off and no marker
only after the verified pair is durable. Its Session contains its own
attested identity, role and provider variables. It cannot write an
access record.

G2 passes the digest and index from the reviewed buffers directly into
the preview generation. A reload first retires this generation and
cancels pending work. Only successful public publication can enable the
replacement. While installed, the listener vetoes a public audience
validation downgrade before publication, even if the new metadata has
no provider. One G3 journal, one G7 publisher and the admission budget
live across generations. The grant and generation read locks cover
synchronous dispatch and release, with token and grant expiry checks.
Changing the files alone does not publish them. Storage faults deny,
and interrupted work uses G3 cancellation and recovery. A pre-intent
disconnect or timeout charges the refusal window. Issuer, source and
work timeouts after intent produce protected timeout outcomes.

G5 owns both read intersections, request details, CLI and result labels.
Until then both paths end in a journalled policy denial after successful
Session construction. Tests supply a deferred read through the same
interface to check dispatch, outcome acknowledgement and release.
G6 owns end-to-end rollout and cost qualification.

## Defaults for Paul to confirm

- Bind the certificate to the operator or record it? Do both. A reviewed
  leaf SHA-256 maps to one subject under the pinned issuer. This prevents
  mixing one operator's certificate with another's token. Keep the
  fingerprint, ticket and grant expiry in every protected attempt phase.
  Rotation requires deployment coordination. The token itself need not
  carry a certificate confirmation claim.
- Give preview its own audience? Require one distinct HTTPS resource for
  both paths. Reject arrays, overlapping audiences and deployments with
  optional public audience validation. Require the issuer's default
  operator role to equal the selected signed role. Reject browser Origins
  and caller identity headers outright.
- Default off. When configured, default to loopback port 9443. Allow
  loopback, private IPv4 and unique-local IPv6 binds and peers. Use TLS
  1.3, mandatory CRLs, no resumption, 16 connections, three seconds for
  handshake and eight seconds for one HTTP/1 request and reply. Limit
  HTTP headers to 32 with a 16 KiB buffer. Cap each configuration
  document, request body and buffered reply at 64 KiB.
- Two simultaneous requests before authentication, no queue. After
  grants, admit ten starts per rolling minute across both paths. Return
  429 on overload. Work gets five seconds with G8's 500 ms and any
  shorter provider deadline. G3 records ten early refusals per fixed
  minute then one anonymous summary. Throttles can consume attribution
  slots. Keep the operator access schema unchanged. Correlation by
  principal, version and time can be ambiguous.
- Use SIGUSR1 for independent grant replacement. Keep all other listener
  configuration fixed until restart. A separate deployment digest is
  still open. Protect source-side logs and journal readers. A compromised
  deployer could change pins, review evidence or client trust.
- No new metric names or public series. Keep G3's proposed writer
  metrics internal and diagnostics fixed. Only protected records carry
  principals and certificate evidence.
