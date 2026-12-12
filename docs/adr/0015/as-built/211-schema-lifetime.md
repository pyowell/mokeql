# As built: schema lifetime in the normalized-query cache (#211)

Under [ADR 0015, tier 1 caches](../../0015-tier-1-caches.md) for [#211](https://github.com/pyowell/mokeql/issues/211).

The engine still calls `Tier1Caches::for_schema`. The cache now owns one schema
reference for its metadata version. A new version starts with empty normalized
entries and an empty persisted-query store. The old constructor kept a strong
reference even when no query had run.

## Ownership

Each cached operation keeps its schema alive through an `Arc<Schema<GDS>>`. Moving the
`Arc` leaves the [schema at a stable address](https://docs.rs/stable_deref_trait/1.2.1/src/stable_deref_trait/lib.rs.html#185-189).
A local newtype around `Operation<'s, GDS>` derives `Yokeable` without changing
`lang-graphql`. The [yoke-derive 0.8.2 covariance check](https://docs.rs/yoke-derive/0.8.2/src/yoke_derive/lib.rs.html#272-323)
requires the compiler to accept shortening `'s`. The `'static` on the newtype
inside `Yoke` represents the erased borrow.

On a miss, [yoke 0.8.3's `try_attach_to_cart`](https://docs.rs/yoke/0.8.3/src/yoke/yoke.rs.html#310-329)
calls the normalizer with a borrow of that schema. The closure can consume the
parsed query and borrow the session, request and flags because
[`normalize_request`](../../../../crates/graphql/frontend/src/steps.rs#L38-L44)
ties only the schema lifetime to its output. A validation error returns before
an entry exists.

[`get`](https://docs.rs/yoke/0.8.3/src/yoke/yoke.rs.html#385-388) lets a caller
borrow `&'a Operation<'a, GDS>` for the lifetime of its borrow of the cached
handle. An in-flight request can keep that handle after eviction. When the last
handle goes away, [Yoke drops the operation before the schema `Arc`](https://docs.rs/yoke/0.8.3/src/yoke/yoke.rs.html#80-94).
The schema is freed when its last strong reference goes away. No reference
leads from the schema back to the caches.

Both text and persisted-ID misses call `Tier1Caches::normalize`. Insertion
checks that the handle belongs to this schema. A hit clones only the shared
operation handle and, for an ID, its text. The exact keys, validation, ID
fallback and the `off` build keep their previous behavior.

## Reclamation and isolation

The offline tests use weak schema references. On main the probe still upgraded
after the empty cache dropped and after the last reader of a populated cache
finished. The regression tests retire 32 empty and 16 populated caches. For
each populated cache the first text and registration miss, then both lookups
return the original handles (32 cold misses and 32 hits across the 16 versions).

The eviction test forces both keys out under the real byte bound, drops the
cache and reads a schema annotation through the last hit. It runs in its own
test process because [Moka defers destruction of removed values](https://docs.rs/moka/0.12.16/src/moka/cht/map/bucket.rs.html#689-703)
while concurrent readers can still see them ([#220](https://github.com/pyowell/mokeql/issues/220)). A separate test removes
`AlbumByID` from the new schema. The ID alone misses. Both the text and
registration fail validation, and the old version still serves its hits.

## Cost

The normalized cache retains its 32 MiB weighed bound and the persisted store
its 16 MiB bound. Each distinct normalized operation adds one schema pointer
(8 bytes on the measured target) in the existing allocation. The schema
itself is shared. Retained readers can extend the life of a retired schema.
No session or connection owns a new allocation. This preserves the stateless
session model in [spec 02](../../../spec/02-north-star-and-latency-budget.md).
The 500,000-session targets H1–H6, including memory per idle session and loaded
tail latency, remain unmeasured here.

The latency harness's `hit-rates` replay of the variables workload (10,000
sendings per request) predicts 48,910 hits and 1,090 misses starting with an
empty normalized-query cache. This models an unbounded cache. It does not
count live HTTP hits or evictions.

### Instructions and memory on Boat

On a Boat `large` sandbox (Linux x86-64), `iai_tier1` compared the branch
with `09da3c575`. All 38 cases passed the unchanged 3% instruction gate.
These are medians over the 12 queries, in instructions.

| Stage | Main | #211 |
| --- | ---: | ---: |
| Normalize uncached | 29,353 | 29,306.5 |
| Normalized hit | 1,214 | 1,214 |
| Miss overhead | 2,484 | 2,500 |

Hit instructions were unchanged for all 12 queries. Every miss added 16
instructions (at most 0.72%). The miss benchmark still measures key
construction, failed lookup, allocation and insertion. It also measures
cloning the schema reference and attaching the pre-normalized operation.
Setup now fills the same 63 other keys before preparing the incoming
operation, in request order. The old order triggered a mimalloc slow path on the array relationship miss
([#221](https://github.com/pyowell/mokeql/issues/221)).

On the same Boat `large` sandbox, `tier1_memory` filled a separate cache
for each schema. The old mixed fill put operations from six schemas in one
cache. Across the six fills, dhat measured 23.82–36.54 MiB of live heap at
31.98–32.00 MiB of weight. The object relationship case reached 1.14 times the weighed bound.
The weigher estimates heap from text length, so 32 MiB is not a hard heap
limit. The aggregate ratio over 123 normalized operations was 48.48 bytes
per byte of text, within the existing factor of 49.

### Client latency

The paired comparison for [#211](https://github.com/pyowell/mokeql/issues/211)
uses the one-core, concurrency-one profile of `chinook.json`, `variables.json`
and `persisted.json` with tracing off. Each of five rounds runs main and the
branch on the same Boat `large` sandbox, alternating their order, with a fresh
engine, 5 seconds of warm-up and 20 seconds of measurement per variant. The pull
request reports the client p50 and p99 and median within-round ratios.
Other core counts and concurrency levels are unmeasured.
