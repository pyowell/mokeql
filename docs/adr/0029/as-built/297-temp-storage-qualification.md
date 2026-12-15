# As built: working-set temp storage qualification

[ADR 0029](../../0029-mcp-working-sets.md) · [#297](https://github.com/pyowell/mokeql/issues/297)

## Scope

The [owner store](../../../../crates/engine/src/mcp_route/owner/store.rs)
is still internal, single-node and off by default. No route starts it.
Ordinary NDC queries, authentication, discovery and stdio have no new work.
There is **no qualified production connector**. The external Rust
`ndc-postgres` lease implementation, release, image pin and qualification
remain open for Paul. The v0.2 Compose service uses the mutable
`dev-main` tag. The checked-in PostgreSQL capability response lacks the
extension. Tests cover that fixture and the query client's refusal even
with an advertised extension. They do not run the image.

## Source contract

At qualification, supply the distinct source clients for all selected
fields and relationships, the resolved NDC version and the source's raw
capabilities response. The standard NDC types discard unknown extensions.
The [query client](../../../../crates/execute/src/ndc/client/leases.rs)
requires exactly one source, NDC v0.2, all four object markers below and a
qualified client implementation for that source. No metadata value can
install a client. Missing or mixed provenance, v0.1, SQL Server and
unqualified connectors are memory-only.

```json
{
  "version": "0.2.0",
  "capabilities": {
    "query": {
      "working_sets": {
        "create": {},
        "ordered_page": {},
        "renew": {},
        "drop": {}
      }
    }
  }
}
```

This is a proposed extension for connector qualification. The external
release must implement and demonstrate the following behavior.

- Create a private temp table with a connector-generated name and opaque
  lease. Pin its connection. Take the compact authorized prefix, then
  accept each remaining row at its exact zero-based ordinal as part of
  create. Preserve duplicates, nested output, field order and UTF-8 bytes.
  Never accept client SQL or reuse a dirty connection.
- Read an immutable half-open ordinal range into a bounded compact JSON
  array. A retry returns identical bytes. Never rerun the source query,
  coalesce calls, or cache the result. Deny a lost lease permanently.
- Prepare renewal without extending the lease. Return a nonblocking
  commit operation that can run under the owner fence. Discarding it
  leaves the old timeout intact. A connector that cannot guarantee this
  remains ineligible. The connector timeout reclaims orphans independently.
  Recheck ownership, generation and deadlines after I/O.
  The engine resets its 15-minute idle deadline only at page commit.
  The owner's hard deadline still wins.
- Drop fences further use immediately, including racing operations.
  Owner loss or retirement cancels both in-flight and queued sends.
  Arrange nonblocking cleanup on cancellation, failed creation, explicit
  drop, owner loss, invalidation, expiry or drain. Retain the lease permit
  through cleanup, even after cancellation before acknowledgement.
  Discard the connection or quarantine it for bounded retries if cleanup
  fails. Bound individual sends separately using the NDC send limit.
- Keep locators and raw errors inside the adapter. No leases, rows,
  cursors, URIs or raw errors in ordinary logs, traces or metrics.

## Store behavior

The [spill path](../../../../crates/engine/src/mcp_route/owner/store/temp.rs)
uses the same owner, role, typed session binding, generation, row and
compact-byte quotas as memory. The threshold is inclusive. An unsupported
spill aborts the create with `TempUnsupported`
(`WORKING_SET_TEMP_UNSUPPORTED`). Exhausted reservations or failed
upload return `Capacity` (`WORKING_SET_CAPACITY`). Lease loss or renewal
failure retires the handle and returns `NotFound` (resource error
`-32602`). Ticket D owns HTTP error mapping and selection provenance.

A separate node lease limit bounds pending creates and cleanup. When
enabled, reserve up to one set-sized page per slot and one set-sized
staging row plus a prefix and overhead per lease. Independent staging
permits keep in-flight buffers charged across retirement. These conservative
bounds need ticket E's measurements. No production sizes ship here.

The [fake connector](../../../../crates/engine/src/mcp_route/owner/store/tests/temp.rs)
lives only in engine unit tests. The dev dependency enables the
`test-leases` client adapter. Its 16-minute timeout deliberately exceeds
engine idle expiry to test which deadline wins. Real qualification must
repeat ordering, isolation, saturation, cancellation, expiry, crash and
cleanup tests against the released image before enabling its client.

## Defaults for Paul to confirm

Should database-model and API entitlement sources be eligible to back
working sets? Keep both ineligible for **both** stores until they can
signal permission changes before they take effect. Only no provider or
immutable file grants with coordinated reload qualify. Switching to an
ineligible provider drains the store. Ticket D must fence the entire
permission change interval, including any same-version change.
