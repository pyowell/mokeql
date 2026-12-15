# Review operator grants

**Preview is off.** The offline command below cannot publish a file or run
a preview. No server option, metadata kind, HTTP route or MCP tool enables
test-as-user. The reload procedure describes the internal interface for
[#291](https://github.com/pyowell/mokeql/issues/291).

An operator grant permits one authenticated principal to request a preview
for specific subjects on one frontend. It conveys no role, entitlement,
write permission or right to see data outside the operator's own access.

## Prepare the file

Keep one immutable UTF-8 JSON file per revision in private deployment
storage outside the metadata release. Give the engine read-only access.
Use regular files for the grants and the approval pin. This example
shows `grants.json` for a review at 2029-12-31 12:00 UTC. Replace the
example expiry with a timestamp within the next 24 hours.

```json
{
  "version": "v1",
  "grants": [
    {
      "id": "g-1",
      "operator": {"issuer": "directory", "subject": "support"},
      "frontend": "graphql",
      "tenant": "north",
      "targets": ["reader-a", "reader-b"],
      "expiresAtMs": 1893456000000,
      "ticket": "OPS-42"
    }
  ]
}
```

- Use `graphql` or `mcp` for each grant. Each target is a subject under the operator's
  exact issuer and tenant. Use the signed subject, never an email alias,
  display name or Session variable. Case, issuer trailing slashes and
  Unicode composition matter. The engine never trims or normalizes.
- Every field is required. Unknown fields, duplicate keys, other versions
  and trailing input fail. Check the [proposed limits](#defaults-for-paul-to-confirm)
  before staging a file.
- Enumerate at least one distinct target per grant. The operator cannot
  be a target of that grant. For the same operator and frontend, a target
  can appear only once. Use a fresh ID for every edit. Keep the private
  review history to prevent ID reuse across revocations and restarts.
- To revoke the last grant, publish `{"version":"v1","grants":[]}`.
  Use this as the initial base for first review too.

## Review offline

```sh
mokeql release grant-diff approved/grants.json candidate/grants.json
```

The command validates both files and prints the base and candidate SHA-256
digests, then counts added and removed grants and their target entries.
A replacement counts as removal and addition. **Review requires the private
source diff.** Only that diff identifies each operator, target, expiry
and ticket. Even an edit to whitespace or the basename changes the digest.
The directory can change.
Use the same [digest framing as a release](adr/0031/as-built/286-release-validate-and-diff.md#defaults-for-paul-to-confirm)
with just this one file. Protect the output and the private diff.

## Approve and replace

1. Serialize deployments, verify the active base and require independent
   approval of the complete candidate. Match the issuer and tenant to
   the deployment. The reviewer's verified issuer must exactly match
   the pinned issuer, even for a removal. For a pin of `directory`,
   `directory/`, `Directory` and other namespaces all fail. The reviewer's
   subject must differ from every operator subject in the candidate.
   Reload enforces these checks. Offline review has no deployment settings
   or authenticated reviewer. Record the actor, authenticated
   reviewer, base, candidate digest, time and validation results privately.
   Supply the reviewer principal from that protected review process.
   Never let the file author or a preview request assert the reviewer.
2. Store the approved candidate digest in a separate read-only pin file
   under independent write controls. Use exactly 64 lowercase hex digits
   with at most one final LF. Never generate this pin on the serving node.
   Keep it separate from the metadata approval pin.
3. Isolate preview traffic on every node before replacement. Stage immutable
   inputs, then invoke the internal reload on each node. A failed load
   keeps preview closed. Check allow and deny cases, record each outcome
   and keep stale or unverified nodes isolated. Revocation cannot recall
   data already released.
4. For [metadata rollback](metadata/release-review.md#emergency-rollback)
   leave the current grant file and its approval in place. On restart load
   that pair independently. Restoring an older grant file with the current
   pin fails. Restoring both old inputs can replay a previous approval.
   The deployer must verify the current approved revision against protected
   history on every restart and require fresh review to reinstate access.
   The engine has no durable replay history. An old pair can still pass
   while its grants are unexpired.

## Defaults for Paul to confirm

- **File scope and size.** Use one pinned issuer and one expected tenant
  per file. Limit the file to 65,536 bytes including whitespace.
- **Character policy.** Use 1–512 UTF-8 bytes per identity part, tenant,
  grant ID and ticket. Reject whitespace, controls, Unicode format and
  default-ignorable characters (including zero-width and bidi controls),
  and `* ? [ ] { } ( ) ^ $ + | \ %`. Subjects alone may contain a single
  literal `|` between a provider and ID, as in `auth0|abc123`. Both
  parts must be nonempty. Match the whole subject exactly.
- **Review output.** Keep the diff to digests and aggregate counts.
  Reviewers need the private source diff to assess individual changes.
- **Require expiry and a ticket?** Require both. Set `expiresAtMs` to UTC
  Unix milliseconds strictly in the future and at most 24 hours from
  validation. Review and publication both check this limit. Restarting
  never extends the timestamp. Carry expiry and ticket into the protected
  attempt record.
- **Expired grants.** A running publisher denies the expired grant.
  **One expired grant rejects the entire candidate on restart or reload,**
  including otherwise valid grants. Remove expired grants before restarting
  or reloading. Offline review accepts an expired base for this purpose.
- **Failed reload.** Even a rejected replacement cancels pending attempts
  and denies new ones until a reviewed file loads successfully.
- **Reload separately?** Yes. A grant change cancels pending previews
  without retiring ordinary entitlement caches and WebSockets. Metadata
  reload and SIGHUP do not load operator grants.
- **What defines a single tenant?** Require an explicit expected tenant
  even for an issuer with no tenant concept. The [trusted issuer lookup](trusted-issuer-lookup.md)
  must attest that exact tenant for both principals. Without this evidence,
  or if the issuer reuses subjects across tenants, keep preview off.
