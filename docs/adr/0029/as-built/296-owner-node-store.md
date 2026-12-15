# As built: bounded owner-node working-set store

[ADR 0029](../../0029-mcp-working-sets.md) · [#296](https://github.com/pyowell/mokeql/issues/296)

The [store](../../../../crates/engine/src/mcp_route/owner/store.rs)
is internal to the engine. No current route starts it. Ordinary requests
gain no allocation, branch or lookup. MCP v1 stays read-only and stdio
has no working sets. Ticket D owns HTTP discovery and dispatch, source
query limits, authorization, audit, cache bypass and cursor handling.

## Single-node lifetime

Start one store for the process with explicit limits and a trusted membership
list containing exactly the local node once. Missing limits, unknown
membership, duplicate members, a second node or the wrong destination
fail closed. There is no discovery or forwarding. A membership change
permanently drains this store. Independent deployments cannot detect
one another.

Capture the store generation for the local node and metadata version
**before** resolving entitlements. Carry it across waits. It includes a
random incarnation and a local invalidation epoch. At each successful
reload, including an identical reload, or before a permission change
takes effect, call `invalidate` with the published metadata version and current membership.
This increments the epoch and drops every snapshot and reservation
under the commit lock. A failed reload makes no call. Drain is permanent.
A restarted owner has a fresh incarnation even at the same version.

Use [A's HTTP credential](295-owner-lifetime.md) and the final Session.
The principal, original token and enclosing login must match. A keyed
digest covers the role and typed variables with sorted object keys and
ordered arrays. A failed binding check leaves the original set intact.
The authority must still signal loss, even with both caches warm.

The store serializes admission, publication, read commit, drop and
invalidation. The lifetime fence orders commits against revocation
and logout. The read callback selects a slice of the compact array.
Finish I/O first and never re-enter the store or authority in that
callback. Recheck both deadlines after copying the selected bytes and
before delivery. Only successful reads renew the 15-minute
monotonic idle deadline. The credential's earlier expiry always wins.
One background task waits for owner loss and the nearest idle deadline.
Access checks and quota admission enforce retirement immediately even
before that task runs.

## Reservations

`begin` reserves a slot and the two bytes of an empty array. Append
one authorized row at a time. The serializer writes into a bounded
slice, counting UTF-8, brackets, commas and nested values. A failed
append discards the entire reservation. Cancellation releases it too.
Only `publish` returns a handle. Above the memory threshold, refuse
with a temp-storage error pending ticket C.

The bounded slot vector doubles as the owner index. Compute count,
rows and logical bytes across live and pending entries for the same
verified issuer and subject under one lock. Different tokens and roles
share that quota. No separate principal records survive cleanup. A full
node refuses creates without evicting sets. Reload retains one budget.

## Defaults for Paul to confirm

- Leave production sizes unset until ticket E measures them. Only
  [tests](../../../../crates/engine/src/mcp_route/owner/store/tests.rs)
  supply limits. The provisional reservation model charges twice the
  memory threshold per slot (snapshot and page), both descriptors and
  4 KiB for owner state, expiry and allocation overhead.
  A page retains its permit until
  released, even across reload. Reserve the store size plus 1 KiB
  for shared bookkeeping and 1/16 of the node budget for sorting
  borrowed keys. These estimates still need RSS measurements.
- Should one user's entitlement change retire only that principal's sets?
  Keep the conservative global epoch for now. A trusted change signal
  must fence outstanding entitlement work. A TTL or cache hit cannot
  establish freshness.
- For the deferred multi-node ticket, which node authenticates and runs
  the entitlement stage, entry or owner? Does the bearer token cross
  the forwarded hop? Both questions remain open.
