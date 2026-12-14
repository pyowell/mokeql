# As built: database and file entitlement sources

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#260](https://github.com/pyowell/mokeql/issues/260)

## One source per generation

[EntitlementProvider v1](../../../metadata/entitlement-provider.md) is a
supergraph kind. The [sidecar loader](../../../../crates/mokeql-metadata/src/lib.rs)
splits it out before OpenDD and checks the JSON flag for collections and non-string scalars.
The [engine loader](../../../../crates/engine/src/state.rs) resolves it against
the same metadata as the schema. Startup and reload bind one verified
issuer to the subject index. Alternative modes cannot select another
issuer's rows. Unverified identities still fail closed.

[Reload](../../../../crates/engine/bin/engine/reload.rs) used to select a
live auth configuration by matching flags after building the candidate.
That could restore old grants. Weak references now cover only the
verification policy. The worker selects that policy first, binds a new
stage with the candidate generation, then publishes the routes. Removing
the provider drops the stage. A failed file read or validation keeps the
previous routes, file and generation. The [live test](../../../../crates/engine/tests/metadata_reload.rs)
changes only the file on a warm connection and checks the discovery bytes
before and after the provider's lifetime.

The [file adapter](../../../../crates/engine/src/state/entitlements.rs)
indexes validated rows by exact subject at load time. This immutable index
belongs to the metadata. No request adds entries. The [model adapter](../../../../crates/engine/src/state/entitlements/model.rs)
runs a separate query for every request, including verified-token hits.
Both count escaped JSON bytes before copying values. Even after overflow,
the loader rejects the entire file if any mapped field is invalid.
Empty collections produce an empty filter operand. Missing, malformed and unavailable
results deny the request. Only overflow has a distinct public message,
`ENTITLEMENTS_TOO_LARGE`. The [request tests](../../../../crates/engine/tests/entitlement_sources.rs)
exercise the same GraphQL row filter against both sources.

The executable requires the internal experimental flag and a declaration.
Without a provider it installs no source, client or extra middleware.
Production rollout waits for [#261](https://github.com/pyowell/mokeql/issues/261),
including cache isolation, invalidation and metadata retirement. The API
source belongs to [#262](https://github.com/pyowell/mokeql/issues/262).

## Connector path

- **Resolve once per metadata version.** Look up the qualified name in
  [`Metadata.models`](../../../../crates/metadata-resolve/src/stages/types.rs#L36).
  Follow `model.source` to the [collection and connector](../../../../crates/metadata-resolve/src/stages/models/types.rs#L28).
  Map key and projected fields through `source.type_mappings[model.data_type]`
  as in [`model_view`](../../../../crates/mcp/src/visibility.rs#L245).
  Use each mapped column and the key’s [`get_eq_operator(supported_ndc_version)`](../../../../crates/metadata-resolve/src/stages/object_types/types.rs#L260).
  Reject missing mappings or equality operators. A declared model argument
  uses `argument_mappings` and requires a result field with the argument's
  model name. Both query forms project the subject key. Compare every
  returned key byte for byte with the verified subject before mapping any
  grants. A single discrepancy denies the entire lookup, including when a
  connector's collation ignores case.
- **Bind values only.** Scope the [verified subject](../../../../crates/auth/hasura-authn-core/src/principal.rs)
  to its issuer. For field equality use a [binary comparison](../../../../crates/plan-types/src/expression.rs#L151)
  with a typed JSON scalar, or a variable with [one binding set](../../../../crates/plan-types/src/execution_plan/query.rs#L19)
  when [supported](../../../../crates/metadata-resolve/src/stages/data_connectors/types.rs#L459).
  Keep projection and aliases fixed. [`make_ndc_query_request`](../../../../crates/execute/src/execute/ndc_request.rs#L10)
  selects v0.1 or v0.2. Serialize the [inner request](../../../../crates/execute/src/ndc/client.rs#L361)
  and POST JSON to `query` appended to the [read URL](../../../../crates/metadata-resolve/src/stages/data_connectors/types.rs#L318).
- **Isolate the read.** Use [configured connector headers and connector name](../../../../crates/execute/src/ndc.rs#L194)
  with no project ID and set [`ndc_models::VERSION_HEADER_NAME`](../../../../crates/execute/src/ndc/client.rs#L753)
  to `0.1.0` or `0.2.0` respectively. Avoid caller headers, [plugins and shared flights](../../../../crates/execute/src/ndc.rs#L82).
  The [ordinary transport](../../../../crates/execute/src/ndc/client.rs#L828) injects trace headers
  and [buffers HTTP errors](../../../../crates/execute/src/ndc/client.rs#L907) without the success body cap. Disable redirects,
  discard non-2xx bodies and bound chunks before appending under one deadline.
- **Validate before granting.** Require exactly one [RowSet with present rows](../../../../crates/rowset-writer/src/rows.rs#L35).
  An empty array can yield an empty collection. Reject missing, duplicate,
  null or mistyped fields and overflow through the same mapper as the file.
  Return [`Denied`](../../../../crates/auth/hasura-authn/src/entitlements.rs#L29)
  without exposing source errors or partial grants.

## Paired miss baseline for #261

This measurement predates the additional subject projection and exact
comparison. On boat at `7b1a6c717`, the release [request harness](../../../../crates/engine/tests/entitlement_sources.rs)
sent one authenticated GraphQL `{ __typename }` at a time over persistent
loopback HTTP. Each of 2,000 measured rounds sampled all four arms in
rotating order after 100 warm-up rounds. Timing starts before the client
sends and ends after the full body arrives. All arms share one binary
and a warm JWT verification policy per server. The two controls both omit
the provider. Each source yields one string ID. Every model request
includes a round trip to a synthetic loopback NDC peer. There is no
database execution time in these measurements.

| Arm | p50 (µs) | p99 (µs) |
| --- | ---: | ---: |
| No provider | 37.941 | 87.152 |
| File | 38.662 | 89.287 |
| Model | 63.668 | 138.588 |
| No provider, same-binary repeat | 38.642 | 87.824 |

The file median is 0.721 µs above the first control and 0.020 µs above
the second. The model round trip adds about 25 µs at the median.
One independent Callgrind process was running during the paired sample.
These numbers are a small-fixture
baseline for the cache ticket. Measure again with the same arms when
adding hits and use a real connector workload before projecting savings.

Reproduce on boat with
`cargo test --release --locked -p engine --test entitlement_sources paired_source_latency -- --ignored --nocapture`.
The [instruction bench](../../../../crates/engine/benches/iai_entitlements.rs)
adds file and model cases with warm verification through Session creation.

## Defaults for Paul to confirm

- Deny above 65,536 compact JSON bytes or 1,000 scalar entries per user.
- Use a 500 ms model deadline and reject configured timeouts above 10,000 ms.
- Store the file as a metadata-relative JSON object from subject to rows.
- Deny a missing file key. Treat zero model rows as an empty collection,
  even for an unknown subject. With an empty list, `_in` matches no rows
  but `_nin` alone would grant unrestricted access.
- Start with model and file sources, then add the API in #262.
