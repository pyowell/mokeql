# As built: read-only test-as-user previews

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#292](https://github.com/pyowell/mokeql/issues/292) · [Design](280-management-path-design.md) · [Operator guide](../../../preview-listener.md)

A preview answers one question about the current approved generation.
What can the authenticated operator and the issuer-verified target both
read? The operator keeps their signed role. The target gets their own
attested default role. Neither identity becomes a reusable session.

The [private listener](291-preview-listener.md) still requires both
`private-preview` and `MOKEQL_PREVIEW_CONFIG`. The HTTP process attaches
the published schema, metadata and MCP catalog at startup and on reload.
The public router, stdio, admission and result-cache switches are unchanged.
A generation with lifecycle plugins cannot supply preview reads.

## What leaves the process

The [gateway](../../../../crates/engine/src/state/entitlements/preview/gateway.rs)
keeps G4's grant, certificate, tenant, scope and generation checks. G3
acknowledges intent before issuer and entitlement lookups, then the
verified pair before target entitlement resolution. The two Sessions
are built independently. The journal acknowledges the qualified model
list before data dispatch and the terminal outcome with those same
models before release. Discovery uses an empty list. The protected
record describes the completed read. It cannot prove client delivery.

- [GraphQL](../../../../crates/engine/src/state/entitlements/preview/read/graphql.rs)
  checks the whole document, then normalizes it under each role.
  Both selections must be the same single list root and scalar columns.
  Each Session binds its own permission predicate through v3 planning.
  Removing just predicates and limits must leave identical local plans.
  A single NDC query carries their conjunction and the stricter bound.
  For projects 7 and 9 versus 9 and 12, only 9 matches. No unrestricted
  rows are fetched for local comparison. Extra columns, missing values,
  unexpected shapes or overflow withhold the entire reply.
- [MCP](../../../../crates/mcp/src/preview.rs) accepts only discovery.
  Both roles must have the same read tool kind and complete published
  definition, including descriptions, schemas, relationships and enums.
  A matching model tool name must also resolve to the same model.
  Compact discovery omits a model descriptor with different model names.
  No Command, procedure, tool call, working set or other method runs.
  The server returns no omitted names or counts.
- [Cache isolation](../../0008-caching-is-opt-in-and-guarded.md) tightens
  G4 for the operator too. The preview verifier starts with fresh key
  state per generation and disabled verified-token storage. Fixed keys and
  JWKS refresh coordination stay local to that verifier. Both resolvers have their
  own flights and zero storage. The operator retains the real token marker
  and access audit. Target decisions go only to G3. No public tier 1
  lookup, result probe, fill, validator or connector flight participates.
  Schema and role discovery inputs are immutable. The private connector
  pool forwards no caller headers and rejects redirects. It must obtain a
  node-wide URL permit without queuing and hold it through the last byte.
  Responses carry `Cache-Control: private, no-store`.
- [Tests](../../../../crates/engine/src/state/entitlements/preview/tests/reads.rs)
  use a pinned synthetic release, both protocol versions, both tool modes,
  disjoint fields and models, overlapping row filters, a recording connector,
  ordinary cached traffic, stale token state and generated mTLS material.
  No new public metrics or per-session storage. The deployment and latency
  qualification stays with G6.

## Defaults for Paul to confirm

- Require `readOnly.models` and a matching `readOnly.releaseDigest`
  on the protected listener. Deny GraphQL on absent or stale approval,
  including a new release that reuses an approved model name. Independently review the database
  authority, collection, operators and connector for every approved
  release. A protocol query alone cannot prove server-side behavior.
  Refuse model arguments, presets, relationship predicates, indirect
  selections and every operation outside the scalar list subset.
  Require both catalog exposures even on GraphQL. Only the schema limit
  argument is supported. A required client filter therefore denies.
- Use at most 25 rows and honor any lower client limit, default or maximum
  on either role. Keep G4's five-second work budget and 64 KiB request
  and reply bounds. Apply the lower of 64 KiB and the configured connector
  response bound to the NDC body. Preserve shorter source deadlines.
- Use the private JSON envelopes in the operator guide. Print the label
  `Preview, intersection of operator and target` followed by formatted
  GraphQL data or the tool-list result. Modern discovery uses zero TTL
  and private scope. Legacy discovery omits the modern envelope fields.
  The CLI defaults to modern, takes credentials from files, caps each
  input at 64 KiB and times out after twelve seconds. A target alone
  retains G4's diagnostic denial. No partial results or raw errors.
- Add a feature-enabled build, Clippy and offline test pass to the
  existing CI job, keeping the default build and instruction gate.
  This ticket leaves CI and xtask unchanged.

### Threat model

These three policy decisions from #292 remain open.

| Threat | Conservative mitigation | Residual risk and question for Paul |
|---|---|---|
| A live entitlement source can mistake preview for target activity | Keep the existing request contract, restrict source logs and correlate with protected preview records. Disable preview where attribution is mandatory and ambiguous. | Time and principal can coincide with a real request. Should live sources require a separate authenticated preview credential or purpose signal? |
| A compromised deployer can replace policy, trust material or the read destination | Separate review of release and grant pins, listener settings and credentials. Restrict runtime storage to read-only releases and use read-only database authority. | A deployer controlling both content and pins can defeat these checks. Should a second authority sign a deployment digest covering these inputs? |
| Preview journal readers can correlate both people and accessed models | Restrict owner-only journal files, checkpoints and backups independently. Keep identities and model evidence out of ordinary signals. Require a retention and rotation policy before activation. | Protected records still reveal relationships. Who may read them, for how long, and should additional encryption be mandatory? |
