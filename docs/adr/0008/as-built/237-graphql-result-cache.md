# As built: GraphQL result cache

Under [ADR 0008](../../0008-caching-is-opt-in-and-guarded.md).

## Research

With [`preserve_order` enabled](../../../../Cargo.toml#L173),
[serde_json 1.0.157’s `Value::sort_all_objects`](https://docs.rs/serde_json/1.0.157/src/serde_json/value/mod.rs.html#892-916)
recursively sorts object keys in Rust string order, including inside arrays.
Array elements keep their positions. Without the feature, objects already
have sorted keys and the method does nothing.

In http 1.4.2, [`HeaderMap::get_all`](https://docs.rs/http/1.4.2/src/http/header/map.rs.html#865-890)
returns a view whose [iterator](https://docs.rs/http/1.4.2/src/http/header/map.rs.html#2909-2953)
yields every value separately in insertion order, including duplicates.

[BLAKE3 1.8.5](https://docs.rs/blake3/1.8.5/src/blake3/lib.rs.html#1048-1053)
hashes successive updates as one byte stream.
[`mokeql_cache::Key::new`](../../../../crates/mokeql-cache/src/lib.rs#L21-L66)
starts with the little-endian `u64` generation. It prefixes each subsequent
field with its byte length as a little-endian `usize`. Fields are operation,
role, session variables, sorted arguments, then each lowercase header name,
its value count and each raw value in order. A missing header bypasses the
cache. The key stores the write epoch alongside the digest.

## Which operations can share bytes

[Issue #237](https://github.com/pyowell/mokeql/issues/237) uses the
[MCP result cache](236-mcp-result-cache.md) installed by the engine.
Absent policies and the process kill switch leave the original handler
in charge. No shipped model opts in. SIGHUP publishes an empty store and
fresh counters. Outstanding fills still belong to the retired generation.

The GraphQL **key** covers the frontend, normalized operation name and
selection, canonical variables, role, every typed session variable, headers,
generation and local write epoch. Response aliases and field order matter.
Argument names are sorted, with nested order preserved for legacy ordering
expressions. The digest covers the normalized values even when they came
from literals or defaults. There is no raw-text lookup or family key.

Authentication, pre-parse hooks, persisted-query resolution and normalization
precede lookup. A hit returns an **entry**'s shared JSON bytes and uses
the counters attached at admission. Planning and response serialization
are skipped. Pre-response hooks still see the response. The metadata
loader warns about pre-parse and pre-response hooks at build time.
There is no separate post-parse hook in this version.

Only direct model roots with an owned tier 1 operation are candidates.
Commands, conditional type branches, operation directives, mixed
introspection and the tier 1 off build take the regular execution path.
Before planning, the runtime keys every present header in the union of
the catalog's policies, connector argument presets and pre-NDC hooks.
The key also covers baggage added by authentication webhooks.
An unrelated model can cause an extra miss. The set of present names
itself participates in the digest, so an absent header cannot match an
entry admitted with that header.

On a miss the shared coverage walk checks roots, local relationships,
remote joins and permission predicates. Ambiguous or uncovered targets
run the existing plan without cache headers. A required header absent
from the request gives the covered operation a **bypass reason** of
`missing-header`. The shortest TTL, greatest downward jitter, smallest
entry limit and any opt-out from coalescing apply. The store runs the
same [flights](../../0018-request-coalescing-at-the-connector-client.md)
as MCP. No response with errors is admitted. Covered mutations and
subscriptions report a bypass without entering a flight.

## Session and memory bounds

The key retains a digest and a write epoch. Headers, credentials and
session maps live only for the request or its active execution. Idle
connections acquire no cache state. Counters are bounded by metadata.
GraphQL and MCP spend the same 24 MiB per model, 32 MiB weighted target
per generation and 48 MiB process reservation limit. These limits cover
weighted entries, not RSS. A full model can return `capacity` before the
store reaches its target. The first fill in a new write epoch still
invalidates older entries synchronously. External writes rely on expiry.

[Spec 02](../../../spec/02-north-star-and-latency-budget.md) uses result caching
off for its 500,000-session workload. This path installs no store. The
capacity, tail, memory, overload and scaling targets remain unmeasured.

## One-core HTTP measurement

The [trimmed harness report](237-graphql-result-cache.json) keeps all
216 runs in execution order. One large boat sandbox ran Chinook on
Postgres through ndc-postgres, the release engine on core 0 and the
client on cores 1–7. The repo's latency-harness ran `album_by_id` at
concurrency one with 200 warm-ups and 1,600 measured requests per fresh
engine. The client added a fixed-width `x-mokeql-sample` header before
timing each request. Only the miss arm incremented it. The two policy
arms keyed that header on Albums with a 60 s TTL and no jitter.
Scrapes confirmed one warm-up miss and 1,799 hits, or 1,800 misses.
The other arms had no policy. Each even round reversed the previous
order and each new pair rotated it. All 345,600 measured requests succeeded.

| Arm | Median p50 (µs) | Median p99 (µs) |
| --- | ---: | ---: |
| Main 99fb17e | 330.00 | 525.55 |
| Head without policy | 321.75 | 544.05 |
| Hit | 52.80 | 110.00 |
| Miss including fill | 355.80 | 562.35 |
| Main control A | 331.35 | 534.80 |
| Same main binary B | 329.80 | 539.25 |

Median changes from the 36 within-round ratios follow. Dividing the
columns above would discard the pairing.

| Comparison | p50 | p99 |
| --- | ---: | ---: |
| Hit vs miss | −85.04% | −81.00% |
| Hit vs main | −83.94% | −79.70% |
| Miss vs main | +9.65% | +8.26% |
| No policy vs main | +2.11% | −1.48% |
| Control B vs A | −0.68% | +4.18% |

Hits beat both alternatives in every round. Cold fills cost more at
both percentiles. The same-binary p99 ratio ranged from 0.79 to 1.64, and the
no-policy ratio from 0.71 to 1.36. The control’s median p99 change was
+3.60% in odd rounds and +4.51% in even rounds. Both no-policy medians
were within 3% of main. The control variation makes small latency
differences inconclusive.

The new `iai_graphql_uncovered` bench sent a warm request for Notes
while only Articles had a policy. With the bench registered on both
revisions, Callgrind counted 272,243 instructions on main and 272,666
on this branch (+0.155%). The existing 3% gate is unchanged.
