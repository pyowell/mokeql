# Entitlement access audit

This optional journal records decisions by the [entitlement provider](metadata/entitlement-provider.md).
Use it to investigate which principal received which effective grants and
which models the operation referenced. A successful lookup does not establish
that a connector ran, that a particular row was read or that the request succeeded.

## Enable or disable

The audit is **off by default**. Add this member inside the existing
`EntitlementProvider` v1 `definition` and reload metadata to enable it.

```json
{
  "accessAudit": {
    "journal": "/var/lib/mokeql/access.jsonl",
    "checkpoint": "/var/lib/mokeql-checkpoints/access.bin"
  }
}
```

Provision **two distinct empty files per process** first. Use durable Unix
storage, mode 0600, the effective user of the server as owner, private
parent directories and no links. Both paths must be absolute. Protect the
checkpoint independently, ideally on separate storage. A party that can
rewrite both files can rewrite history. Only trusted operators should
control these paths or read the files. Subjects and model names are sensitive.

Remove the entire member and reload to disable. Null, unknown fields and
incomplete configurations are errors. Startup and reload validate the
files, locks and history. Reusing the same paths on reload revalidates the
pair under its existing locks. A rejected candidate leaves the prior
generation in service. A damaged active journal continues to deny access.

The [HTTP audit and mandatory write journal](audit.md) have separate
configuration and formats. Never reuse their files. Access auditing
does not enable writes or change write recovery.

## Read a record

The journal contains one JSON object per line. Field names are exhaustive.

| Field | Meaning |
| --- | --- |
| `timestamp_ms` | UTC Unix milliseconds at the entitlement decision |
| `metadata_version` | Metadata generation that resolved this lookup |
| `principal` | Verified `issuer` and opaque `subject`, or null if the stage received no verified principal |
| `digest` | 64 lowercase hex characters for the resolved typed map, or null on denial |
| `models` | Sorted, unique `subgraph:Model` names, including relationship and permission dependencies |
| `outcome` | `hit` for entitlement cache reuse, `fill` for a successful miss including shared or unstored fills, or `denied` |
| `reason` | Present only on denial, from the table below |

| Reason | Meaning |
| --- | --- |
| `source_failure` | Missing, malformed, timed out or unavailable source result |
| `cap` | No available fill or waiter slot |
| `cancelled` | The leader was cancelled while this lookup waited |
| `reload` | Lookup started on a retired generation |
| `too_large` | Per-user size or entry limit exceeded |
| `policy` | Invalid identity or binding |

The digest is keyed BLAKE3 over compact JSON with sorted session variable
names, typed scalar values and original list order. A random 256-bit key
lives only in the active writer. Compare digests within that writer's
lifetime, including overlapping reloads using the same pair. Reopening
after shutdown creates a new key. No raw grants, tokens, token markers,
roles, query text, request variables, rows, error strings or keys are logged.

An entitlement denial happens before operation resolution and has an empty
model list. Authentication failures before the stage produce no record.
Discovery, WebSocket initialization and requests that never yield an
operation also have empty lists. Operations and subscription rechecks use
the resolved model names, including when a result cache serves the reply.
The entitlement outcome is independent of the result cache outcome.

## Durability and retention

The server waits for the append before serving a result or dispatching a
model request. It checks file identity, ownership, permissions and length,
appends and syncs the line, then appends and syncs its 32-byte BLAKE3
checksum including the newline. The client sees a generic denial if the
append fails. A timed-out append may complete later.

### Defaults for Paul to confirm

- **Admission.** A 16 KiB line limit, a 256-entry queue and at most 16
  outstanding appends per verified issuer and subject. Missing principals
  share one limit. Denials count too. Disconnecting does not free a slot
  while the writer still owns the work. Exceeding a limit denies only that
  request. Several principals together can exhaust the queue.
- **Retry.** A failed write, failed file validation or two-second append
  timeout makes the writer unhealthy. Requests fail closed. After 100 ms
  the next request can try one real append. Each failed trial doubles the
  delay up to 30 seconds. Concurrent requests are denied during the trial.
  A successful reload of the same pair permits an immediate trial. Only a
  successful verified append restores health and resets the delay. There
  are no synthetic entries or retries of a denied request. Without traffic
  the writer stays unhealthy until a request tests it.
- **Repair.** At startup or after a write fault, the writer verifies the
  complete checkpoints in order under both file locks. It can discard
  one unfinished final line or one complete final line without a complete
  checkpoint. A partial checksum must match the start of that line's hash.
  The writer warns, truncates and syncs the checkpoint first, then truncates
  and syncs the journal. It never generates missing checksums. A bad full
  checkpoint, missing committed data or multiple extra lines require
  operator investigation. A live writer also rejects loss of a previously
  observed checkpoint. After a restart, deleting the last checkpoint can
  look like an interrupted append. Protect the checkpoint independently.
- **Signals.** With the audit enabled, `/metrics` exposes the following
  values for the live pair. Counters appear on first use and survive a
  same-pair reload. Warnings report entry into the unhealthy state,
  recovery and tail repair. They include no file paths or identities.

| Metric | Meaning |
| --- | --- |
| `mokeql_access_audit_state{state}` | Gauge, 1 for the current state and 0 for the other, `healthy` or `unhealthy` |
| `mokeql_access_audit_transitions_total{state,reason}` | Changes to unhealthy for `write`, `timeout` or `validation`, or healthy for `verified` |
| `mokeql_access_audit_denials_total{reason}` | Append refusals for `backoff`, `write`, `timeout`, `oversized`, `queue` or `principal_cap`. An ordinary entitlement denial that was recorded successfully does not increment this counter. |

### Operator response

There is no automatic rotation or expiry. Monitor file growth, available
space and time to scan the entire history (30-second deadline). Set a
retention period for both files and keep archives private. Stop the writer
before rotating, preserve both files together and provision a fresh pair.
Never truncate or replace a live file. If the writer stays unhealthy, check
free space, permissions and storage latency. If validation fails, stop the
writer, preserve the pair, verify complete lines against checkpoints in
order on private copies and investigate gaps before restarting.
