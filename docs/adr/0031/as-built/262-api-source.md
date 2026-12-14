# As built: API entitlement source

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#262](https://github.com/pyowell/mokeql/issues/262)

## Request and failure handling

The [API adapter](../../../../crates/engine/src/state/entitlements/api.rs)
implements `EntitlementResolver`. One [binding](../../../../crates/engine/src/state/entitlements.rs)
creates a private client for that provider and generation. It accepts the
verified issuer and subject as the complete JSON request. A sensitive
Authorization header carries the service credential. There is no caller
header map, request plugin, automatic proxy, redirect or retry. Failures
return bounded denial categories. The [wire contract](../../../metadata/entitlement-provider.md#api-example)
includes examples for operators.

The client caps the declared length and checks remaining capacity before
copying each chunk. The duplicate-aware decoder rejects trailing input.
Each row must match both identity fields byte for byte and supply exactly
the mapped fields. The same mapper as the other sources checks types,
cardinality and compact output size. A final monotonic time check rejects
results that cross the deadline during synchronous parsing or mapping.

The [cache](261-entitlement-cache.md) owns coalescing, refresh on token
rotation, TTL and reload fencing. The [API tests](../../../../crates/engine/tests/entitlements/api.rs)
change a grant after the first fill, read the cached grant at 20 seconds
and see the replacement at 30 seconds. There is no single-user purge
endpoint. Retiring a generation clears its entries and denies new lookups.
The [shared GraphQL test](../../../../crates/engine/tests/entitlement_sources.rs)
gets authors 7 and 12 from all three sources and HTTP 403 with
`ENTITLEMENTS_TOO_LARGE` when only one entry is allowed.

## Defaults for Paul to confirm

- Allow 500 ms for the full lookup, configurable from 1 to 10,000 ms.
- Cap both the incoming body and the mapped output at 64 KiB each.
  Cap the total mapped scalar count at 1,000. Operators can lower either
  limit. Repeated issuer and subject fields count toward the wire limit.
- Use file semantics. The endpoint returns 404 for an unknown principal.
  An explicit 200 with `[]` represents a known principal with no grants.
  An unknown principal must not get an empty exclusion list under `_nin`.
- Require HTTPS for all metadata URLs. A dev-dependency constructor
  pairs a loopback address with a synthetic token for tests and benches.
- Resolve `bearerToken.valueFromEnv` on each load. A missing or invalid
  credential rejects the candidate. Fail closed remains the only policy.

## Repository precedents

- **Secret resolution.** OpenDD advertises `valueFromEnv` in its
  [schema](../../../../crates/open-dds/src/lib.rs#L79), but
  [`EnvironmentValue`](../../../../crates/open-dds/src/lib.rs#L36)
  expects an already resolved `value`. The [API declaration](../../../../crates/mokeql-metadata/src/entitlements.rs)
  therefore resolves the reference itself. The [write journal](../../../../crates/engine/src/write_journal.rs#L245)
  reads required settings only when enabled and reports a generic fault
  if either is absent.
- **HTTP.** [ADR 0031](../../0031-mandatory-entitlement-stage.md#proposed-metadata)
  specifies a fixed HTTPS endpoint with separate credentials and no caller
  bearer token. The [model adapter](../../../../crates/engine/src/state/entitlements/model.rs#L50)
  rejects URL credentials and disables redirects. Its [reader](../../../../crates/engine/src/state/entitlements/model.rs#L258)
  requires HTTP 200 and checks each chunk against the remaining byte
  budget before appending it. One deadline covers the lookup.
- **Principal binding.** [Authentication](../../../../crates/auth/hasura-authn/src/entitlements.rs#L181)
  requires one unambiguous issuer across authentication modes. The
  [model adapter](../../../../crates/engine/src/state/entitlements/model.rs#L291)
  checks the issuer before dispatch, queries by verified subject and
  rejects the entire response if any row lacks that exact subject.

## Paired client latency

The [release harness](../../../../crates/engine/tests/entitlement_sources.rs)
on boat sent one GraphQL `{ __typename }` request at a time over persistent
HTTP, measuring through the last response byte. All eleven arms ran in one
binary. Each round rotated the first arm. After 100 warm-up rounds each
arm contributed 2,000 measurements. JWT verification was warm. The API
returned one string ID. Misses cycled three valid tokens for one subject
to force refresh and insertion. Hits reused one token. Both controls
omitted the provider.

| Arm | Idle p50 (µs) | Idle p99 (µs) | During compilation p50 (µs) | During compilation p99 (µs) |
| --- | ---: | ---: | ---: | ---: |
| Control | 41.778 | 101.168 | 40.955 | 130.388 |
| API miss | 88.023 | 199.510 | 91.127 | 344.208 |
| API hit | 46.827 | 114.993 | 46.615 | 146.778 |
| Control twin | 44.643 | 103.923 | 43.109 | 127.804 |

The first run overlapped compilation of the instruction gate. After
review, the harness selected the API by its declaration instead of its
display label. The second run used that harness on the idle sandbox.
Its controls differed by 2.865 µs at p50 and 2.755 µs at p99. The API
round trip used a synthetic loopback peer, excluding TLS and remote
processing. These timings describe this workload only. Reproduce with
`cargo test --release --locked --workspace --test entitlement_sources paired_source_latency -- --ignored --nocapture`.

## Instruction stability

The added [`iai_entitlements` case](../../../../crates/engine/benches/iai_entitlements.rs)
keeps storage off and performs one real loopback lookup. Setup freezes
the JWT maintenance clock, warms the connection and verifier, then drains
pending verifier maintenance. The measurement includes the client, peer,
response validation and Session merge.

Ten separate `cargo bench --locked --workspace --bench iai_entitlements`
executions on boat with the gate's linker flags measured 184463, 184418,
184409, 184463, 184480, 184467, 184533, 185417, 184413 and 185417
instructions. Median 184465, full range 1008 instructions (0.55%).
Two readings were about 950 instructions above the median. All readings
are included. This spread was below 3% on this run.
