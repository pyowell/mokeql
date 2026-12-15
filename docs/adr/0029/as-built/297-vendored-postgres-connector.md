# As built: vendored Postgres connector for working sets

[ADR 0029](../../0029-mcp-working-sets.md) · [#297](https://github.com/pyowell/mokeql/issues/297) · [engine contract](297-temp-storage-qualification.md) · [deployer guide](../../../postgres-connector.md)

Paul chose vendoring on December 15, 2026. This completes the single-node
connector implementation. The engine store is still internal. No route,
metadata setting, preview, cache or stdio operation enables it. The existing
query client alone still refuses temp storage. No image was published or
pinned in Compose.

## Defaults for Paul to confirm

- Import v3.1.1 at `05d2ddd3d556404c042d7b2933cf0a0fdc803c5f` under
  [connectors/postgres](../../../../connectors/postgres/). The nested Cargo
  workspace keeps its lockfile, Rust 1.99.1, Axum 0.8 and NDC models 0.2.16
  separate from the engine's Rust 1.94.1, Axum 0.7 and NDC models 0.2.12.
  [MOKEQL_PATCHES.md](../../../../MOKEQL_PATCHES.md) lists the import and modifications.
- Ship the local binaries as `mokeql-postgres` and `mokeql-postgres-cli`.
  Keep serve, schema printing and health checks. Run SDK development tests
  through Cargo. The guide lists the proposed MOKEQL environment names.
  The server validates only `x-mokeql-ndc-version` for protocol negotiation.
  The pre-existing engine transport exception in [#16](../../0003/as-built/16-auth-mode-and-connector-name-headers.md)
  remains a separate decision. Its version header is ignored here.
- No production quotas or lease lifetime. Require all six fields of
  `MOKEQL_LEASE_LIMITS` and an operator-owned `MOKEQL_LEASE_DIR`. Reject
  named and dynamic connections. Allow 1–86,400 seconds and bound I/O at
  five seconds. Sweep every quarter of the deadline, at most 30 seconds apart.
  Engine idle expiry remains 15 minutes and the credential deadline always wins.
- Use a private Unix socket, one stream and one dedicated Postgres session
  per lease. Use the fixed name `pg_temp.mokeql_rows` inside each private
  namespace. On startup take the directory lock, sweep a stale socket
  and verify temporary table creation and timeouts. Postgres discards the
  tables on disconnect and enforces an idle timeout if a connection remains
  half open. No persistent registry, catalog deletes or pooled sessions.
- Use a separate path-filtered [boat job](../../../../.github/workflows/postgres-connector.yml).
  The engine's `postgres-leases` feature is off by default. The service tests
  also belong to `NEEDS_SERVICES`. The instruction gate is unchanged.

## Protocol and lifetime

Only a single operator-paired source can qualify. The [adapter](../../../../crates/execute/src/ndc/client/leases/postgres.rs)
uses the existing raw v0.2 capability probe. A Unix stream is the opaque
lease. The first frame is the compact array prefix. Each frame has a
big-endian u32 byte length. The reply is the u32 timeout in seconds.
`A` takes a u32 ordinal and one framed row. `P` takes two u32 bounds and
returns a framed array. The first page seals the upload. Store row bytes
as bytea to preserve key order, duplicate rows and UTF-8. Count brackets
and commas against the byte quota. Reserve the complete frame before
buffering it and parse the prefix one row at a time. The enabled store
reserves a set-sized worker buffer per lease and a second page per reader
for replies in transit. These reservations survive caller cancellation.
Count all in-flight leases against
the connector limit independently of per-URL engine send permits.

`R` probes the pinned session and returns `+` without extending it.
Only the owner-fenced commit can signal the I/O task to send `C`.
Dropping the prepared renewal sends `-`. The server checks the session
again before acknowledging a commit. Append and commit acknowledge
with `+`. The adapter keeps the earlier deadline until acknowledgment.
A lost acknowledgment permanently invalidates the local lease. A crash
after local commit can lose the snapshot even if that page succeeded.
The task never retries or reconnects. Revocation, cancellation and drop
fence locally and close the stream, retaining the permit until EOF or
bounded disposal. No locators, request values or errors appear in lease
telemetry.

## Qualification

Run `.github/boat/run cargo xtask postgres-connector`. It runs upstream's
workspace tests with the Postgres feature and PostGIS 16, compares an
ordinary query to the Compose control, then drives the internal owner store
and the real adapter. The tests compare memory bytes and retries, reject
foreign owners, check quota refusals, and count pinned sessions through
drop, revocation, reload, failed renewal, forced process death and idle
expiry. The unconfigured and stock servers both refuse a real spill.

**Open for Paul.** Database-model and API entitlement sources remain
ineligible for either store until permission changes can be fenced.
HTTP discovery and authorization wiring belong to D. Sizing belongs to E.
