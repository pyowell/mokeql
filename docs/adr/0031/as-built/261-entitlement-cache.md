# As built: bounded entitlement cache and rollout

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#261](https://github.com/pyowell/mokeql/issues/261)

## Authorization and invalidation

Declaring a [provider](../../../metadata/entitlement-provider.md) opts in
to the stage and its cache. The internal preview flag remains accepted
for existing deployments. Without a provider there is no entitlement
cache, marker computation or extra middleware. Fail closed is the only
policy. noAuth and stdio still lack a verified principal.

The [cache](../../../../crates/engine/src/state/entitlements/cache.rs)
belongs to one bound provider and metadata generation. The key within
that namespace is the exact [verified issuer and subject](../../0030/as-built/258-principal-and-journal.md)
plus the marker, including explicit absence. The model and file read
only the subject within the single issuer. This permits two live markers
to use **one** current list. A new marker removes the old grants before
the source read. Successful refresh remembers the new and last filling
markers. A third marker displaces the oldest. Returning to a prior token
can never select an older list. A missing webhook marker relies on TTL.

Concurrent requests for the same key share the complete result or denial.
A different marker waits and rechecks the slot. This serializes reads for
one principal so a slow reply cannot overwrite a newer one. Leader
cancellation frees the slot and denies waiters. Flights are request state,
bounded separately at 256 leaders and 256 waiters per principal's flight.
Excess demand denies. A queued request keeps one deadline across marker
changes. No lock is held over source I/O. With `cacheBytes` set to zero,
admission, coalescing, metrics and retirement still apply, but completed
fills leave no stored grants.

- TTL starts at the source read, uses monotonic time and never slides.
  Database revocation for one user can lag by one TTL after the source
  reflects it. There is no purge endpoint. A file edit requires reload.
  Do not rely on TTL for working sets or write dispatch.
- Reload swaps in the new routes and empty cache before retiring the old
  cache. Dispatch can never select a generation already marked retired.
  A source read in progress may finish but cannot populate the successor.
  An old request still awaiting admission or authentication when retirement
  occurs gets HTTP 403 if it then begins a lookup. A failed reload leaves
  the prior generation intact, including grants that allowed access.
- Every successful reload with a provider in **either** generation starts
  closing all retired WebSockets immediately, including older generations
  still in the normal 60 s grace period. Even an unchanged declaration can
  load different file contents, model definitions or permissions.
  Operations and polls reauthenticate without holding the init-state
  read lock over I/O. The cost of each poll includes a JWT verification,
  roughly 38k extra instructions for the [marker](259-entitlement-stage.md),
  or a webhook round trip, plus the entitlement lookup and Session merge.
  The subscription test observes one fill across initialization and polls.
- OAuth checks read and selected-role scopes before the stage, then checks
  the final Session. An under-scoped token gets the OAuth challenge.
- [ADR 0008](../../0008-caching-is-opt-in-and-guarded.md) still controls
  result caching. On configured HTTP routes with a result policy, the
  result key includes the verified issuer and subject in addition to
  all typed variables. The principal is excluded from ordinary Session
  serialization. The two-route test holds role, user-ID claim and grants
  identical across subjects, then changes the same subject's grants.
- The aggregate metrics reset with the generation. Fill duration has two
  fixed labels, source type and outcome (`success` or `denied`). Both
  cache switches leave authorization mandatory.

## Sizing and source load

[Spec 02](../../../spec/02-north-star-and-latency-budget.md#high-concurrency)
models 500,000 distinct subjects. Under per-request round robin each node
can see all of them, despite holding only 50,000 connections at the ten-node
floor. The proposed [ADR 0020 exception](../../0020-session-and-cache-model-for-high-concurrency.md)
gives each node 32 MiB, or 67.1 bytes per subject. The one-row file fixture
with a JWT marker and one collected string ID charges **1,521 bytes** on
boat. The cap holds 22,060 such entries per node. The ADR's 1 KiB example
(32,768 entries) is optimistic because bookkeeping alone starts at 1 KiB.
At most 512 maximum-size 64 KiB JSON payloads fit before overhead.
The weighed bound includes principal, two markers, indexes,
typed arrays, strings and map overhead. It is not an RSS limit. The immutable
file index is separate metadata.

The [Rust simulation](../../../../crates/engine/tests/entitlement_sources.rs)
uses a seeded aggregate Poisson stream of 50,000 requests/s, uniform subject
selection and global round robin. This models independent exponential gaps
averaging 10 s per session. Start empty, warm for 60 s and measure for 300 s
(15,002,843 requests). Instant fills, one marker, no failures or invalidations.
Compare unlimited space with FIFO at the measured one-row charge. Calls/s equal
50,000 × miss share, before coalescing. No fleet run.

| Nodes | TTL | TTL alone | Source calls/s | 32 MiB hits | Source calls/s |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 30 s | 75.06% | 12,469 | 4.41% | 47,793 |
| 1 | 60 s | 84.84% | 7,581 | 4.41% | 47,793 |
| 10 | 30 s | 23.08% | 38,459 | 4.41% | 47,794 |
| 10 | 60 s | 37.71% | 31,144 | 4.41% | 47,794 |

The [23% estimate](https://github.com/pyowell/mokeql/issues/261)
holds before eviction. With uniform demand, eviction dominates at this
size. Longer TTL increases revocation lag and helps only if entries survive.
Sticky routing could improve locality at the cost of load balancing.
A shared tier adds coordination and another round trip. These remain options
for Paul. The simulation is reproducible on boat with
`cargo test --release -p engine --test entitlement_sources entitlement_hit_ratio -- --ignored --nocapture`.

## Paired client latency

One release binary on boat, nine interleaved arms, 100 warm-up rounds
then 2,000 samples per arm. Rotate the starting arm each round. Time a
persistent HTTP request to `/graphql` for `{ __typename }` through the
last response byte. Both controls omit the provider. JWT verification is
warm with two allowed roles. A hit reuses one token. Misses rotate three
verified tokens to force a new read and insertion. Off sets storage to
zero. The model uses a synthetic loopback connector including the projected
subject check. Both sources return one string ID except the large case.

| Arm | p50 µs | p99 µs |
| --- | ---: | ---: |
| Control | 120.0 | 204.8 |
| File off | 123.2 | 207.0 |
| File miss | 126.1 | 211.2 |
| File hit | 122.4 | 206.3 |
| Model off | 201.8 | 334.1 |
| Model miss | 200.0 | 330.9 |
| Model hit | 124.6 | 203.8 |
| Model hit, 1,000 IDs | 520.9 | 805.3 |
| Control twin | 127.1 | 208.7 |

The paired controls differ by **7.1 µs at p50** and **3.9 µs at p99**.
Treat these gaps as the noise floor for this run. Both one-row hit
medians fall within it. The large list still incurs per-role copying
and Session merge. Other compilation was running
on the same sandbox. These observations do not predict database latency
or establish a speedup. Reproduce with
`cargo test --release --locked -p engine --test entitlement_sources paired_source_latency -- --ignored --nocapture`.

## Defaults for Paul to confirm

- Declaring the provider alone enables the stage. The former
  `--unstable-feature entitlement-sources` flag is an accepted no-op.
- Allow 256 concurrent source fills per node for the active generation
  and 256 waiters per fill. At the simulated demand of about 47,800 source
  calls/s, mean concurrency reaches 256 at **5.4 ms** per read on one
  node (256 ÷ 47,800) or **53.6 ms** with ten evenly loaded nodes.
  Bursts can saturate sooner. Excess fills and waiters are denied
  immediately without queuing. Hits and joins within the waiter limit
  still work when the fill slots are full.
- Node-local cache, 32 MiB weighed cap, FIFO and 30 s TTL (30–60 s).
  Setting `cacheBytes` to zero disables storage independently.
- Two remembered markers, TTL-bounded single-user staleness, no admin hook.
- Check scope before provider I/O. Close retired sockets whenever either
  generation has a provider. Keep fail closed, including the HTTP 403 for
  old requests that reach lookup only after retirement.
- [Source limits](260-db-and-file-sources.md) include the fixed 32 MiB file
  cap and wire limit of 16 times the per-user byte cap, minimum 64 KiB.
