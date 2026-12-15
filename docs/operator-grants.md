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
For example, `grants.json` could contain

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

- Use one issuer and tenant per file. Use `graphql` or `mcp` for each
  grant. Each target is a subject under the operator's
  exact issuer and tenant. Use the signed subject, never an email alias,
  display name or Session variable. Case, issuer trailing slashes and
  Unicode composition matter. The engine never trims or normalizes.
  Use 1–512 UTF-8 bytes for each identity part, tenant, ID and ticket.
  Whitespace, controls and the pattern characters `* ? [ ] { } ( ) ^ $ + | \ %`
  are forbidden.
- Every field is required. Unknown fields, duplicate keys, other versions
  and trailing input fail. The entire file including whitespace must fit
  in 65,536 bytes.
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
A replacement counts as removal and addition. Review the private source
diff too, including every operator, target, expiry and ticket. Even an edit
to whitespace or the basename changes the digest. The directory can change.
Use the same [digest framing as a release](adr/0031/as-built/286-release-validate-and-diff.md#defaults-for-paul-to-confirm)
with just this one file. Protect the output and the private diff.

## Approve and replace

1. Serialize deployments, verify the active base and require independent
   approval of the complete candidate. Match the issuer and tenant to
   the deployment. The reviewer cannot be any operator in the candidate.
   Reload enforces both checks. Offline review has no deployment settings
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
   Protect the deployer and require fresh review to reinstate access.

## Defaults for Paul to confirm

- **Require expiry and a ticket?** Require a future UTC Unix millisecond
  timestamp and a ticket reference. Carry both into the protected attempt
  record. Expired grants can be removed from the base during review.
- **Reload separately?** Yes. A grant change cancels pending previews
  without retiring ordinary entitlement caches and WebSockets. Metadata
  reload and SIGHUP do not load operator grants.
- **What defines a single tenant?** Require an explicit expected tenant
  even for an issuer with no tenant concept. The [trusted issuer lookup](trusted-issuer-lookup.md)
  must attest that exact tenant for both principals. Without this evidence,
  or if the issuer reuses subjects across tenants, keep preview off.
