# As built: online access audit rotation

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#282](https://github.com/pyowell/mokeql/issues/282)

## Defaults for Paul to confirm

Seal before the next record would take the open journal past 4 MiB, or
when opening a full segment. Keep every sealed segment. Retire a whole
chain by switching pairs on reload. See the [operator procedure](../../../access-audit.md#online-rotation-and-retention)
for upgrades and storage requirements.

The head records the archive inode, committed length and Unix ctime.
Device numbers can change across mounts. The writer ignores a legacy
`dev` field in the head and still compares the device and inode of
each live descriptor with its path. A ctime mismatch at startup or
during operation keeps the writer unhealthy until a full chain pass
verifies the captured prefix, the stamp is rechecked and a trial append
succeeds. A different inode still requires investigation.

## Segment format

Keep the configured log and checkpoint locked for the writer's lifetime.
Their open records and 32-byte checksums have the [existing format](281-access-audit-availability.md).
Pack sealed segments into one append-only file beside the log. This keeps
the number of file lookups independent of journal age.

Each frame contains an unsigned 64-bit little-endian payload length,
the preceding frame's 32-byte BLAKE3 digest (all zero for the first)
and exactly that many JSONL bytes. Hash the entire frame, including
both header fields. The independently protected head beside the checkpoint
pins the final digest, frame offset and archive file identity, change
time and length. Replacing both sides can hide rollback, as with the
original pair.

## Crash recovery

The same worker serializes appends and rotation. It verifies the open
bytes against their checkpoints before publishing a copy intent. It
continues an exact prefix. If a partial frame has different bytes,
it discards only that uncommitted suffix after verifying the source,
intent and any prior chain, then recopies the frame. A mismatched
full-length frame is refused. It syncs the archive
and directory before publishing a durable instruction to clear the open
pair. Only then can it clear and sync each file and publish the ready
head. Each head replacement uses a private file, sync, atomic rename and
directory sync. A failure at any step enters the existing health and
backoff path. Never replay the request that triggered a failure.

## Verification scope

The foreground reads the head, latest frame and open pair. Tests count
frame reads on the worker separately from the verification thread.
Startup, same-pair reload and recovery trigger an unthrottled background
pass when earlier frames exist, with at most one pass per writer.
The pass covers the prefix captured when it started. There is no
periodic pass. Without another trigger, silent damage or a same-tick
edit in an older frame can go undetected indefinitely.
The [write journal](../../0030/as-built/258-principal-and-journal.md)
keeps its original full scan and receipt recovery.

**Metric for Paul to confirm.** The unlabelled
`mokeql_access_audit_tail_repairs_total` counts successful tail repairs,
including startup. Like the other counters it survives same-pair reload.

## Measurements

Release builds with the same 128-byte records. Timed one load and one
same-pair reload per size after bulk generation. The old reader used
one log and a 32-byte checkpoint per record. The new reader used full
sealed segments with an empty open pair. Times exclude fixture generation
and completion of background verification. They include the foreground
verification of the newest frame. The samples describe warm storage
with an empty open segment. The 794 ms startup on `0039c584c` was
observed on a different machine. Its cause was not isolated.

| JSONL | Previous load / reload (ms) | During implementation (ms) | Reviewed head `0039c584c` (ms) |
| --- | ---: | ---: | ---: |
| 4 MiB | 11.35 / 11.22 | 2.15 / 0.83 | 7.15 / 2.60 |
| 64 MiB | 171.30 / 178.30 | 1.17 / 0.98 | 4.96 / 2.93 |
| 512 MiB | 1366.35 / 1449.53 | 1.05 / 1.81 | 4.77 / 7.02 |
| 16 GiB | unmeasured | 1.51 / 1.57 | 794.40 / 2.80 |

The last row contains 134,217,728 records. At the measured 512 MiB rate
the previous scan would take about 44 to 46 seconds (extrapolation,
above the 30-second deadline). Reproduce the segmented run with
`cargo test --release --locked -p engine --lib measure_access_history -- --ignored --nocapture`.

On `0039c584c`, eight concurrent writers committed 339.8 appends/s
(p50 / p99 of 21.78 / 85.83 ms). Serial controls in that binary measured
284.7 and 389.2 appends/s. Each arm used a fresh pair, 2,000 records
and one rotation. The paired HTTP test measured GraphQL `__typename`
at 252 / 521 µs off, 3,542 / 7,630 µs on and 295 / 543 µs off again.
