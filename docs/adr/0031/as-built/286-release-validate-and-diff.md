# As built: validate an entitlement release and review its permission diff

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#286](https://github.com/pyowell/mokeql/issues/286) · [G1 design](280-management-path-design.md#validate-before-publication)

The [CLI](../../../metadata/release-review.md) separates offline review
from validation with approved source credentials. Both commands use the
engine's metadata parsers, resolver, schema builders and catalogs. The
[review module](../../../../crates/engine/src/state/entitlements/release.rs)
runs before server initialization. It installs no routes, live caches,
audit sinks or request probes. Only validation uses the startup auth
resolver and checks the issuer, targets and trace policy. It substitutes
two temporary files for configured audit storage.

The file index and digest use the same bounded read. File validation also
rejects entries the runtime would retain as per-subject overflow denials.
The live checks issue read-only lookups through the model and API adapters.
Only a 404 passes the negative API probe. An outage and a successful empty
reply both fail that case. A model cannot distinguish unknown subjects
from empty memberships. The check therefore expects zero rows for both.
Review compares exact mapped variables and reports only counts and classes.
The diff compares enforced model and command rules alongside the role
maps so a repeated role cannot hide an earlier rule. It compares resolved
MCP exclusions for each role even when compact discovery returns identical
`tools/list` responses. The API binding comparison includes the private
address policy. The missing-subject probe shares the endpoint's vetted
client and suppresses transport tracing just like a normal lookup.
Private details participate in comparisons without being printed.

## Defaults for Paul to confirm

- Hash the metadata basename and every declared metadata-relative release
  path, sorted by UTF-8 bytes. Feed SHA-256 the unsigned 64-bit big-endian
  path length, path bytes, unsigned 64-bit big-endian content length and
  exact file bytes for each entry. The directory is outside the digest.
  Today's only external grant input is the provider file. MCP write grants
  are inline and validated by the existing loader. G7 owns the separate
  preview grant file and its independent pin. G2 owns enforcement against
  the bytes loaded for publication.
- **Open question for Paul** — Should the release digest also cover startup
  authentication, preview listener settings and the client CA? G1 excludes
  them, probe inputs and live replies. For G2, require a second approved
  deployment digest covering issuer, audience, verification key versions
  or public key fingerprints, listener policy and client CA fingerprints.
  Bind both digests to the revision and probe evidence. Never publish secret
  bytes. Require fresh approval if either digest changes.
- Require an independent visibility check naming the role, model, field
  and mapped variable in a direct positive membership filter. This catches
  removal and disconnected mappings without a data query. For other
  predicates, check empty-input safety wherever a mapping is referenced.
  Require narrow, empty and missing cases with collection mappings. Fail
  closed for scalar mappings because an empty result cannot satisfy the
  scalar contract. Identify positive membership by the resolved field's
  NDC `in` operator, including when a connector names it differently.
  Require one such guard under AND and every branch guarded under OR.
  This checks empty-input safety for referenced collections, without reading
  application rows or inferring intent from an unrestricted role. Review
  the private diff for literal values and conditional permission details.
