---
status: accepted
---

# Keep MCP working sets as private, bounded snapshots

An MCP client can save a query result once and read it in pages without
rerunning the query or loading every row into context. Paul approved
[both stores](https://github.com/pyowell/mokeql/issues/42) on Dec 5, 2026.
This is the working-set part of the [revised Phase 6 map](https://github.com/pyowell/mokeql/issues/1).

**Paul, Dec 13, 2026** accepted [five decisions](https://github.com/pyowell/mokeql/issues/239#issuecomment-7687162271).

1. A set expires after 15 minutes. Each read resets the clock. The client can drop it explicitly.
2. Enforce strict row and byte limits per set and quotas per principal. Refuse new sets over the node memory cap. Never evict. Size these limits by measurement against [spec 02](../spec/02-north-star-and-latency-budget.md#high-concurrency).
3. Only the creating principal with the same role and session variables may read. Drop **all** sets on metadata reload or a permission change.
4. Use opaque cursors. A page defaults to 100 rows and holds at most 1,000.
5. Keep small sets in memory. Above the threshold use a temp table in the source database if the connector supports it. Otherwise return a clear error.

**Paul, Dec 14, 2026** settled [transport, owner lifetime and routing](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898).

1. Working sets are HTTP `/mcp` only. [Stdio](../mcp-stdio.md) has no verified
   identity. A future stdio identity needs its own ticket.
2. Drop the set immediately when its owning token or session ends or is revoked.
3. Route later reads back to the node that owns the set.

The decisions above are accepted. The following design proposes how to
enforce them for [Phase 6](https://github.com/pyowell/mokeql/issues/239).
No implementation or size default ships with this decision.

## Enabling working sets

Propose an explicit list of eligible roles in McpConfig. An empty or absent
list, or **any unset required limit** (including the storage threshold),
disables working sets. To turn them off, remove the list and reload. That
retires existing sets and removes the tools. The result-cache kill switch
`MOKEQL_CACHE=off` leaves working sets enabled if configured.

On HTTP in both discovery modes include `create_working_set` and `drop_working_set`
in `tools/list` only for an enabled role with a visible eligible query and
a verified principal with a supported token or session lifetime. Never
advertise or dispatch these tools or resources on stdio. Enforce the same
checks on direct calls. Prebuild variants
by eligibility, separately from write grants, and distinguish them in
catalog sharing keys and validators. Eligible clients pay for two extra
tool descriptions. Other lists gain no tokens. When disabled, install
no working-set module or additional request checks.

## One interface for both stores

A **working set** is the complete, immutable sequence of output rows from
one authorized model query, in the order returned. Give each row an ordinal
at creation, including duplicates. Later inserts, deletes and changes to
source order cannot move page boundaries. The snapshot can outlive changes
to the data. Never re-filter stored rows. Even a row filter that depends on
current data can go stale. For example, a project assignment changed by
an ordinary write may hide a row on a fresh query while the snapshot still
shows it. If such changes must revoke visibility immediately, require a
permission-change signal or exclude the query.

The working-set module exposes create, read page and drop to the
[MCP frontend](0016-crates-mcp-shape.md). It owns the binding, clock,
reservations and cursor checks. Only the private storage adapters know
how to retain rows, read an ordinal range and release it. Exercise both
through the same interface with a controllable clock.

- **Create.** Call `create_working_set` with a visible `query_<model>` or
  single-model compact `query` and its arguments. Reuse the compiled tool,
  guardrails, planner, row filters and field permissions ([spec 12](../spec/12-permissions.md)).
  Reject other tools, including recursive creates. A page size never raises
  the query's row limit. Publish a fresh handle only after complete success.
- **Read.** `resources/read` takes `mokeql://working-set/{handle}` or the
  returned continuation URI with `?cursor={cursor}`. Its JSON text contains
  `rows` and `nextUri` (null at the end). An empty set has one empty page.
  No handle, row, count or cursor enters a shared per-role catalog, ETag
  or list. [ADR 0025](0025-screen-only-mcp-context-prose.md) screens
  context prose. Rows are permission-filtered query output.
- **Drop.** `drop_working_set` takes the original URI. Apply the same checks
  as a read and retire the whole set, including every continuation.

These operations manage scratch data only. [Read-only MCP v1](https://github.com/pyowell/mokeql/issues/39)
and [ADR 0006](0006-mcp-frontend-inside-the-engine.md) still exclude
procedures and mutations. No caller can supply SQL, a table name or rows
to write, change source data, or invoke a write through the compact tool.

## Authorization on every operation

Reuse [the verified principal](https://github.com/pyowell/mokeql/issues/258)
from [ADR 0030](0030-selective-mcp-writes.md), including the
[issuer namespace check](https://github.com/pyowell/mokeql/pull/272).
Both HTTP paths already supply the exact issuer and subject through
`Identity::principal()` ([As built: principal and journal](0030/as-built/258-principal-and-journal.md)).
A fixed role or user variable cannot identify the caller. HTTP noAuth is
ineligible. Write grants and the write journal are independent.

On create, **every page including retries**, and drop, authenticate again
and apply the [mandatory entitlement stage](0031-mandatory-entitlement-stage.md)
before using the handle, even on a verified-token cache hit. Preserve
OAuth audience, scope and role checks. With a provider, merge its typed
`x-mokeql-*` values last, overriding caller inputs. Without one the stage
adds no grants. Deny failed resolution. Never use the creator's stored
permissions to answer a request.

Require the creating principal, the same resolved role and **all** final
typed session variables unchanged. Compare a keyed digest of a canonical,
length-delimited encoding with sorted map keys, ordered arrays and distinct
missing and null values. Check the owning token or session and metadata
version separately. Never retain bearer credentials. A handle or cursor
alone grants nothing. A change to the creator's entitlements breaks the
binding and drops the set. Treat it as a permission change and retire all
sets. A foreign caller or a caller choosing another role cannot cause
invalidation simply by presenting a mismatched binding.

## Owner lifetime and immediate drop

The **owner credential** is the verified token used to create a set or,
for session authentication, a trusted issuer-scoped login session. Bind a
keyed digest of its unique marker and any enclosing login session. Carry
these and their hard deadlines from authentication on hits and misses.
Reuse the token marker ([As built: entitlement stage](0031/as-built/259-entitlement-stage.md))
where present. Supplying lifetime and revocation context to the MCP handler
is new work. Under the proposed binding two live tokens may share grants
without sharing sets.

| Event | When access ends |
|---|---|
| Token or session expiry | At the earliest verified expiry, including JWT `exp`, without clock-skew grace. Check on use and schedule retirement even without traffic. Reading cannot extend this deadline. |
| Logout, session close or revocation | At the authority's effective close or revocation of the owning token or login session. Require an authenticated signal identifying the affected owner before the change takes effect. Retire all sets bound to that owner. Closing a TCP connection, ending a POST or losing a cache entry does not close a login session. |
| Permission change or successful metadata reload | Retire **all** sets across both stores and all principals at publication, including on an identical reload. A failed reload keeps the active version. |

Check authoritative owner status at create admission and again at
publication, including after restart or reassignment. Require either a
live check coordinated with revocation or a synchronized view of all
effective revocations. Reject replay of a revoked but unexpired token
even when verification and entitlement caches both hit. A new owner
node must catch up before admitting creates.

Immediate means zero grace. Serialize revocation with create, page commit
and renewal. Invalidate handles and all cursors before acknowledging the
event. A racing old create cannot publish, and an uncommitted page cannot
return rows or renew. Bytes already sent cannot be recalled. Reclaim rows
and leases promptly, keeping them charged until freed. Do not wait for
the next request, cache refresh or cleanup sweep.

[The per-user cache](https://github.com/pyowell/mokeql/issues/261) has a
fixed 30-second default TTL (30–60 seconds), two recognized markers for
one current grant list and no per-user purge endpoint. Even zero storage
can share an in-flight fill ([As built: entitlement cache](0031/as-built/261-entitlement-cache.md)).
A marker change, eviction or TTL expiry proves neither logout nor revocation.
Allow a stage hit only while the owner is live and the grants belong to the
current metadata version. Never use a hit as proof of liveness.

If coordination is lost, refuse operations until current state is proven.
A disconnected node must reconcile missed events or discard its sets
before serving again.

### For Paul to confirm

These proposed restrictions implement immediate drop. Paul has decided
the lifetime and transport rules above.

1. **Eligible authentication.** Require a verified principal, a unique
   owner marker, hard expiry and authoritative liveness. No current mode
   supplies the whole contract. Should we exclude plain engine-verified
   JWTs (including OAuth) with only `exp` until revocation and applicable
   logout signals exist? A webhook likewise needs those guarantees and
   a trusted expiry beyond its optional marker. HTTP noAuth and stdio have
   no verified principal.
2. **Token refresh.** Should we bind a set to the original token even
   across refresh? Under this proposal a refreshed token cannot read or
   drop the set. The set expires no later than the original token. If the
   client discards a still-live token, orphaned sets consume the principal's
   quota until retirement. Revoking the original token drops them immediately.
3. **Entitlement sources.** Should we exclude today's database-model and
   API sources until they can signal permission changes before they take
   effect? TTL alone permits stale reads. Deployments without a provider
   and those using immutable file grants updated at coordinated reload
   could meet this requirement.

## Owner-node routing

The **owner node** is the process that admits the create. [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898)
requires subsequent reads to reach it. We propose authenticated owner-node
routing for deployments with more than one node.

Only for working-set create, read and drop, the entry engine uses a hash of the verified issuer and subject to select an owner from a shared node list and forwards remote calls over mutual TLS, while any non-owner destination returns `-32603` for reads or `WORKING_SET_UNAVAILABLE` for tools.

The balancer can send requests to any entry node. Execute locally if it is
the owner. Otherwise forward once over a mutually authenticated channel
with the verified request context bound to the operation. The destination
recomputes ownership and checks authorization before accessing any handle.
Never redirect the client or serve a local substitute. All nodes use the
same ordered membership and hash function. Routing creates by principal
keeps a single quota across roles, credentials and connections.

Bind the opaque handle to a fresh process incarnation. Check the binding
at the owner on every use. Never trust a client-supplied node address.
Draining, restarting, losing or replacing the owner retires its sets.
Fence the previous owner before reassignment. A replacement must never
serve an old handle, recreate it from a query or reuse another caller's
lease. Return the [missing-set error](#mcp-errors) and let the client
create a fresh snapshot. Temporary unreachability gives an unavailable
error without extending the deadline.

This is a bounded exception to [ADR 0020](0020-session-and-cache-model-for-high-concurrency.md),
section 1 and open question 7. Only explicit working-set operations need
affinity. Count owner indexes, reservations and principal counters against
the node cap. Remove counters with the last reservation. No per-connection
map, protocol session or extra routing on ordinary requests. H5's
round-robin workload remains unchanged.

## Cursors, expiry and invalidation

A **metadata version** is the [generation](../metadata-reload.md#when-a-change-takes-effect)
published by one process. Its counter restarts with the process. Bind a
set to the owner's version. Equal counters on two nodes prove nothing
about their permissions.

An **invalidation epoch** is a sequence number advanced on every successful
reload or permission change. One node can track it locally. Multiple nodes
would have to share it.
Before publication stop old operations from committing, retire all sets
and fence stale entitlement entries and outstanding fills. Admit work
only when entry and owner can prove their local versions correspond to
the same current epoch. Otherwise fail closed. Cluster coordination for
epochs, membership changes and fencing is unscoped. Until it exists, enable
working sets only on a single node.

A **handle** is a fresh, unpredictable identifier, never reused. A **cursor**
is a versioned, base64url-encoded authenticated ciphertext with a fresh
nonce. Seal the handle, next ordinal, page size, metadata version and epoch,
authenticating the principal binding and URI handle as associated data.
Verify before using the ordinal. No raw identity, offset or database
locator is exposed. The client holds the cursor. The server keeps no
per-page map. A valid retry reads the same rows. A cursor has exactly
the live set's deadline, so renewal also extends earlier cursors.

Start a monotonic 15-minute idle deadline at publication. At page commit
atomically recheck the binding, owner's lifetime, metadata version,
epoch and deadline. Reset idle expiry from each successful read including the last
page. Failed reads and discovery never renew. At or past either deadline
the set is gone. A read at minute 14 moves idle expiry to minute 29, but
if the token expires at minute 17 the set ends at minute 17.

## Quotas and store choice

All row, byte, count, lease and threshold defaults below are **TBD by measurement**.
Count top-level rows and the UTF-8 bytes of their compact JSON array,
including framing and nested values, identically in both stores.

| Scope | Enforced bound |
|---|---|
| Set | Reject on either row or byte overflow, even for a single wide row. Never truncate. |
| Principal (fleet-wide) | One owner bounds concurrent set count, total rows and total logical bytes across both stores. Even empty sets consume a slot. |
| Node | Bound actual reserved memory for rows, indexes, handles, bindings, quotas, expiry, temp descriptors, staging, pages and pending cleanup across metadata versions. |

Reserve atomically before allocating, growing a buffer or acquiring a
lease. Charge concurrent creates as they grow, including transient copies.
Bound source reads and serialization before buffering a response. Refuse
a path that cannot enforce the bound. Preserve space for reads and cleanup
within the cap. On failure or cancellation unwind unpublished work. Never
evict or relocate a published set under pressure or let a reload double the cap.
A temp table still pays the logical quotas and all resident costs.

At or below the measured byte threshold use memory. On crossing it, move
the bounded prefix and stream the remainder to a private temp table
through the **source connector**. Preserve the authorized output and
ordinals. Only spill if every selected field and relationship comes from
that same connector. For a cross-connector result over the threshold,
discard the partial create and return `WORKING_SET_TEMP_UNSUPPORTED`.
No unbounded memory fallback, persistent staging table or direct database
connection from the engine.

| Connector | Temp-table contract |
|---|---|
| PostgreSQL | The [prebuilt v0.2 connector image](../../docker-compose.yaml#L168-L169) needs a new release. Implement the lease in the Rust `ndc-postgres` connector source, then pin a qualified image here. Require explicit create, ordered page, renew and drop support in [NDC capabilities](../../crates/metadata-resolve/src/stages/data_connectors/types.rs) and the [query client](../../crates/execute/src/ndc/client.rs). Until then refuse temp storage. |
| SQL Server | Unsupported while [adoption is deferred](0024-defer-sql-server-verification.md). A verified read establishes no temp-table support. |
| Custom and other NDC connectors | Unsupported unless that connector advertises and passes the same isolation, expiry and cleanup tests. Database support alone is insufficient. |

The connector generates private names and returns an internal opaque
lease. For connection-local tables, pin a dedicated database connection
for that lease. Bound leases separately from send permits
([As built: connector limits](0020/as-built/213-connector-limits.md)).
Never lend a dirty connection to another caller. Renew on successful
page reads, with the engine deadline authoritative. Drop on release,
expiry, invalidation or cancellation of an unpublished create. Cancelling
a read before it commits leaves the set and deadline unchanged in either
store. The connector must reclaim orphans on lease timeout after a crash.
If cleanup fails, discard the connection or quarantine it for bounded
retries. A lost lease invalidates the set.

### MCP errors

Follow the [existing MCP error split](../../crates/mcp/src/lib.rs).
For a known tool return HTTP 200 with `isError: true` and one text block
starting with the stable code and a safe explanation.

| Code | Meaning and recovery |
|---|---|
| `WORKING_SET_PRINCIPAL_REQUIRED` | Creation needs a verified principal. Authenticate with a supported identity. |
| `WORKING_SET_LIFETIME_UNSUPPORTED` | Cannot verify lifetime or coordinate revocation. Use an eligible authentication and entitlement source. |
| `WORKING_SET_PAGE_SIZE` | Supply an integer from 1 through 1,000 or omit it. |
| `WORKING_SET_TOO_LARGE` | Row or byte limit exceeded. Narrow the query. |
| `WORKING_SET_QUOTA` | Principal quota reached. Drop a set or wait for expiry. |
| `WORKING_SET_CAPACITY` | Node reservation or connector lease unavailable. Retry later. |
| `WORKING_SET_TEMP_UNSUPPORTED` | This result needs a temp table the connector cannot provide. Request fewer rows or fields. |
| `WORKING_SET_NOT_FOUND` | Drop cannot access the set. No existence or ownership detail. |
| `WORKING_SET_UNAVAILABLE` | Misrouted request or unavailable owner or store. No partial result. |

For `resources/read`, return JSON-RPC `-32602` (“Working set not found. Create a new set.”) for
unknown, expired, dropped, invalidated or inaccessible sets and tampered
or mismatched cursors. Use `-32603` (“Working set unavailable”) for a
misrouted request, temporarily unreachable owner, unverifiable epoch or internal
store failure. After owner restart, drain or lease loss the handle is gone
(`-32602`). Never echo a URI in an error or distinguish a foreign handle
from an absent one. Transport auth failures and overload
(HTTP 503, `Retry-After`, `-32001`) keep their
existing meanings ([As built: admission control](0020/as-built/164-admission-control.md)).

## Result caching, audit and metrics

Bypass the result cache for creation including the source query, pages
and drop. Never share handles through a decoded call or a coalesced
creation. Data writes and result-cache tag clears leave snapshots unchanged.
Reload and permission invalidation always win. Send `Cache-Control: private, no-store`.
Ordinary result caching remains opt-in by model under [ADR 0008](0008-caching-is-opt-in-and-guarded.md)
and [ADR 0028](0028-cache-policy-v1-subset.md), keyed on role, every session
variable, forwarded headers and the verified principal on provider-backed
routes, with private responses, leak tests,
no errors or partial results and bypass on `MOKEQL_CACHE=off`.

When [access audit](https://github.com/pyowell/mokeql/issues/263) is
enabled, preserve its protected journal and `hit`, `fill` or `denied`
entitlement outcome ([As built: access audit](0031/as-built/263-access-audit.md)).
Keep the sorted, qualified model tags including relationship and permission
dependencies with the snapshot. Resolve tags for authorized pages and drops
through the handle. A stage denial before resolution has no tags. Wait for
durable acknowledgement before connector dispatch or serving data. Fail
closed on journal failure and recheck liveness after the wait. A successful
lookup alone says nothing about page delivery.

Keep [bounded HTTP audit](https://github.com/pyowell/mokeql/issues/214)
to [one redacted outcome](../audit.md) per request when enabled, including
denials, tool errors, resource errors and cancellations. No stdio records.
Exclude rows, arguments, principal IDs, variables, headers (including
`Mcp-Name`), URIs, cursors, leases and raw connector errors from ordinary logs, traces and metrics.
Count live sets, reserved bytes, leases, refusals, expiry, drops,
invalidations and cleanup failures. Measure create, page and drop latency
by store and bounded outcome. No identifier labels or role names on
`/metrics` by default ([As built: opt-in role labels](0020/as-built/236-metrics-role-labels.md)).

## Size measurement plan

**Not yet run.** Use one of our CI/benchmark sandboxes (type `large`), isolated for the
[Rust latency harness](0013-latency-harness-is-our-own-rust-load-generator.md).
Record revision, release flags, allocator, CPU placement, connector versions,
pool bounds, seed and warm-up. Keep fixtures and offered load fixed.
Alternate paired runs in both orders. Run the **same binary against itself**
with identical inputs to measure noise, then with ordinary queries versus
explicit saves and reads. Separately pair ordinary traffic on the candidate
against main to detect any cost to non-users. Report client-observed
end-to-end p50 and p99 per operation, paired ratios and spread. Keep the
3% `iai_tier1` gate unchanged.

1. **Connections.** Use the [open-loop workload](../../crates/latency-harness/workloads/fleet.json)
   on one node with distinct synthetic JWT subjects, ten skewed roles and
   varying filters. Add authorized [Chinook MCP twins](../../crates/latency-harness/workloads/mcp_twins.json)
   for spec 02's 80/20 mix. Measure zero connections, idle sessions and rated
   load with zero sets, then repeat with fixed set occupancy. Measure
   H3 RSS and live heap separately for HTTP/1.1 and HTTP/2 before and after
   the measured interval ([As built: memory per idle session](0020/as-built/167-memory-per-session.md)). Hold
   occupancy constant when differencing session costs. Report socket memory
   separately. Check both the spec's single-user and the harness's light-step
   comparisons ([As built: flatness against the light step](0020/as-built/168-flatness-against-the-light-step.md)).
2. **Sets.** Sweep empty sets, narrow IDs, tracks, albums with artists,
   nested rows and synthetic wide UTF-8 strings. Vary row count and width
   independently. Measure logical bytes, live heap, peak RSS and retained
   RSS after cleanup. Difference against matched runs with no sets and
   divide by live count. Separate fixed overhead per principal, per set,
   per row and peak create/page scratch. For sizing, assume one principal
   per session and 10% holding sets concurrently. This workload assumption
   gives no admission guarantee. Compare
   with 0%, 1% and 100% attempting to hold sets and with one principal
   creating many sets. Report the admitted share and refusals separately.
   Exercise default and maximum pages, concurrent creates,
   renewals, expiry, explicit drops, owner loss, revocation and reload through
   multiple TTLs. Compare provider hits and fills with access audit off and on.
   Include owner indexes and tags in the memory charge.
3. **Stores.** For each capable connector compare identical rows in both
   adapters around candidate thresholds. Time temp-table create, first and
   subsequent reads, renew and drop. Record lease occupancy, database space,
   cleanup lag and impact on ordinary queries. For unsupported connectors
   verify the refusal and zero retained allocations. Report missing support
   as unmeasured. Separate backend saturation and infrastructure failures
   from engine failures ([As built: load-generator failures](0020/as-built/184-time-wait-cap-and-load-generator-failures.md)).
4. **Derive limits.** Start with the node memory envelope less peak
   non-set use at rated load, including warm caches and reload overlap.
   Reserve measured overload, allocator and run-to-run headroom. Sweep
   caps below that remainder and retain only those preserving spec 02's
   capacity, latency, memory and recovery targets. Fit the worst observed
   row and byte costs plus fixed costs and scratch within that cap. Choose
   the memory threshold at the measured safe crossover with temp storage.
   Bound rows and bytes independently by the largest tested combinations
   safe even at both limits together. Divide usable capacity among measured
   concurrent active principals, test skew and bound each principal's set
   count, rows and bytes so one cannot consume the node. Validate simultaneous
   maxima and one-over refusals without losing any existing set. Publish
   no default where evidence is missing.
5. **Project to 500,000 sessions.** If one sandbox cannot demonstrate that
   scale, multiply measured incremental bytes per session by 500,000 for
   each protocol. At measured per-node capacity add fixed node costs and
   the full working-set cap once per node, including uneven owner load.
   Report remaining headroom and assumptions separately from observations.
   This extrapolates memory only. It cannot establish H1 latency or H5
   scaling. Fleet confirmation is awaiting Paul's approval.

## Options considered

- Rerunning the query with an offset can skip or duplicate rows after a write.
  Snapshot ordinals keep retries stable.
- Sharing by role and variables leaks results between distinct principals.
  A bearer URI alone has the same problem if copied.
- An evicting result cache can lose a live set between pages. Refusal leaves
  previously issued handles usable.
- A temp table for every set spends scarce leases on small results.
  Memory alone makes large results compete with connected sessions.

## Proposed build tickets

Proposals only. Filing awaits Paul's approval.

| Title | Scope | Blocked by | Done when |
|---|---|---|---|
| A. Carry owner lifetime | Reuse the verified principal already built in [#258](https://github.com/pyowell/mokeql/issues/258). Carry trusted token or session markers, expiry and revocation signals to HTTP MCP. | This ADR | Missing identity or lifecycle support fails closed. Replaying a revoked token with both caches warm fails even after reassignment. |
| B. Bound the owner-node store | Enforce quotas, owner routing, expiry, immediate retirement and metadata version checks under test limits. | A | Misroutes fail closed. Concurrent creates respect one principal quota. Revocation, logout, reload, restart and drain prevent stale reads and late publication. |
| C. Qualify temp storage | Implement lease support in the Rust `ndc-postgres` connector project and qualify the image here. | B | Ordered pages match memory, revoked and orphaned leases are reclaimed and unsupported sources refuse. |
| D. Expose private HTTP pages | Wire discovery, create, read, drop, mandatory entitlements, access audit and cache bypass. | B, C | Both HTTP eras pass cursor, isolation, revocation and audit tests. Stdio never lists or accepts working sets. |
| E. Measure and set defaults | Run the single-sandbox plan for both stores and ordinary traffic. It excludes the routed hop, misroutes and the recreate burst after owner loss. | D | Paired p50/p99, headroom and refusal tests justify each limit. Unproven limits stay unset. |

## Notes as built

- [As built: working-set owner lifetime](0029/as-built/295-owner-lifetime.md)
- [As built: bounded owner-node working-set store](0029/as-built/296-owner-node-store.md)
- [As built: working-set temp storage qualification](0029/as-built/297-temp-storage-qualification.md)
- [As built: SQL Server connector and its NDC 0.1 limits](0029/as-built/311-sqlserver.md)
- [As built: vendored Postgres connector](0029/as-built/297-vendored-postgres-connector.md)
- [As built: private HTTP working-set pages](0029/as-built/298-http-working-set-pages.md)
- [As built: single-node working-set measurements and defaults](0029/as-built/299-working-set-defaults.md)
