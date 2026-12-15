---
status: proposed
---

# Resolve entitlements after authentication on every request

Two readers can have the same role and belong to different projects. If a
reader loses project 9, the next entitlement refresh must remove it from
their filter even while their token is valid. Phase 6 keeps that membership
list on the server and uses the existing v3 permission rules.

## Decisions

**Paul, Dec 13, 2026** · [Mandatory entitlement stage for advanced permissions](https://github.com/pyowell/mokeql/issues/255)

- Tokens carry only a stable user identifier, never permission lists.
  JWT maps only that identifier (`sub` or one
  `x-mokeql-user-id`) and the claims needed to select an allowed role.
  Signature, issuer, audience, time and OAuth scope checks still apply.
- Run a **mandatory entitlement stage** immediately after every successful
  token validation, including [verified-token cache](0020/as-built/156-verified-token-cache.md)
  hits. Every auth path enters it, including webhook, noAuth and stdio.
- Read the per-user **entitlement cache** (the node-local cache of each
  principal's resolved entitlements). Only a miss, an expired TTL or a
  new token triggers a source lookup. Store or refresh the result from a separate
  user-ID-parameterized query against a model on a configured connector,
  an API endpoint or a file loaded with metadata.
- Map entitlements only to `x-mokeql-*` session variables. Stage values
  override every other source of the same name. Existing filters consume
  the final values.

**Proposed default, Paul can change it.** Fail closed. With a provider,
deny the request if there is no fresh matching entry and resolution fails.
Never fall back to expired data, a token claim or a webhook value.

## Where the stage runs

Validate credentials → identity → entitlement stage → Session → plan.
For tokenless paths use a configured identity if available. With a provider,
deny requests without a verified principal. One module takes
the [ADR 0030 ticket B principal](0030-selective-mcp-writes.md#proposed-build-tickets),
a **token marker** (a value that distinguishes one verified token from
another for the same principal) if available, and the current metadata
version. It returns a complete typed variable map or a denial.
Source adapters, the entitlement cache and refresh races stay behind
this interface. Use the principal even with writes off.
A role or a user ID read back from a Session cannot establish identity.

| Path | Today | Phase 6 proposal |
|---|---|---|
| JWT on `/graphql` and ordinary HTTP MCP | `authenticate_request` builds an Identity. `build_allowed_roles` copies mapped or namespaced custom claims into each allowed role. | Restrict mapping to ID and role selection. Carry verified principal and marker on hits and misses. Resolve before `resolve_session`, including alternative auth modes. |
| [OAuth-protected MCP](../mcp-oauth.md) | [The protected POST](../../crates/engine/src/mcp_route/oauth.rs) uses the primary JWT verifier, then session resolution, then scope checks. | Enter after resource-bound verification on every POST, including discovery. Keep Origin, allowed role, `mokeql:read`, additional scopes and credential stripping. No alternate verifier. |
| Webhook | A successful response supplies a role and JSON variables. | Require a trusted, issuer-scoped ID from the authenticated response. Apply the stage before building the Session. A webhook returning lists can pilot filters before rollout only. It cannot replace the stage. |
| HTTP noAuth | `identity_from_config` supplies one fixed role and static variables. | Enter on each request with a dedicated identity from trusted configuration. With a provider, deny if it is missing. All callers share that identity, so restrict this mode to trusted use. |
| [MCP stdio](../mcp-stdio.md) | [The launcher](../../crates/engine/bin/engine/mcp_stdio.rs) checks the fixed noAuth role and builds one Session for the child's lifetime. | Resolve on every message when configured and deny without a verified principal. [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898) excluded working sets on stdio and deferred verified stdio identity to a separate ticket. |

[Ordinary MCP](../../crates/engine/src/mcp_route.rs), GraphQL, explain
and JSON:API must all take the same path through authorization. Cover
direct calls as well as discovery. [WebSocket initialization](../../crates/graphql/graphql-ws/src/protocol/init.rs)
calls `authorize_identity` directly. Run the stage there too. For configured
providers recheck freshness before each operation and subscription poll.
Stop and require reauthorization if the binding expires, changes or the
metadata version retires. A long-lived plan cannot preserve a revoked grant.

Today [Session](../audit.md#what-a-record-means) carries role and variables.
`RoleAuthorization::build_session` filters client input, overlays role
variables and sets `x-mokeql-role`. Reserve provider targets during that
merge, discard conflicts even under role emulation and install the stage
values last. Never let a mapping select a principal or role. Deny any
path unable to establish a trusted principal when a provider is present.
With no provider the stage costs one branch. Install no entitlement cache,
marker tracking, source client or per-request instrumentation in that case.

## Proposed metadata

Register one optional supergraph `EntitlementProvider` in the
[sidecar loader](0023-load-mokeql-kinds-alongside-opendd.md) under
[ADR 0010](0010-metadata-may-diverge-from-stock-v3.md). For example, a
model returning one row per project could supply this filter.

```json
{
  "kind": "EntitlementProvider",
  "version": "v1",
  "definition": {
    "name": "memberships",
    "key": "principal.userId",
    "source": {
      "model": { "name": "access:Memberships", "argument": "userId" }
    },
    "mapping": [
      { "field": "projectId", "collect": true, "type": "Int",
        "sessionVariable": "x-mokeql-project-ids" }
    ],
    "ttlSeconds": 30,
    "maxBytesPerUser": 65536,
    "maxEntriesPerUser": 1000,
    "timeoutMs": 500
  }
}
```

- Bind the verified user ID within its issuer namespace. Reject an
  ambiguous namespace. [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898)
  left any verified stdio identity to a separate ticket.
  Use a separate read-only connector query
  with fixed projection and least-privilege credentials. Never re-enter
  request auth, forward caller headers or use the application result cache.
- Alternatives to `source.model` are `source.file` (a metadata-relative
  JSON file indexed by that same ID, loaded into an immutable map) and
  `source.api` (a fixed HTTPS endpoint with its own credentials, taking
  that ID and returning the same row shape). No caller-selected URL or
  bearer passthrough. Apply one deadline and bound input before buffering.
- At startup and reload reject unknown fields, duplicate providers, keys
  or normalized targets, ambiguous source choices, missing model, connector,
  argument or field, incompatible types, recursive dependencies, invalid
  file data, unsafe endpoints and nonpositive or inconsistent limits.
  Reject non-`x-mokeql-*` targets, identity and role claims, and mappings
  that could export entitlement values through trace baggage. Validate
  live responses against the same types and limits before caching.
- Require `json_session_variables` for lists. With it, the
  [predicate resolver](../../crates/metadata-resolve/src/stages/model_permissions/predicate.rs)
  selects JSON casting and the [planner](../../crates/plan/src/query/permissions.rs)
  checks each array element. Without it the legacy cast rejects arrays.
  For rows 7 and 9, `x-mokeql-project-ids` is `[7,9]`. Use it as the
  right operand of `project_id _in`. An explicit empty collection matches
  no projects. Missing or malformed output denies before planning. Missing
  predicate or preset variables raise `MissingSessionVariable`, while
  [authorization conditions](../../crates/auth/authorization-rules/src/condition.rs)
  can see null. Never infer an unrestricted filter from absence.

[ModelPermissions, TypePermissions and CommandPermissions](../spec/12-permissions.md)
still govern rows, fields and calls. [Role annotations](../roles-and-annotations.md),
per-role catalogs and guardrails keep their existing scope. Entitlements
cannot add tools or grant a role.

## Cache and permission changes

Use one node-local slot per principal, provider and metadata version.
Compare the token marker as part of the full lookup key. On a change,
retire the previous value before refreshing, so switching back to an
older token cannot revive a broader list. Coalesce concurrent misses
only for identical full keys. Bound flights, waiters and source concurrency.
Fence publication against invalidation, newer refreshes and reload. A late
response cannot replace a newer value. Never cache failures or partial data.

Measure TTL from the start of the source read with a monotonic clock.
Hits do not extend it. Reject expired fills. A trusted invalidation removes
the entry on each node and fences outstanding loads. Successful
[metadata reload](../metadata-reload.md#when-a-change-takes-effect) publishes
a fresh empty entitlement cache even if JWT verification is reused.
A failed reload keeps the previous state. File changes take effect at
publication, or on restart for stdio. Ordinary in-flight reads can finish
on their old state.

[ADR 0008](0008-caching-is-opt-in-and-guarded.md) still governs results.
Resolve before any lookup that can serve data. Both [MCP](0008/as-built/236-mcp-result-cache.md)
and [GraphQL](0008/as-built/237-graphql-result-cache.md) already key every
typed session variable, so resolved values enter automatically. Include
the verified principal in the key as well to separate equal lists and
same-subject IDs from different issuers. Preserve role, forwarded headers,
operation, variables, metadata version and write epoch. Require the same
isolation for any future plan cache ([the previous one was dropped](0015/as-built/87-plan-cache.md)).
No cross-user reuse of plans or results. Lower hit rates are the cost.
Role-only catalogs and normalized operations can still be shared.

After refresh from `[7,9]` to `[7]`, even a still-live cached result for
the same user and query must miss. Unchanged values can reuse an otherwise
valid entry. Only opted-in models may cache results. Keep private responses,
leak tests, no errors or partial results, per-model removal and the global
`MOKEQL_CACHE=off` kill switch. Neither result-cache switch bypasses auth.

[ADR 0029](0029-mcp-working-sets.md#authorization-on-every-operation)
requires this stage before create, every page and drop. Changed
entitlements break the binding and retire all sets. Stored rows are never
re-filtered. See the [source eligibility question](0029-mcp-working-sets.md#for-paul-to-confirm).

[Write previews](0030-selective-mcp-writes.md#from-dry-run-to-one-execution)
bind all session variables and effective forwarded headers. Working sets
bind the principal, role and all typed session variables. Forwarded headers
are outside the working-set binding.

For writes, serialize authorization at dispatch with permission changes. Refuse a changed binding even after
confirmation. If a source cannot coordinate revocation with dispatch,
deny writes that depend on it. A fresh cache hit alone cannot prove that
no revocation has intervened.

## Measurement and audit

Keep hits to a bounded lookup and reuse immutable typed values. Add
`entitlement_absent`, `entitlement_hit` and `entitlement_miss` cases to
[`iai_tier1`](../../crates/tier1-cache/benches/iai_tier1.rs), including
key construction and session merge. Compare absent and warm requests
with the same request before the stage. Establish paired counts for new
cases and keep the **3% instruction gate** unchanged. Check the hit path
against that budget before enabling it. Cover marker propagation in
`iai_jwt_verify` on both verification hits and misses.

Use the [latency harness](../spec/02-north-star-and-latency-budget.md)
with Chinook and MCP twins. Report client-observed end-to-end p50 and p99
for absent, hit, cold miss, expiry, token rotation and source failure by
adapter. Compare small and maximum lists, single and concurrent misses,
and audit off/on. Record source calls, hit ratios, bytes and peak memory
across reload. No performance claim accompanies this design.

Count hits, misses, refreshes and failures. Record source latency by
source type and bounded outcome. No role or user names on `/metrics`
by default ([ADR 0020 metrics note](0020/as-built/236-metrics-role-labels.md)).
Exclude lists, principal IDs, markers, raw errors and digests from metrics,
logs, baggage and spans.

Propose **opt-in access audit** through ADR 0030 ticket B's protected
journal. Record the opaque principal, a keyed digest of the typed
entitlements, metadata version, outcome and qualified models touched.
Include permission dependencies and retain model tags for hits that skip
planning. Keep the [lossy HTTP audit](../audit.md) principal-free and
the [durable write audit](0030-selective-mcp-writes.md#always-on-write-audit)
mandatory regardless of this option.

## Threat model

| Threat | Mitigation | Residual risk |
|---|---|---|
| Token claim injection or header override | Allowlist ID and role mappings. Reserve stage names and apply complete values last. | A compromised issuer can impersonate another principal. |
| Webhook widens access | Trust only the configured identity and role contract. Strip conflicting variables and baggage. | The webhook can still assert the wrong identity or role. |
| Stale access after revocation | Fixed TTL, explicit invalidation and fenced refresh. Reload file changes. | Without a signal, live-source revocation can lag by the TTL after the source reflects it. Unpublished files and in-flight reads have separate lifetimes. |
| Poisoning or cross-user leakage | Scope keys by verified principal and provider, check types and version, isolate flights and test equal-role users. | A compromised source can return valid but incorrect grants. |
| Source outage | Bound time and use only fresh exact hits. Deny on failed resolution by default. | Legitimate users lose availability as entries expire. |
| Miss storms | Single-flight per key, admission limits and deadlines. | Distinct users or rapidly changing tokens can still saturate capacity. |
| Oversized lists | Limit bytes and entries before admission. Reject the whole response. | Legitimate large memberships require different predicates. |
| Log or metric disclosure | Redact values and casting errors. Use bounded labels and restrict journal access and retention. | Timing and aggregate activity remain visible. Privileged journal readers can correlate access. |

## Options considered

- **External policy engines (OPA, Cedar, OpenFGA) — rejected by Paul.**
  Existing permission filters remain the enforcement point.
- Permission lists in JWT claims are ruled out. They tie membership changes
  to token replacement. Per-row column masking stays outside scope per spec 12.
- Named policies and role inheritance are deferred. Neither is needed for
  existing filters to read session variables.

## For Paul to confirm

The defaults below are proposals unless marked decided or linked to an As-built note.

1. **Failure.** Fail closed on missing identity or failed resolution without a fresh exact hit. Paul can change this default.
2. **Freshness.** Start at 30 seconds in the proposed 30–60 second range, plus explicit invalidation where supported. Start with a 500 ms source deadline.
3. **Sources.** Ship database model and file first, API second.
4. **Size.** Cap the complete mapped output per user at 64 KiB of compact UTF-8 JSON or 1,000 scalar entries across all variables, whichever comes first. Deny with `ENTITLEMENTS_TOO_LARGE` on overflow. Never truncate. For larger lists or expensive `_in` plans, use a relationship predicate against membership rows or a maintained snapshot table keyed by user ID.
5. **ADR 0020 exception.** Give the entitlement cache a short TTL, no affinity and a 32 MiB cap per node covering keys, values and bookkeeping across metadata versions.

   Is 32 MiB enough for [spec 02's 500,000-session target](../spec/02-north-star-and-latency-budget.md)? With [round-robin routing](0020-session-and-cache-model-for-high-concurrency.md), every node sees every session. For 500,000 distinct users, that leaves about 67 bytes per user, less than a typical full key. At 1 KiB per entry, a node holds about 32,000 users. At the 64 KiB maximum, it holds about 512 before overhead. With requests spread evenly across users, most would miss. A database or API miss costs one source round trip.

   Under this proposal, only absence of a provider switches off the entitlement cache. That departs from [#255](https://github.com/pyowell/mokeql/issues/255) (“with an off switch”) and the `enabled: false` precedent of the [verified-token cache](0020/as-built/156-verified-token-cache.md). Should operators be able to disable the entitlement cache independently and read the source on every request? Either way, a configured stage cannot be bypassed.

6. **Stdio identity for working sets (decided).** [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898) excluded stdio from [working sets](0029-mcp-working-sets.md). A future stdio identity needs its own ticket.
7. **New token.** Key by issuer-scoped user ID, provider, metadata version and token marker or explicit absence. Sessions today retain neither `jti` nor `iat`. For JWTs verified by the engine, carry a digest of the full verified token on verification hits and misses, outside Session. This distinguishes tokens even without [unique JWT IDs](https://www.rfc-editor.org/rfc/rfc7519.html#section-4.1.7) or with equal issue times. For all webhook authentication, including opaque tokens and JWTs verified by the webhook, use a trusted marker returned by the webhook or rely on TTL alone. Tokenless paths use no marker.
8. **UI.** Defer. There is no console today. A later editor needs a choice between a protected management API and reviewed metadata file writes with reload, plus authorized, audited test-as-user.
9. **Revocation.** Should database-model and API sources without a pre-change signal be excluded from [working sets](0029-mcp-working-sets.md#for-paul-to-confirm) and [writes](#cache-and-permission-changes)?
10. **Two live tokens and single-user invalidation.** [As built: entitlement cache](0031/as-built/261-entitlement-cache.md) describes two markers sharing one current grant list. There is no per-user purge endpoint. Single-user refresh does not provide [working-set invalidation](0029-mcp-working-sets.md#owner-lifetime-and-immediate-drop).

## Proposed build tickets

Letters refer to this table.

| Title | Scope | Blocked by | Done when |
|---|---|---|---|
| A. Resolve entitlements after authentication | Reuse the verified principal, carry markers and merge trusted variables on every path. Exercise the interface with a test adapter. | This ADR and ADR 0030 ticket B | Verification hits and misses agree. HTTP, WebSocket and stdio tests cover missing identity, alternative modes and override attempts. No provider adds only a branch. |
| B. Load database and file sources | Validate the metadata kind, parameterized model query, file index, JSON mapping, limits and timeout. | A | Both adapters produce the same filtered rows. Empty, missing, malformed, oversized and unavailable inputs have distinct tested outcomes. Failed reload preserves the last valid state. |
| C. Enable the entitlement cache and stage | Bound and coalesce fills, fence invalidation, isolate result keys, add metrics and run the instruction and latency measurements. Ship configured providers only with this cache. | A and B | Prove isolation across users, rotation, expiry and reload on both frontends. Show one source call per concurrent key, redacted metrics, p50/p99 and an unchanged 3% `iai_tier1` gate. |
| D. Add the API source | Implement authenticated, bounded lookups through the same adapter interface. | C | Match database and file outcomes. Test deadlines, invalid replies, credential isolation and source invalidation. Publish p50/p99. |
| E. Add opt-in access audit | Record cache hits, misses and denials in the protected journal. | C and ADR 0030 ticket B | Verify principal, digest, metadata version and model coverage, redaction and unchanged mandatory write audit. Publish p50/p99 with audit off and on. |
| F. Document a webhook pilot (optional) | Show how to trial the filters with a trusted webhook and migrate to the mandatory stage. | A and B | The guide demonstrates narrow and empty lists, spoof resistance and provider precedence. |
| G. Edit permissions (deferred) | Choose the management path and design authorized test-as-user. | E and Paul's UI approval | Reviewed edits validate before publication and every impersonation is attributable. |

Build tickets filed: [A #259](https://github.com/pyowell/mokeql/issues/259), [B #260](https://github.com/pyowell/mokeql/issues/260), [C #261](https://github.com/pyowell/mokeql/issues/261), [D #262](https://github.com/pyowell/mokeql/issues/262), [E #263](https://github.com/pyowell/mokeql/issues/263), [F #264](https://github.com/pyowell/mokeql/issues/264). [G #280 design](0031/as-built/280-management-path-design.md) awaits Paul's approval before implementation.

## Notes as built

- [As built: entitlement stage after authentication](0031/as-built/259-entitlement-stage.md)
- [As built: database and file entitlement sources](0031/as-built/260-db-and-file-sources.md)
- [As built: webhook pilot and migration to the mandatory stage](../guides/entitlements-webhook-pilot.md)
- [As built: bounded entitlement cache and rollout](0031/as-built/261-entitlement-cache.md)
- [As built: API entitlement source](0031/as-built/262-api-source.md)
- [As built: opt-in access audit](0031/as-built/263-access-audit.md)
- [As built: design for entitlement management and authorized test-as-user](0031/as-built/280-management-path-design.md)
- [As built: access audit availability](0031/as-built/281-access-audit-availability.md)
- [As built: online access audit rotation](0031/as-built/282-access-audit-rotation.md)
- [As built: API entitlement source hardening](0031/as-built/283-api-source-hardening.md)
- [As built: validate an entitlement release and review its permission diff](0031/as-built/286-release-validate-and-diff.md)
- [As built: release approval, reload and emergency rollback](0031/as-built/287-release-binding-and-rollback.md)
- [As built: mandatory preview journal and early refusals](0031/as-built/288-preview-journal.md)
- [As built: reviewed operator grants and revocation](0031/as-built/289-operator-grants.md)
- [As built: trusted issuer lookup for previews](0031/as-built/290-trusted-issuer-lookup.md)
- [As built: private preview listener and two Sessions](0031/as-built/291-preview-listener.md)
- [As built: read-only test-as-user previews](0031/as-built/292-read-previews.md)
- [As built: preview deployment, isolation and latency](0031/as-built/294-preview-verification.md)
