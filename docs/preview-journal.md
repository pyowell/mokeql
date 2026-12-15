# Preview journal

**Preview is off.** There is no listener or setting to enable it yet.
This describes the internal [test-as-user journal](adr/0031/as-built/288-preview-journal.md)
that a future private listener must require, even with HTTP and access
auditing off. It is separate from [MCP write audit](audit.md).

## Reading an attempt

Group protected JSON lines by the server-generated UUID in `attempt`.
Each phase repeats the UTC Unix time in milliseconds, operation
(`graphql_query` or `mcp_tools_list`), operator issuer, subject and selected
role, requested target subject, grant ID, metadata version and grant and
release digests (32-byte arrays). The requested subject belongs to the
operator's issuer. The verified target and role are null until known.

| Phase | Durable evidence |
| --- | --- |
| `intent` | An authorized request before issuer or entitlement lookups |
| `verified` | The exact pair and target default role before target resolution |
| `target_lookup` | Target entitlement fill or denial with a bounded reason |
| `models` | Sorted unique qualified names from both plans before dispatch |
| `outcome` | Success, denial, cancellation, timeout or failure |

Discovery and denials before model resolution have an empty model list.
A fill alone cannot release data. A success means the server completed
the read. It cannot prove delivery. An append that timed out may still
reach disk. Investigate attempts without an outcome across sealed and
open segments. Never replay them or infer success.

When [access audit](access-audit.md) is on, only the operator uses it.
A target lookup, including a denial, never means that target made a
request. Do not export protected lines to ordinary logs.

## Defaults for Paul to confirm

- Provision two distinct empty files on durable Unix storage at absolute
  paths per process. Use dedicated private directories, server ownership,
  mode 0600, no links and an independently controlled checkpoint location.
  Restrict readers to authorized investigators. Treat backups as sensitive.
  Agree retention before enabling preview. Never reuse access or write files.
- Follow the [access journal rotation and retention rules](access-audit.md#online-rotation-and-retention)
  for the 4 MiB open segment, checkpoint, sealed frames and protected
  head. Retain the four files together. No automatic pruning. Stop the
  preview writer before retiring a chain. No preview reload switch exists.
- Limit lines to 16 KiB, individual names to 512 UTF-8 bytes, model inputs
  to 128 and encoded model names including separators to 8 KiB. Never
  truncate identities or models to fit. A full queue, failed validation,
  storage error or two-second append timeout withholds the result.
  Check capacity, permissions and storage latency. Preserve damaged files
  for investigation. The [same backoff and repair policy](access-audit.md#defaults-for-paul-to-confirm)
  applies, including the risk that a lost final checkpoint can look torn.
- Count missing grants before admission. In each 60-second window starting
  with the first refusal, write at most ten individual `refusal` lines
  across the node. Only authenticated operators can be identified. At
  window close, one `refusal_summary` counts excess `missing_grant`,
  `throttled` and `policy` refusals. Each count saturates at 1,048,575.
  Summaries contain no identifiers. An outage or process exit can lose
  unflushed counts. Never summarize a phase after intent.
- Proposed metrics below are available to the internal writer. No preview
  series is registered on the public engine. Warnings use fixed messages.

| Metric | Meaning |
| --- | --- |
| `mokeql_preview_journal_state{state}` | Healthy or unhealthy |
| `mokeql_preview_journal_transitions_total{state,reason}` | Writer failures and verified recovery |
| `mokeql_preview_journal_denials_total{reason}` | Rejected appends by fixed reason |
| `mokeql_preview_journal_tail_repairs_total` | Discarded uncommitted tails |
