---
status: accepted
---

# Allow selected MCP write procedures per role

**Paul, Dec 13, 2026.** For [selective write procedures](https://github.com/pyowell/mokeql/issues/240#issuecomment-7687163473)
in [Phase 6 of the map](https://github.com/pyowell/mokeql/issues/1), start with
Paul's own agents and IDE. Outside agents are out of scope. A role must
explicitly allow each Command in McpConfig. Every execution needs a dry run.
Destructive calls also need fresh MCP elicitation. Audit every write call
with its principal even when `MOKEQL_AUDIT_LOG` is off. Clear the affected
model tags locally across both frontends.

Writes ship **off**. [Read-only v1](https://github.com/pyowell/mokeql/issues/39)
and [ADR 0006](0006-mcp-frontend-inside-the-engine.md) stand. This records
a design. Paul can revise the technical choices below before implementation.
See [MCP tools](../spec/10-mcp-frontend.md#selective-write-tools-after-v1),
[metadata](../spec/11-metadata-kinds.md#phase-6-write-allowlist),
[permissions](../spec/12-permissions.md) and [audit](../spec/13-observability.md#write-audit).

## What a role can call

Extend the [McpConfig sidecar](0023-load-mokeql-kinds-alongside-opendd.md)
with an optional array at `definition.roles.<role>.writeProcedures`.
For example, only the operator can cancel an order in this graph.

```json
{
  "kind": "McpConfig",
  "version": "v1",
  "definition": {
    "roles": {
      "operator": {
        "writeProcedures": [
          { "command": "sales:cancelOrder", "destructive": true,
            "touches": ["sales:Orders", "stock:Reservations"] }
        ]
      }
    }
  }
}
```

A nonempty list is the switch for that role. Absent or empty means no
writes, even for an administrator. No global grant, inheritance, glob or
implicit grant from `/graphql`. Without any entries, writes leave the
catalog bytes and dispatch path unchanged, including when
[working sets](0029-mcp-working-sets.md#enabling-working-sets) are enabled.
Install no write module, writer, token tracking or
additional read checks. Removing the list revokes outstanding previews.

At startup and reload resolve each exact, case-sensitive `subgraph:name`
against OpenDD. Reject unknown fields, nulls, duplicate keys or Commands,
unknown roles, missing Commands, functions, tool name collisions and empty
or unknown model references. Require a nonempty `touches` list covering
indirect changes (including triggers and cascades). `destructive` defaults
to true. Accept false only for verified additive effects. Use one effect
description per Command across roles. Reject conflicting declarations, a
missing connector guarantee or a grant outside effective exposure and
CommandPermissions. A failed reload keeps the last valid catalog.

For both compact and per-model discovery, compile a distinct
`write_<subgraph>__<command>` tool per eligible procedure. Check the generated
name against MCP limits. For roles with grants prebuild read-only and
write-enabled lists by era. Select by trusted principal availability and
effective permissions. Include policy and variant in catalog sharing keys
and validators. Keep `call_command` function-only. [Tool annotations](https://modelcontextprotocol.io/specification/2026-07-28/schema#toolannotations)
include `readOnlyHint: false`, `idempotentHint: false` and `destructiveHint`
from the resolved policy. Hints are advisory. The server enforces the policy
even when a caller skips `tools/list`. Neither descriptions nor
[context prose](0025-screen-only-mcp-context-prose.md) confer authority.

## From dry run to one execution

One write module handles `tools/call` for both transports. Its interface
accepts one compiled tool, trusted request context and typed arguments.
It owns authorization, audit, confirmation, connector dispatch and
invalidation. The connector adapter supplies preview and conditional
execution. Clients cannot invoke these operations directly.

1. **Identify and authorize each request**, including retries. Use the
   shared [principal](../../CONTEXT.md#permissions) from authentication
   ([As built: principal and journal](0030/as-built/258-principal-and-journal.md)).
   [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898)
   deferred a future stdio identity to its own ticket. A fixed role alone cannot
   identify a writer ([As built: MCP over stdio](0007/as-built/207-mcp-stdio.md)).
   Offer only reads without a trusted principal. Keep the
   [OAuth resource checks](../mcp-oauth.md) from
   [Protect HTTP MCP](https://github.com/pyowell/mokeql/issues/212) on
   protected deployments. Validate issuer, audience, time, scopes and allowed
   role on every round. Read scope alone grants no write. Require a separate
   write scope there. Never [pass bearer tokens through](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/security-considerations).
   Use connector credentials. Only `x-mokeql-*` product headers, claims and
   session variables are valid. Rebuild the Session from trusted inputs and
   allow only configured, sanitized forwarded headers. Apply current exposure,
   allowlist, presets, type and row permissions and guardrails in the v3 plan.
   Accept exactly one resolved procedure root and no caller-supplied plan,
   document, batch, nested procedure or arbitrary result selection.
2. **Preview.** Call with `{ "mode": "dryRun", "arguments": { "id": 42 } }`.
   Run the authorized plan in a connector-owned rollback-only transaction
   only if every effect rolls back, including triggers. Otherwise use a
   connector's side-effect-free explain/validate operation. Never simulate
   rollback by issuing a second request after a mutation. Refuse procedures
   with irreversible effects during preview, uncertain rollback or no safe
   preview. Release locks before returning. Return a bounded, permission-filtered
   summary of the target and change, visible affected models, counts (mark
   estimates or unknowns), warnings, confirmation requirement, `expiresAt`
   and an opaque `dryRunToken`. No raw plan or unrestricted rows.
3. **Bind.** Issue a random 256-bit handle valid for at most **120 seconds**
   and no longer than the credentials. In a bounded, strongly consistent
   store shared by all eligible executors, key the record by handle digest.
   Bind it to the principal, role, every typed session variable, all effective
   forwarded header values, resource, transport, era, metadata version and
   policy revision, qualified Command, canonical typed arguments after defaults and
   presets, preview digest and connector precondition. Use keyed digests for
   sensitive inputs, preserve list order and reject duplicate fields. Keep
   only bounded operation records, never a session map or sticky routing
   ([ADR 0020](0020-session-and-cache-model-for-high-concurrency.md)).
   Lost, expired or mismatched state cannot authorize execution.
4. **Execute.** Repeat the arguments with `mode: "execute"` and the token.
   Reject any mismatch. Atomically move a fresh record to pending confirmation
   for destructive work, or claim it once for additive work. After confirmation
   claim the pending record once. Recheck expiry, authorization and revision
   at dispatch, serialized against policy revocation. The connector must
   compare the preview's target set and versions (including predicate changes)
   or an equivalent precondition atomically with the write. If unsupported,
   refuse the procedure. On drift require a new dry run. No automatic retry,
   including on timeout or disconnect. A spent handle cannot be reused.
   Return the operation id and a permission-filtered outcome on success.

### Destructive calls

Use [MCP form elicitation](https://modelcontextprotocol.io/specification/2026-07-28/client/elicitation)
on every destructive execution. Check form support on each round
(`elicitation.form` or empty `elicitation`). Missing or URL-only support
means refusal before execution. For 2026-07-28 return
[`resultType: "input_required"`](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr)
with one fresh `inputRequests` key for `elicitation/create`. Show the
server-generated Command, target, effect and expiry. Ask for a required
boolean `confirm` with no affirmative default. Never solicit credentials.

The client repeats the call with a new JSON-RPC id, unchanged arguments,
opaque authenticated `requestState` and keyed `inputResponses`. Bind the
challenge to this pending operation, its full binding and original deadline.
Only `action: "accept"` with `content.confirm: true` for that challenge
can advance it. Decline, cancel, malformed response or timeout ends the
attempt. Abandoned challenges expire. No `confirmed` argument or remembered
consent. [Legacy elicitation](https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation)
requires a server-initiated request. Keep destructive tools unavailable on
2025-11-25 while the stateless transport lacks that exchange. Never downgrade
a destructive call to a dry run alone.

## Always-on write audit

The [asynchronous HTTP audit](https://github.com/pyowell/mokeql/issues/214)
omits principals and [can drop events](../audit.md). Leave that contract
unchanged. Every identifiable write attempt on HTTP or stdio, including
dry runs, denials, elicitation rounds, replays and cancellations, needs a
separate durable record independent of tracing and `MOKEQL_AUDIT_LOG`.
Record a server-generated operation id and unique attempt id, UTC time,
transport, principal (stable issuer-scoped opaque subject id), resolved role,
qualified Command, metadata version, phase, destructive flag, confirmation
outcome, affected model tags, duration and a closed outcome or error code.
Use an explicit unresolved marker where identity or Command resolution
failed. Such a request can never proceed.

Append typed, length-bounded records to an access-controlled, append-only
journal. Encode structured fields, reject control characters and keep an
independently protected integrity checkpoint. Exclude arguments, rows,
claims, session values, raw headers, prompts, tokens, challenges and
free-form errors from records, diagnostics and spans. Restrict retention
and access separately from ordinary logs.

Wait for durable acknowledgement of intent before preview, challenge or
dispatch. Persist the outcome before releasing a token or reporting success.
A full, failed or timed-out journal fails closed. Refuse the call, alert
and count the failure. Require the connector to commit the execution receipt
(operation id and outcome) in the same transaction as the change, or roll
both back. If the reply or final journal append fails after commit, keep
the durable intent and receipt, invalidate caches, report an indeterminate
outcome and block further writes until reconciliation. Recover open intents
against receipts after crashes. Never claim rollback or rerun a possibly
committed change. A connector unable to meet this contract is ineligible.

## Local cache invalidation

Follow [spec 05](../spec/05-caching.md#local-write-invalidation) and
[ADR 0008](0008-caching-is-opt-in-and-guarded.md). Both frontends already
share a local store with separate keys and a write epoch
([As built: MCP result cache](0008/as-built/236-mcp-result-cache.md) and
[As built: GraphQL result cache](0008/as-built/237-graphql-result-cache.md)).
Tag every covered model, including remote joins and permission predicates.
For example, changing Reservations invalidates a cached Orders query that
joined Reservations, across roles and frontends, even if its root stayed
unchanged. Never expose hidden dependency names in the preview.

On commit, before replying, invalidate every entry intersecting the union
of declared and connector-reported tags. Keep the existing coarse epoch
advance as a safe superset, including across reload and for
[connector flights](0018-request-coalescing-at-the-connector-client.md).
Fence late fills. If coverage is uncertain, clear all local results.
If commit is uncertain, clear all local results and bypass reuse until
reconciliation can exclude a late commit, then advance again. A proven
rollback or preview changes no tags. Writes and previews never use result
caching or coalescing. Other nodes and external changes still rely on TTL.

## Observability and limits

Expose counts by phase and bounded outcome, audit failures, refusals,
expired handles, invalidations and duration histograms. No role, principal,
Command, handle, request id or argument labels on write metrics. Keep role
names off `/metrics` by default
([As built: opt-in role labels for result-cache counters](0020/as-built/236-metrics-role-labels.md)).
Bound bytes, concurrency and time for previews, pending operations and audit
I/O. Apply global and per-role admission limits before connector work.
Never hold a transaction or request slot while awaiting user input.
Measure client-observed p50 and p99 separately for reads with writes off,
previews and executions. Keep the 3% `iai_tier1` gate unchanged.

## Threat model

Trust the configured identity provider, reviewed metadata, connector
guarantees and journal operator. Treat tool input, returned data, context
prose and all echoed protocol state as untrusted. The client mediates human
consent. That trust limits this decision to Paul's own clients.

| STRIDE threat | Mitigation | Residual risk |
|---|---|---|
| Elevation through prompt injection | Narrow grants, fixed tool schemas, server-built previews and per-call destructive consent. Never treat prose as policy. | A misled user can approve harm. An allowed additive call can still be unwanted. |
| Spoofing and confused deputy | Check the resource audience, scopes and principal each round. Strip caller credentials, use separate connector authority. | A compromised issuer or overprivileged connector can still abuse trust. |
| Tampering by replaying a token or confirmation | Bind both to one operation, expire together and atomically consume across executors. Reject missing state. | A stolen live client session can race the legitimate caller. |
| Tampering between preview and commit (TOCTOU) | Reauthorize, compare revisions and enforce the target precondition inside the write transaction. | Concurrent edits force fresh previews. An incomplete connector precondition can miss drift. |
| Elevation through aliases, fragments, batches or remote relationships | Resolve one qualified root from the per-role catalog. Reject documents and nested writes, check the whole plan. | Hidden side effects inside a trusted procedure need connector review. |
| Elevation through session variables or forwarded headers | Resolve the allowed role and presets server-side. Strip overrides, bind every effective value and reject drift. | A trusted proxy or auth hook can misclassify a caller. |
| Repudiation, audit loss, tampering or log injection | Durable intent and transactional receipt, protected checkpoints, bounded typed encoding and fail-closed recovery. | Sink outages deny writes. Simultaneous compromise of storage and checkpoints can hide evidence. |
| Disclosure or tampering through cache poisoning and stale reads | Isolate keys, invalidate all dependent tags, fence fills and bypass uncertain results. | Other nodes, external writers and already-started reads may still see old data. |
| Denial of service through repeated previews | Bound admission, deadlines, transaction work and handle storage. Reject excess work before dispatch. | Allowed callers can exhaust a shared quota or contend on database locks. |
| Spoofing elicitation | Bind the server nonce and summary to the call, require an explicit positive form answer and refuse unsupported clients. | A compromised client can fabricate acceptance. MCP cannot attest to a human click. |

## Options considered

- Exposing every GraphQL mutation would turn existing data permissions into
  new tool grants. The explicit list lets operators review each procedure.
- A client hint or reusable approval cannot enforce consent. A signed token
  alone still permits replay until expiry. Atomic consumption costs a store
  access only on the write path.
- Holding a transaction open for confirmation would tie locks and pooled
  connections to human response time. Conditional execution trades that
  cost for occasional fresh previews.
- Reusing the lossy HTTP writer or waiting for cache TTL would leave an
  accountability gap or stale local reads immediately after a write.

## Proposed build tickets

Proposals only, awaiting Paul's approval. Letters refer to rows in this table.

| Ticket | Scope | Blocked by | Done when |
|---|---|---|---|
| A. Compile per-role grants | Resolve McpConfig, effects and catalog sharing behind disabled dispatch. | None | Invalid grants fail load and reload. Empty lists preserve v1 bytes in both tool modes. |
| B. Identify and audit writers | Carry trusted principals and implement the durable journal and recovery interface. | A | Denials and cancellations are redacted and attributable with HTTP auditing off. Sink faults prevent dispatch. |
| C. Preview and conditionally execute one procedure | Add one connector adapter with rollback or validation, version checks and atomic receipts. | B | Preview leaves no effects. Drift and receipt failure roll back. Crash recovery finds committed receipts. |
| D. Bind execution and elicit consent | Implement expiring handles, single consumption and the destructive form exchange. | C | Reject cross-role use, changed inputs, concurrent replay, unsupported clients and forged responses. Revocation before dispatch stops a pending write. |
| E. Invalidate both result caches | Cover remote dependencies, write epochs, reload, uncertain commits and late fills. | C | Warm both frontends. A write misses on both, a preview preserves hits and a racing old fill cannot reappear. |
| F. Enable opt-in tools and verify isolation | Wire discovery and dispatch, bounded admission, metrics and end-to-end tests. | D and E | Both tool modes pass allowlist, leak, audit and failure tests. Publish client p50 and p99 including disabled reads, with the instruction gate unchanged. |

## Notes as built

- [As built: Per-role MCP write grants](0030/as-built/257-write-grants.md)
- [As built: MCP write principal and journal](0030/as-built/258-principal-and-journal.md)
