# As built: mandatory preview journal and early refusals

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#288](https://github.com/pyowell/mokeql/issues/288)

Preview stays off. G3 adds no public interface, listener, configuration,
middleware, background task or metric registration to a running engine.
See the [operator reference](../../../preview-journal.md) for the record
contract, failure handling and proposed storage policy.

## How G4 and G5 use the journal

Bind one [journal](../../../../crates/engine/src/write_journal/access/preview.rs)
per process. Share it across both frontends and metadata versions.
After grant authorization pass the exact request binding to
[Target::run](../../../../crates/engine/src/state/entitlements/preview.rs).
Its verification closure runs only after acknowledged intent. G4 must
resolve the operator normally with the real token marker, require both
[issuer attestations](290-trusted-issuer-lookup.md) against the grant
tenant and enforce frontend scope and role checks.

The verified pair must match the request. Only after its acknowledgement
does the target resolver supply the exact principal, generation and absent
token marker to an independent cache with storage disabled. Bind a fresh
raw source from the same validated generation and retire it with the
generation. Neither the access observer nor the live cache is a raw
source. An unavailable target never falls back to ordinary resolution.
Both denied and successful decisions go only to the preview journal.

G5 supplies the sorted union's inputs from both plans, including permission,
preset and relationship dependencies, and a deferred read. The journal
checks and canonicalizes the tags before dispatch. It holds the buffered
reply until the terminal success is durable. The listener still owns
attempt deadlines and admission, the two Sessions, and the expiry,
publication and revocation checks at dispatch and release.

## Failure and recovery

The [segmented writer](282-access-audit-rotation.md) validates each pair
against its own schema, including after rotation. Both journals share the
[availability policy](281-access-audit-availability.md), with independent
queues, health, locks, checkpoints and archives. Write receipt recovery
keeps its existing scan and never uses tail repair.

Enqueueing is synchronous and bounded. A cancelled future can enqueue
cancellation without blocking on disk. A terminal append already in
progress has a single outcome, even if the client disappears. If storage
cannot acknowledge a phase, the attempt returns no data. Preserve any
open intent for investigation. A later trial can restore the writer for
new requests only.

## Defaults for Paul to confirm

- Should the operator's access record carry the attempt ID? Keep its
  schema unchanged. Correlate by principal, metadata version and time
  through the protected preview journal. Concurrent attempts can be
  ambiguous.
- Should a missing grant consume admitted capacity? Count it against
  the separate early-refusal allowance before admission. Beyond ten
  individual refusals per node per minute, even a verified operator's
  unauthorized targets lose attribution. Is that loss acceptable?
- Where should principal pairs and model names live, who may read
  them and for how long? Use dedicated private storage and independently
  protected checkpoints. Require explicit retention and reader policies
  before rollout. Keep complete chains together with no automatic expiry.
- The [operator reference](../../../preview-journal.md#defaults-for-paul-to-confirm)
  lists the proposed metric names, window and size limits.
