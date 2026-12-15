# As built: private HTTP working-set pages

[ADR 0029](../../0029-mcp-working-sets.md) · [#298](https://github.com/pyowell/mokeql/issues/298)

## Single-node publication

A trusted HTTP host constructs one [owner node](../../../../crates/engine/src/mcp_route/owner/pages.rs)
with its local ID, authoritative singleton membership and [owner lifetime
authority](295-owner-lifetime.md). A second publisher in the process is
refused, including while old routes still hold its slot. Membership is a
deployment assertion. Separate processes cannot detect one another.
The stock binary has no synchronized revocation authority. It continues to
mount the ordinary route. Metadata alone cannot make a JWT eligible.

Use `Node::publish` for the initial router and each successful publication,
including a change to file grants or an identical reload. Keep the current
router on failed validation. Each router carries its own generation before
authentication. Publication advances the epoch under the store lock and
retires all sets before returning the new router. Old requests cannot borrow
a new epoch. Publish changes to the immutable index and router together.
On loss of coordination close the authority signals. Drain the node for
shutdown or a membership change. There is no forwarding or affinity on
ordinary reads.

The default mount has no private dispatcher. On an enabled mount a bounded
HTTP envelope read selects the private route. It reuses Origin, JWT or
OAuth verification, scope checks, the entitlement stage and session
selection. A provider must supply the immutable file index for this
publication. Resolve it directly on every private operation, including
discovery and retries. This bypasses cached grants and in-flight fills.
Without a provider the stage adds no variables. Owner checks use the
original token and enclosing login, verified issuer and subject, role and
every final typed variable.

## Defaults for Paul to confirm

- **Status** — ADR 0029 is `accepted` while the enforcement design is
  proposed. Should that status stand? It is unchanged here.
- **Sources and revocation** — Should database-model or API entitlement
  sources qualify in future? Both stay ineligible for both stores. The
  store checks the bound provider type at reservation and reload even
  if the resolver offers direct reads. Unknown providers fail closed. File
  changes take effect only at coordinated publication and retire every
  principal's sets. Refresh does not transfer ownership.
- **Configuration and bounds** — `McpConfig.definition.workingSets` takes
  `roles`, `setRows`, `setBytes`, `memoryThreshold`, `maxLeases`,
  `principalSets`, `principalRows`, `principalBytes` and `nodeBytes`.
  An empty role list or missing limit disables the feature. Zero leases
  selects memory only. No production sizes or counts ship. Restart to
  resize the store. A different budget at reload disables the feature
  instead of creating a second budget. A create has a 15-minute deadline.
  Each connector response is limited to the smaller of the configured
  HTTP bound and twice the set byte limit plus 4 KiB. Reserve 32 times
  that latter bound per slot for temporary work including decoded rows,
  tags and response encoding. These estimates need measurement in E,
  especially for nested rows. They are not RSS results.
- **Discovery** — Both HTTP eras add `create_working_set` and
  `drop_working_set` to eligible per-model and compact lists. Both use
  `{"readOnlyHint":true,"openWorldHint":false}` per ADR 0016. They manage
  private, ephemeral snapshots and never write to the source. The
  prebuilt private variant has a separate validator and zero modern
  `ttlMs`. Lists never include handles or pages. Stdio has only its
  ordinary tools, rejects unknown tools with `-32602` and returns the
  missing-set error for private resource URIs when configured. With the
  section absent, the existing unknown-resource reply is unchanged.
- **Paging** — Create takes `tool`, `arguments` and optional `pageSize`
  (100 by default, 1–1,000). Only one visible model read passes the
  compiled decoder and planner. No procedures, commands, aggregates,
  recursive saves or client-supplied rows. The successful result has
  `structuredContent.uri`. Read that URI with `resources/read`. Modern
  clients mirror the entire URI in `Mcp-Name`. Follow `nextUri` in the
  JSON text until null. Drop the original URI to get
  `structuredContent.dropped` equal to true.
- **Cursor lifetime** — The [versioned cursor](../../../../crates/engine/src/mcp_route/owner/store/cursor.rs)
  seals the handle, next ordinal, page size, metadata version and epoch
  with ChaCha20-Poly1305, a fresh nonce and authenticated owner and URI
  binding. There is no page map or separate cursor TTL. All continuations
  share the set's 15-minute sliding idle deadline and hard owner deadline.
- **Errors** — Use the [ADR error split](../../0029-mcp-working-sets.md#mcp-errors).
  Invalid nested queries return `WORKING_SET_INVALID_QUERY`. Known tool
  errors are HTTP 200 with `isError` and one safe text block. Inaccessible
  drops use `WORKING_SET_NOT_FOUND`. Reads use `-32602` for inaccessible
  sets and bad cursors, `-32603` for temporary failures. Authentication
  and overload keep their transport errors.
- **Audit** — With access audit enabled, append one protected entitlement
  record before dispatch or delivery. Direct file reads count as fills.
  The optional `working_set` field distinguishes create, read and drop
  admission and refusals at that point. A later refusal, such as a quota
  failure, appends a second protected record with the refusal and the
  same entitlement outcome. A stage denial precedes handle resolution and
  has no model tags. Authorized reads and drops reuse the create's sorted
  model and permission dependencies. Rows, input arguments, URIs,
  cursors, bearer tokens and lease locators stay out of the journal.

## Storage and isolation

Creation bypasses the decoded-call cache, shared results and connector flights.
Each projected row goes through the [owner store](296-owner-node-store.md)
as compact raw JSON to preserve exact numbers. Only a single bounded
connector response with columns and local relationships qualifies.
Refuse remote joins, remote predicates, nested aggregates and connector
hooks before dispatch because they can exceed the reservation or supply
an alternate response.
For [Postgres leases](297-vendored-postgres-connector.md) build with
`postgres-leases` and pair the qualified connector name, query URL, private
directory and raw capability response through `Node::pair_postgres` before
publication. The resolved version and plan must agree with that pairing.
An unsupported spill refuses the whole create. The result-cache kill switch
does not remove working sets. Private HTTP responses use
`Cache-Control: private, no-store`.

[HTTP tests](../../../../crates/engine/tests/mcp_working_sets.rs) exercise
the two eras. [Stdio tests](../../../../crates/engine/tests/mcp_stdio.rs)
run the child with the same role enabled.
