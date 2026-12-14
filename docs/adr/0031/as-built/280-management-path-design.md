# As built: design for entitlement management and authorized test-as-user

[ADR 0031, item 8 and ticket G](../../0031-mandatory-entitlement-stage.md#for-paul-to-confirm) · [#280](https://github.com/pyowell/mokeql/issues/280)

**Design only.** Paul approved starting the design. The choices and build
tickets below await his approval. This note enables nothing.

## Recommendation for Paul to confirm

**Publish reviewed metadata files through the existing reload path.**
Keep the engine unable to edit its own permissions. Give operators a
separate, read-only preview interface. The cost is a deployment per edit
and the need to verify each process. Revisit an online editor if that
delay becomes unacceptable for routine permission changes.

| Question | Protected management API | Reviewed files with reload |
|---|---|---|
| Who can change access? | A network writer needs its own authentication, narrow edit grants, independent approval and protection against self-grants and replay. | Restrict the private repository, reviewers and deployer. A compromised deployer can still replace policy. Give the engine read-only access to releases. |
| How do [ADR 0030](../../0030-selective-mcp-writes.md) write rules apply? | A separate writer would need comparable safeguards including a bound dry run, fresh confirmation for destructive changes, one conditional commit, durable intent, receipt and recovery. MCP write grants authorize none of this. | Review the exact change and confirm removals and expansions before deployment. No engine mutation or MCP procedure. Existing procedure grants, confirmations, write audit and invalidation stay independent. |
| Where does state live under [ADR 0020](../../0020-session-and-cache-model-for-high-concurrency.md)? | Concurrent writers need a durable revision authority and bounded operation records shared across executors. A node-local draft cannot follow a retry. | Version control holds revisions and approvals. Each process holds a generation and bounded caches. Neither path needs session affinity. |
| What does publication mean? | Committing a revision still needs distribution, reload acknowledgements and reconciliation after partial failure. | Reuse atomic publication per process. The deployer must detect mixed revisions and fence stale processes. |
| What proves a change? | Add a protected change journal for attempts and outcomes. The [access audit](../../../access-audit.md) only proves entitlement decisions. | Retain protected review history and deployment receipts linking actor, reviewer, revision, time and per-process outcome. Require separate preview records on either path. |
| Operations and effort | Faster interactive edits once built, but a new privileged writer, persistent store and recovery protocol to run. | Smaller first build using the loader and release tooling. Operators own rollout, rollback and emergency isolation. |

Neither path may expose an administrative tool through [MCP](../../../spec/12-permissions.md).
Changing provider configuration or a referenced file is in scope. Editing
membership rows at a database or HTTPS authority stays with that authority.

## What ships today

On Unix, [SIGHUP](../../../../crates/engine/bin/engine/reload.rs) rereads
metadata on one node. After validation, the node atomically publishes a
numbered generation with resolved permissions, GraphQL schema, MCP and
JSON:API catalogs, bound routes and the entitlement stage, then retires
the old entitlement cache. Failure leaves the current generation serving.
Reload reuses the startup authentication provider configuration.

[File grants](../../../../crates/engine/src/state/entitlements.rs) form an
immutable index at startup or reload. Expiry rereads that index. Database
and API grants come from live sources on [cache misses](../../../../crates/engine/src/state/entitlements/cache.rs).
Cached grants can outlast revocation until [TTL expiry](../../../../crates/mokeql-metadata/src/entitlements.rs)
(30 seconds by default).

The opt-in [access journal](../../../../crates/engine/src/write_journal/access.rs)
records entitlement hits, fills and denials. [MCP and GraphQL](../../../../crates/engine/src/routes/access.rs)
attach model tags before dispatch, so a hit or fill cannot establish operation
success. Neither that journal nor the [MCP write journal](../../../../crates/engine/src/write_journal.rs)
can record both operator and impersonated principal. [MCP write grants](../../../../crates/mokeql-metadata/src/write_grants.rs)
fail validation for every nonempty allowlist. [GraphQL mutations](../../../../crates/graphql/frontend/src/query.rs)
execute independently of the MCP write journal.

## Defaults for Paul to confirm

The review and release gates, preview restrictions, limits and audit
policy below are proposed defaults for the first build.

### Validate before publication

The **metadata version** is the process-local generation number. It resets
on restart. A **revision** identifies a reviewed deployment in version
control. The **release digest** identifies its content across processes.
The reviewer and engine use the same SHA-256 input, sorted by relative
path, with length-prefixed paths and file bytes for the metadata and all
referenced release files. Live source replies are outside this digest.

1. **Stage an immutable candidate.** Record the expected active revision
   and candidate release digest separately. Use unique
   metadata-relative file names so a partial copy cannot change the live
   release. Keep real membership files in protected deployment storage.
   Inspect the diff without binding it. Require independent approval of
   changed destinations, credential references and journal paths before
   resolving credentials, opening journals or contacting a source.
   On a trusted runner use the startup and reload loader to resolve
   schema, permissions, catalogs, issuer, source and [provider mappings](../../../metadata/entitlement-provider.md).
   Check types, reserved names, JSON flags, paths, limits and audit settings.
   Substitute isolated journal pairs for this check. Only the publishing
   process can revalidate its locked live pair before the swap.
   Reject malformed candidates. Also block publication on any oversized
   file entry, even though the [loader](../../../../crates/engine/src/state/entitlements.rs)
   can retain a per-user denial.
2. **Dry-run the source.** Run the candidate adapter with read-only
   credentials and its actual deadline and size bounds. Use no caller
   headers or live cache and publish no routes.
   Probe the candidate file or designated test subjects at the configured
   live source. Use synthetic cases for edge conditions. Check exact
   identity, mapped types and expected visibility for narrow, empty and
   missing memberships. A missing file key or API 404 denies. Zero model
   rows can mean unknown, so test that positive membership matches nothing.
   Reject an exclusion-only `_nin` that opens access on empty input. Block
   on unexpected grants, mismatches, timeout or an unavailable probe.
   A sample cannot guarantee future live replies. Keep runtime validation.
3. **Review the diff.** Show a second reviewer the private file diff and
   redacted before/after effects on rows, fields, tools and provider or
   audit removal. Require explicit approval of widenings and revocations.
   Record approval against the base, candidate digest and probe results.
   Serialize deploys, recheck the base and bytes, and repeat validation
   and review on drift. A failed gate leaves the active path untouched.
4. **Publish and verify.** Drain each process before switching. For urgent
   revocation isolate all old readers and terminate old connections first.
   Install immutable dependencies, then atomically rename the metadata
   file on the same filesystem. Follow the
   [reload procedure](../../../metadata-reload.md#when-a-change-takes-effect)
   on each process, restarting stdio, non-Unix servers and processes with
   changed startup settings. At startup and reload the engine computes the
   digest over the **same bytes it loaded**, without reopening paths. Require
   validation and a match with the independently approved digest before
   publication. Verify the engine's digest, metadata version advance (or
   fresh startup), failure counter and allow/deny probes before restoring traffic.
5. **Contain failure and roll back.** Keep failed or unverified processes
   out of rotation. Restore the prior approved bytes, including referenced
   files, to the startup paths. Verify their digest against the prior approval
   before switching. Record a new deployment revision and run the same gates,
   explicitly checking for reinstated grants. For emergency rollback allow
   **five minutes from the decision** to verify the restore. On timeout or
   unsafe rollback, keep traffic blocked and alert the deployment owner.
   Reverting metadata cannot undo changes at a live source.

As [#261 records](https://github.com/pyowell/mokeql/issues/261#issuecomment-7711928631),
success starts a fresh entitlement cache even if JWT verification is reused.
With a provider in either generation, retired WebSockets start closing
immediately. A started read can finish, while a late lookup on a retired
generation can get 403. Rediscover tools after reload. TTL alone cannot
coordinate revocation with [write dispatch or working sets](../../0031-mandatory-entitlement-stage.md#cache-and-permission-changes).

### Authorized test-as-user

There is no console today. Start with a Rust CLI for validation,
diff review and preview, plus a private, disabled-by-default preview API.
This lets reviewers use the same checks in a terminal and in the release
pipeline. Keep approval and deployment in existing tooling. A future screen
needs only a revision, a target selector, a read selection and a result
labelled **Visible to both**, with an attempt ID. Never offer an ongoing
“act as” mode, a target credential or a publish button.

**Listener and credentials for Paul to confirm.** One preview module
accepts the authenticated operator, target identifier and one bounded
operation against the active generation. Its two adapters
use the same authorization and journal interface. Require a configured
provider and a separate network-private listener restricted to the
operator network, with mutual TLS against a dedicated client CA and no
public ingress. Require the additional signed `mokeql:preview` scope on
both POST paths. An ordinary operator token or a client certificate alone
is insufficient. Ordinary routes accept no impersonation input. With
preview off, install no listener, middleware, counters or writer.

| Path | Allowed preview | Refuse before execution |
|---|---|---|
| `/graphql` | One explicit model query with scalar fields, at most 25 rows. Resolve the entire document and plan under both identities. | Mutations, subscriptions, Commands including functions, multiple roots or operations, batches, aggregates, nested selections, introspection and persisted IDs. Aliases and fragments cannot hide a forbidden operation. |
| `/mcp` | Only `tools/list` for the request's era and the active [McpConfig](../../../spec/11-metadata-kinds.md) tool mode. List common read tools with identical complete definitions in both per-role catalogs. | Omit conflicting schemas, descriptions, enums, relationships and all write tools. Reject every `tools/call`, even a dry run, plus resources, prompts, batches and working sets. |

Do not expose preview over stdio, WebSockets, explain or JSON:API.
Discovery reflects role visibility. It never proves row access.

### Operator grants

**Target scope for Paul to confirm.** Default to no grants. Deployment
administrators maintain a separate versioned grant file, read-only
to the engine and outside the editable
metadata bundle. Each grant has a unique immutable ID, an exact operator
[principal](../../0030/as-built/258-principal-and-journal.md), a frontend,
a tenant and an explicit list of target subjects within that issuer and
tenant. Enumerate every target. Reject wildcards, duplicate IDs, ambiguous
matches and unknown fields. Changing a grant issues a new ID.

An issuer can serve multiple tenants. Even an exact subject match cannot
prove tenant membership. Require the issuer to attest the same tenant for
both principals and match the grant. Deny ambiguous subjects, missing
tenant evidence and cross-tenant previews. If the issuer reuses subject
IDs across tenants, disable preview for that issuer because provider
lookups cannot distinguish those identities.

Apply the same validation, dry run, independent review, digest check and
deployment receipts to the grant file. Forbid self-approval. Pin its own
approved digest separately so rolling back metadata cannot restore a revoked
grant. On replacement or revocation, isolate all preview listeners first,
cancel pending previews, then reload and atomically replace the validated
grant set on each process. Keep preview closed on any stale or failed
process until verified. Require a fresh check on every attempt, including
retries. Do not wait for token or entitlement expiry to revoke a grant.

### Bind two independent permission checks

1. Verify the operator on every request, including verification-cache hits.
   Verify the JWT signature, pinned issuer, audience, time bounds and
   preview scope. No role, emulation, header, session variable, webhook,
   shared identity or write grant confers this power. Refuse emulated roles.
   Retain allowed role checks and [protected MCP](../../../mcp-oauth.md) Origin, resource,
   read and role scopes before provider I/O. Strip caller credentials.
2. Accept only an opaque target subject in the body. Bind the issuer,
   operator, requested target, frontend, operation, grant ID and digest,
   metadata version and release digest to this attempt. Check the operator
   and enumerated target against the grant before contacting either
   authority. After durable intent, resolve the operator through the
   mandatory stage with the real token marker.
   Use a fixed, authenticated, read-only issuer lookup with separate
   credentials to verify both tenants and the target's active identity,
   default role, required identity variables and resource scopes. Require
   exact identity matches and enforce the ordinary frontend checks.
   This is a new prerequisite. Deny if unavailable, ambiguous, mismatched
   or insufficient. A membership row cannot establish a role. Never take
   target claims, roles, grants or tokens from the caller.
3. Wait for durable acknowledgement of the verified pair on **both** paths.
   Resolve the target independently through the same generation's provider
   with explicit marker absence. Use a separate bounded preview instance
   with entitlement storage off for the target to avoid disturbing live
   token slots. Apply the same type, limit, deadline, retirement and denial
   rules. Build each Session with its own trusted variables and provider
   overrides. The operator's ordinary grants can lag by one TTL.
   This previews current policy under these inputs, without reproducing
   a target's cached session.
4. **The operator's own rights** are what the same credential and selected
   role can read on that frontend without the preview grant. Require both
   plans to permit every model, field, filter, ordering and argument.
   Apply both sets of guardrails and the stricter limit. Bind each row
   predicate with its own Session. Require the connector to apply their
   logical AND before sorting and limiting. Never intersect raw grant lists or filter
   unrestricted rows in the CLI. Deny incompatible presets, header-dependent
   behavior, plugins, indirect effects or any plan whose intersection cannot
   be proven. Use only read-only connector authority. For example, an
   operator allowed projects 7 and 9 and a target allowed 9 and 12 can
   preview only 9. A field hidden from either causes refusal. Return no
   count or name of omitted items.
5. Check expiry, grant ID and digest, and metadata version again before
   dispatch and release, serialized with revocation and publication.
   Discard on drift. Buffer a complete private, no-store reply. Bypass
   result and plan reuse, shared connector flights and client validators.
   Never populate ordinary caches with target grants, preview plans or
   results. Operator verification and entitlement refresh behave as usual.
   Leave [ADR 0008](../../0008-caching-is-opt-in-and-guarded.md)
   opt-in policies, leak tests and kill switches intact.

### Limits and protected records

**Audit choice for Paul to confirm.** Keep every target-side lookup out
of the [access journal](../../../access-audit.md#read-a-record), including
denials. Its single principal would falsely imply the target made the
request. When enabled, only the operator's ordinary entitlement lookup
uses that journal, with its existing failure policy. The target resolver
reports its decision exclusively to the mandatory preview journal under
the attempt ID. Never fall back to an ordinary target lookup. This leaves
the access record schema unchanged.

Keep normal admission ahead of authentication. Add a node-wide preview
limit of ten admitted attempts per minute and two in flight, no waiting.
Reject excess with 429 before tenant or entitlement lookups. These
bounds multiply across nodes.
Cap each request and reply at 64 KiB and work at five seconds, honoring
shorter source deadlines. Deny overflow without partial output. Keep only
request-local state and fixed counters, with no user map or affinity.

For refusals **before intent**, including missing grants and throttles,
write at most ten individual records per node per minute. Summarize excess
in one identity-free record per minute with fixed reason counters. Reserve
writer capacity for admitted attempts. Never sample or aggregate an intent,
an issuer or target lookup, or any outcome after intent, including denials.

Require a dedicated protected journal and independently protected checkpoint
per process, even with `accessAudit` and HTTP audit off. Reuse the
[write journal protections](../../0030/as-built/258-principal-and-journal.md#audit-and-recovery)
with separate locks, schema and recovery. Keep write receipts untouched.
Use owner-only files, bounded typed records, exclusive append and sync
both files before acknowledging. Restrict readers and rotate and retain
both files together under operator policy.

- Link all phases by a server-generated attempt ID. Record UTC milliseconds,
  operator and target principals (exact issuer and opaque subject), the
  operator's selected role, target's resolved role, grant ID and grant file
  digest, frontend, operation kind, metadata version and release digest.
  Distinguish requested from verified targets. Mark fields unresolved
  until known. Pre-authentication shedding cannot impersonate.
- Acknowledge intent before tenant or entitlement lookups and the verified
  pair before target entitlement resolution, including discovery. Persist the target lookup
  outcome and bounded reason on denial. Before data dispatch,
  durably record the sorted unique qualified models touched by
  either plan, including relationship, permission and preset dependencies.
  Use an empty list for discovery or denial before model resolution.
  Record a terminal outcome of success, denial, cancellation, timeout or
  failure with a bounded reason. Wait for acknowledgement before releasing
  any data. A lookup hit or fill is insufficient.
- If the queue fills, storage fails or an append times out, withhold results,
  alert and fail closed for preview. Keep unresolved intents for reconciliation
  after a crash. Never replay them or assume success. Test these faults
  independently of the [access writer's availability risks](https://github.com/pyowell/mokeql/issues/263#issuecomment-7715454462).
- Return a generic denial for unknown and unauthorized targets. Never log
  raw grants, tokens, markers, headers, session values, queries, rows or
  free-form errors. Keep principal pairs and model names in protected
  records only. Emit only bounded operation and outcome labels, with no
  roles or users in metrics, traces, baggage or ordinary logs.

### Threat model

| Threat | Control | Residual risk |
|---|---|---|
| Stolen credentials or self-grants | Private mutual TLS, preview scope and separately reviewed grants | A compromised operator with all credentials can inspect the permitted overlap. |
| Same issuer across tenants | Exact target list and trusted tenant checks for both identities | A compromised issuer can misidentify a subject. |
| Stale policy or grant rollback | Verify loaded bytes, isolate stale processes and fence release against revocation | Live operator memberships can lag by one TTL. Data already released cannot be recalled. |
| Misattribution or journal exhaustion | Separate preview records, bounded early refusals and durable acknowledgements | Excess early refusals lose individual detail. Storage failure denies preview. |

## Proposed build sub-tickets for Paul to approve

All require Paul's approval. None are filed.

| Ticket and scope | Blocked by | Done when |
|---|---|---|
| G1. Validate a release and show its permission diff in the CLI. | Approval | File, model and API probes catch malformed, empty, missing and overbroad grants without publishing. |
| G2. Bind review to loaded bytes and verify reload and rollback. | G1 | Digest drift blocks publication. Restoring prior bytes passes probes or leaves traffic isolated at the deadline. |
| G3. Journal preview phases and bound early refusals. | [#281 availability](https://github.com/pyowell/mokeql/issues/281) and [#282 rotation](https://github.com/pyowell/mokeql/issues/282) | Both principals, roles, grant ID, models and outcomes survive recovery. With access audit on, neither successful nor denied previews produce target access records. Faults withhold data and preserve write recovery. |
| G4. Bind the private listener, grants, issuer lookup, limits and both Sessions. | G3, G7 and G8 | Missing mutual TLS or scope, spoofing, revocation and stale metadata deny. Throttle floods stay bounded. |
| G5. Implement both read previews and CLI output. | G4 | Tests prove row, field and catalog intersection in both eras and modes, reject indirect writes and prevent cross-user cache reuse. |
| G6. Verify deployment, isolation and cost before opt-in rollout. | G2 and G5 | Publish client-observed p50 and p99 with preview off and on. Show no disabled-path regression and retain the unchanged 3% instruction gate. |
| G7. Define the operator grant file format and implement reviewed reload and revocation. | G1 and G2 | Wildcards, ambiguous grants and self-approval fail. Removal stops pending previews and survives metadata rollback. |
| G8. Define and implement the trusted issuer lookup contract. | Approval and issuer support | Tests verify exact identities, tenant, active status, role and scopes. Missing, mismatched, cross-tenant or timed-out replies deny. |
