# Configure the private preview listener

Preview requires a Unix engine built with `--features private-preview`
and a separate `MOKEQL_PREVIEW_CONFIG` setting on the HTTP process.
Both are off by default. This listener uses TLS 1.3 with the current
classical ring provider. Deployments requiring hybrid key exchange
should leave preview disabled.
Stdio and the public router have no preview path. The earlier journal,
grant and lookup guides describe their contracts before this listener
existed. Use this guide for activation.

**G4 verifies access only.** A valid request reaches both Sessions and a
protected policy denial. G5 will supply the read plans and CLI. A 403 by
itself cannot distinguish successful setup from a failed check. Verify the
protected records before considering a node ready.

## Prepare the deployment

1. Restrict the socket to a private operator network. Keep public ingress,
   public proxies and port forwarding away from it. Use TCP passthrough
   if necessary. The engine must authenticate the peer itself.
2. Provision a PEM server chain, matching private key, one dedicated
   preview client CA certificate and current PEM certificate revocation
   lists (CRLs) covering the client chain. Never use a public trust
   bundle, the public proxy CA or the server chain as the client CA.
   Require client authentication usage. Record each allowed operator's
   lowercase SHA-256 over the DER leaf from trusted enrollment.
3. [Validate and publish a release](metadata/release-review.md) with a
   provider. Set `MOKEQL_APPROVED_RELEASE_FILE` separately. Without this
   pin ordinary loads allow unreviewed metadata and preview stays closed.
   The release digest excludes startup auth, CA, listener settings, grants
   and live replies. Independently review these and protect their paths.
4. Use auth v4 with one primary bearer JWT mode, a pinned issuer,
   nonempty public `audience` and no alternative modes. Set the OpenDD
   flag `require_jwt_audience_validation_if_aud_claim_present` to true.
   Keep strict audience validation on every public verifier sharing
   signing keys, including during rollback. Configure the ordinary
   [protected MCP policy](mcp-oauth.md) where applicable. Use only
   trusted keys or a fixed HTTPS JWKS endpoint.
5. Configure the [trusted issuer lookup](trusted-issuer-lookup.md).
   Set its resource to a distinct canonical HTTPS identifier ending
   in `/mcp`. Exclude it from every public audience and public MCP
   resource. Issue a single string `aud` equal to that private resource
   for both preview paths. Require signed `mokeql:preview`, all lookup
   scopes for the operator role, and for MCP, `mokeql:read` and the
   ordinary additional role scope. Both lookup replies must independently
   pass their role policy, including MCP scopes on MCP. Require a trusted
   string `x-mokeql-user-id` and exact default role agreement. Use
   distinct HTTPS URLs and credential environment names for lookup and
   membership. Do not deploy if the issuer reuses subjects across tenants.
6. [Review and pin operator grants](operator-grants.md). Have a protected
   deployer authenticate and supply the independent reviewer. Restrict
   writes to settings and pins separately from grants. The engine trusts
   this channel. It cannot detect replay of an old file together with
   its pin. Preserve revision history. Review escaped Unicode identities
   and check the grant character restrictions, including a single provider
   separator at most and no plus sign in a subject.
7. Provision one dedicated [preview journal and checkpoint](preview-journal.md)
   per process under separate controls. Keep both files owner-only and
   use absolute paths. Document retention, backups, incident access and
   rotation before enabling the listener.

## Start and verify

Point `MOKEQL_PREVIEW_CONFIG` at a protected JSON file like this synthetic
example. Replace the example fingerprint and all deployment placeholders.
Relative input paths resolve from the process working directory.

```json
{
  "address": "127.0.0.1:9443",
  "tls": {
    "chain": "preview-chain.pem",
    "key": "preview-key.pem",
    "clientCa": "operator-ca.pem",
    "crl": "operator-crls.pem"
  },
  "issuer": "https://issuer.example",
  "reviewer": {"issuer": "https://issuer.example", "subject": "reviewer"},
  "certificates": {
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef": "support"
  },
  "grants": "grants.json",
  "grantPin": "reviewed-grants.sha256",
  "lookup": "issuer-lookup.json",
  "journal": "/audit/preview.log",
  "checkpoint": "/checkpoints/preview.head"
}
```

Check for `private preview listener ready`. A missing dependency, TLS
configuration failure or busy socket leaves preview unavailable. Correct
the configuration and restart. The public socket binds independently.

With a verified client and a bearer token, POST only
`{"target":"reader-a"}` to `/graphql` or `/mcp`. Send no Origin,
forwarded identity, session headers, query string or extra fields.
Look for intent, verified pair, target lookup and denied outcome under
one attempt ID. The journal now includes `certificate_sha256` as 32
bytes, `ticket` and `expires_at_ms`. Only operator entitlement decisions
belong in access audit. Confirm that missing or revoked certificates
cannot reach HTTP and unauthorized subjects cannot reach intent.

## Reload and revoke

Isolate all preview nodes before changes. On Unix send SIGUSR1 to a
**confirmed running preview process** to replace the grant file and
independent pin together. The registered handler reloads the two startup
paths with the same protected reviewer. Without that handler the signal
can terminate a process. A failed replacement closes grants. Correct the
inputs and signal again. Restart for a different reviewer, lookup,
credential, TLS material, CRLs or certificate bindings. For urgent
revocation block ingress and terminate old connections first. A CRL file
edit alone does not update a running verifier.

SIGHUP retires preview before metadata validation. While the listener
is installed, removing strict public audience validation rejects the
entire reload to prevent public replay of preview tokens. Failed or unpinned
publication keeps preview closed even if the public server retains its
old generation. Publish an approved provider again and verify each node.
Metadata rollback never replaces grant inputs. If the journal fails,
withhold traffic and follow the journal recovery procedure. Never replay
an incomplete attempt. Unset the preview setting and restart to disable.

## Defaults for Paul to confirm

The [as-built note](adr/0031/as-built/291-preview-listener.md) lists the
open decisions on binding, audience, admission, limits, TLS and signals.
