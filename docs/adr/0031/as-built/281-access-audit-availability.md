# As built: access audit availability

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#281](https://github.com/pyowell/mokeql/issues/281)

The [access writer](../../../../crates/engine/src/write_journal/access.rs)
used to exit after a failed append. The sender also latched shut after an
acknowledgement timeout, even if the worker later completed both syncs.
Overlapping metadata generations reused the same failed sender.

## Defaults for Paul to confirm

- Keep the two-second deadline. After a fault deny for 100 ms, then let
  one request try a real append. Double the delay on each failed trial,
  up to 30 seconds. A validated same-pair reload allows an immediate trial.
  Recovery requires a verified append. The rejected request stays denied.
- Limit queued and writing records to 16 per issuer and subject, including
  entitlement denials. All missing identities share one allowance. Keep
  the 256-element queue. A principal can still contribute to saturation
  alongside others, and slow storage can still affect all callers.
- On the access pair only, warn and discard one incomplete append after
  verifying all complete checkpoints. See the
  [operator reference](../../../access-audit.md#defaults-for-paul-to-confirm)
  for the exact accepted tails and the checkpoint trust assumption.
- Expose `mokeql_access_audit_state`, `mokeql_access_audit_transitions_total`
  and `mokeql_access_audit_denials_total` only for an audited provider.
  The only labels are state and fixed reason classes. A bounded diagnostic
  channel keeps stderr off the request path. A stalled reader can lose
  warnings, so monitor the counters too.

## Concurrency and recovery

[Health](../../../../crates/engine/src/write_journal/access/health.rs)
belongs to the locked pair. Its mutex covers admission, completion and
metrics. The worker owns the files and releases each principal's slot on
completion, including after client cancellation. Empty counts are removed.
An epoch fences queued work and late completions across failures. A late
sync can leave a valid record but cannot restore health. A stuck syscall
keeps both locks. No competing writer takes over.

After a write or validation error the worker rechecks the open pair and
the archive head. A live writer remembers its committed lengths and refuses
rollback. [Storage](../../../../crates/engine/src/write_journal/storage.rs)
truncates and syncs a partial checksum before removing the uncommitted
line, so another crash between those steps is recoverable. A full checksum
must verify. The ADR 0030 writer retains its separate timeout, intent and
receipt recovery rules. [Online rotation](282-access-audit-rotation.md)
bounds foreground scans and adds a counter for successful tail repairs.

## Verification

Failure injection blocks the worker before a write, advances the deadline
and retry clocks independently and returns storage-full errors, including
after writing a partial line. Restart tests check the preserved bytes and
the next checksum. A real engine test asserts warning text and health
across reload. The subscription test holds each connector fetch until it
has counted the initialization, operation and one record per poll, including
polls that return unchanged rows.

## Measurement

Use the [paired client latency test](263-access-audit.md#paired-request-latency-on-boat)
on each revision. Rotate among audit off, audit on and a second off listener
in the same release binary. The PR reports client p50 and p99 for all three
arms and the unmodified instruction gate against the merge base. The
ordinary resolver and unaudited routes have no new work.
