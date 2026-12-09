# As built: verified-token cache counters at /metrics, and the load test's measured hit ratio (#166)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 3 ("JWT verification caching") and open question 9 (the default lifetime and byte cap are proposals the load test tunes). Ticket [#166](https://github.com/pyowell/mokeql/issues/166). It counts what [#156](https://github.com/pyowell/mokeql/issues/156) built ([as-built note](156-verified-token-cache.md)) and reports it in [#135](https://github.com/pyowell/mokeql/issues/135)'s load test ([as-built note](135-first-load-test.md)). **No setting changed**: the cap is still 32 MiB and the lifetime 30 s. The run's report is [166-verified-token-cache-counters.json](166-verified-token-cache-counters.json), beside this note.

## What was built

**Counters in the cache** (`crates/auth/hasura-authn-jwt/src/verified_token_cache.rs`, MokeQL's own file). Each cache that is on counts, in relaxed `AtomicU64`s of its own:

| Counter | Counted when |
|---|---|
| hits | a lookup is served from the cache |
| misses | a lookup is not: no entry, or an entry from replaced keys, past its lifetime or `exp`, or before its `nbf` |
| inserts | a verified token is stored (it has a whole-number `exp`, its `nbf` has passed, and its lifetime has not ended) |
| evictions, `size` | moka removes an entry to stay under the byte cap, **or turns a new entry away** for it (moka's `RemovalCause::Size` covers both: its TinyLFU admission can refuse a newcomer rather than evict an older entry) |
| evictions, `expiry` | moka removes an entry at the end of its lifetime (the earlier of `exp` and 30 s) |
| evictions, `key_change` | the keys changed and every entry was dropped (`invalidate_all`) |

The evictions come from moka's eviction listener; a token stored again over its own entry (two misses of the same token at once) is a replace, not an eviction, and is not counted. The gauges are moka's own `entry_count()` and `weighted_size()`, and the cap. Like moka's, they and the eviction counts move when moka runs its pending work (on its reads and writes), so an eviction near a step's end can land in the next step.

**On the request path** there is one relaxed `fetch_add` per lookup (a hit or a miss) and one per insert. No lock is taken. The node's totals come from a registry the caches join when they are built, behind a mutex that only a new cache and a `/metrics` read take. A cache dropped when a config is loaded again moves its counts into the registry's retired totals, so the counters never go back.

**Export.** The engine had no metrics to reuse: its OpenTelemetry export is traces only (`opentelemetry-otlp` with the `trace` feature alone), and nothing else counts. The smallest path was a new route: `GET /metrics` serves the totals in the Prometheus text format (`crates/engine/src/routes/metrics.rs`, one `.merge` in `routes.rs`; the text is written by `crates/auth/hasura-authn-jwt/src/metrics.rs`). Like `/health`, it reads no body, needs no authentication and names no token, user or role.

```text
mokeql_jwt_verified_token_cache_hits_total 16642
mokeql_jwt_verified_token_cache_misses_total 21034
mokeql_jwt_verified_token_cache_inserts_total 21034
mokeql_jwt_verified_token_cache_evictions_total{cause="size"} 7509
mokeql_jwt_verified_token_cache_evictions_total{cause="expiry"} 12435
mokeql_jwt_verified_token_cache_evictions_total{cause="key_change"} 0
mokeql_jwt_verified_token_cache_entries 22975
mokeql_jwt_verified_token_cache_weighed_bytes 33553160
mokeql_jwt_verified_token_cache_max_bytes 33554432
```

(Each family also has its `# HELP` and `# TYPE` lines; the figures shown are one step's counts, not a real reading.)

**The harness** (`crates/latency-harness/src/cache_stats.rs`, new). The open loop reads every node's `/metrics` just before the first step and at each step's end (beside its RSS reading). A step's figures are the end reading less the start one, summed over the nodes: hits, misses, the hit ratio, inserts and evictions by cause, with the entries and weighed bytes at its end. They go into each step of the open-loop report (`StepReport::token_cache`) and the `fleet` report (`Point::token_cache`, and on each level the median over the rounds, `Level::token_cache`), next to the JWT span figures and the harness's ideal ratio. The judging code is unchanged. A node that does not answer within 2 s gives no reading. That step and the next then have no figures, which happened only in steps where the node had collapsed (below).

## Tests

| What | Test |
|---|---|
| Hits, misses (absent, past `exp`, before `nbf`), inserts, entries and weighed bytes | `hits_misses_and_inserts_are_counted` |
| Only a stored token is an insert; a replace is not an eviction | `only_what_is_stored_counts_as_an_insert` |
| Eviction by size: every insert is held or evicted, and the weighed size stays under the cap | `evictions_by_size_are_counted` |
| Eviction by expiry (a 1 s entry, moka's timer) | `evictions_by_expiry_are_counted` |
| Eviction by a key change | `entries_dropped_by_a_key_change_are_counted` |
| Totals over two caches, a cache that is off adds nothing, a dropped cache keeps its counts | `the_totals_add_every_cache_and_keep_what_a_dropped_one_counted` |
| The text format | `every_count_and_gauge_is_one_sample`, `every_family_has_its_help_and_type_first` |
| End to end through the engine's router: a token's first request is one miss and one insert, its second a hit | `crates/engine/tests/token_cache_metrics.rs` |
| The harness parses the engine's lines, adds nodes, takes step deltas and round medians, and a node without the route gives no reading | `cache_stats::tests` |

## The run

| | |
|---|---|
| Command | `cargo xtask load-test -- --rounds 1 --steps 10,30,50,60`, after `cargo xtask pr`, in one `.github/boat/run` on a boat large sandbox (8 vCPU, Linux x86-64) |
| Build | main at `a6650db` with this ticket's changes uncommitted on top (`engine_dirty: true`) |
| Time | 2026-12-09, 14:39 to 15:15 UTC. The load test took 38 min 41 s with its release build |
| Scale | 50,000 sessions per node, the workload's token mix (`crates/latency-harness/workloads/fleet.json`), HS256, one round. Every pass of `fleet` ran (one node on HTTP/1.1 and HTTP/2, two nodes, overload, over the bound, cache full), each once |
| Cache | the defaults: 32 MiB, 30 s |
| Stated rate | 3,160 req/s (the calibration's closed loop at concurrency 64) |
| Infrastructure failures | none |

One round is not spec 02's five paired rounds: this run measures the cache, not H1 to H6, and its verdicts are not a result. The node collapsed earlier than in #135's run (the two-node pass from its 50 % step, the overload pass from C_rps), so those steps have no cache figures. The node was too busy to answer `/metrics` within 2 s.

## The table: one node, HTTP/1.1, 50,000 sessions, cap 32 MiB

Each step is 20 s. "Ideal" is the harness's share of requests whose token a cache with no byte bound would have held (`IdealHits`), the figure #135 reported. Hits and misses add up to the step's requests to within 0.1 % (37,676 lookups against 37,712 requests at 60 %).

| Step | Goodput req/s | Hit ratio (counted) | Ideal | Misses = inserts | Evicted, size | Evicted, expiry | Entries at end | Weighed bytes at end |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| single-user (40 req/s, 200 sessions) | 38 | 88.6 % | 89.3 % | 195 | 0 | 191 | 185 | 268,068 |
| 10 % | 311 | 13.2 % | 13.5 % | 5,410 | **0** | 6,562 | 7,068 | 10,327,580 (31 % of cap) |
| 30 % | 943 | 24.4 % | 24.6 % | 14,246 | **0** | 4,178 | 17,049 | 24,903,024 (74 %) |
| 50 % | 1,572 | 42.4 % | 44.5 % | 18,106 | **2,638** | 9,735 | 22,472 | 32,810,528 (98 %) |
| 60 % | 1,886 | 44.2 % | 51.6 % | 21,034 | **7,509** | 12,435 | 22,975 | 33,553,160 (100 %) |

The JWT span split agrees: may-hit requests 6.4 to 10.7 µs at p50 against must-miss 24.6 to 46.3 µs.

Other passes, for the same question:

| Pass, step | Hit ratio (counted) | Ideal | Evicted, size | Weighed bytes at end |
|---|---:|---:|---:|---:|
| HTTP/2, 50 % | 30.8 % | 31.1 % | 73 | 33,444,268 |
| HTTP/2, 100 % (collapsed: 61,020 errors) | 39.4 % | 40.6 % | 2,475 | 20,135,176 |
| Two nodes, 10 % / 30 % (two caches, 64 MiB together) | 8.8 % / 24.8 % | 9.0 % / 24.9 % | 0 / 0 | 18,379,900 / 49,730,960 |
| Cache filled first, HTTP/1.1, 10 % | 15.8 % | 16.5 % | 0 | 10,099,984 |
| Cache filled first, HTTP/2, 10 % | 14.7 % | 15.7 % | 0 | 9,942,076 |

## What it says

- **Do evictions by size occur at the load test's token count? Yes, from the 50 % step.** Below it, the tokens used within the last 30 s fit: the counted ratio matches the ideal to within 0.3 points, so the byte cap is not what limits the hit ratio there. The lifetime does: a session at 10 % sends a request about every 160 s, far past 30 s. At 50 % the cache reaches its cap (98 %) and 2,638 entries are evicted or turned away, which costs 2.1 points of hit ratio. At 60 % it is full (33,553,160 of 33,554,432 bytes, 22,975 entries), 7,509 are evicted or turned away, and it costs 7.4 points (44.2 % counted against 51.6 % ideal). #135's ideal ratio rose to 58 % at 70 %, so the gap would grow with the rate. This run did not separate evictions of resident entries from new entries moka refused. Either way the cache was at its cap.
- **What an entry weighs.** The workload's HS256 tokens make an entry of 1,460 bytes (33,553,160 ÷ 22,975, the weigher's 256 + 4 × the token's length), so 32 MiB holds about 22,975 tokens. The fill's figure was 22,944.
- **The full-cache runs are full only at their zero-connections reading.** The fill's 22,944 entries expire 30 s later, so the 10 % step of those runs starts from a cache the fill no longer holds (11,031 expiry evictions in it). This changes nothing in #135's H3 figure, which is read before the steps.
- **Readings fail where the node has collapsed.** Steps whose requests timed out (the overload pass, the two-node 50 % and 60 % steps) have no cache figures, because `/metrics` did not answer within 2 s. #164's admission control would also shed `/metrics` under overload unless it is exempt like `/health`.

## What cap would hold C_conn tokens (a recommendation for Paul, not a change)

To keep a token for every one of C_conn sessions, the cap must hold C_conn entries: **cap ≥ C_conn × (256 + 4 × token length)**. With spec 02 H2a's floor, C_conn = 50,000, and this workload's tokens (1,460 bytes an entry), that is **73.0 MB (69.6 MiB)**. **72 MiB** holds 51,695 such entries (3 % to spare). The extra memory is about 40 MiB per node, a fixed cost of about 839 bytes per session at 50,000 sessions, which H3 does not count against its per-session figure (#135's method). At H2a's 5,000 req/s, each of the 50,000 sessions sends about 3 requests in 30 s, so a node at C_conn would use every entry.

The cap is in bytes and the weight grows with the token, so the figure depends on the issuer. A token of 800 bytes (the RS256 bench tokens of #156) weighs 3,456 bytes, and 50,000 of them need about 165 MiB. A cap stated as "C_conn tokens" would need the token size, or a cap per entry count beside the byte cap. Raising the default, and by how much, is Paul's decision (ADR 0020, open question 9). Below the cap, the hit ratio is set by the 30 s lifetime and each session's rate, which no cap changes.

## Gate

The hit path gains one relaxed `fetch_add` and one more pointer to follow (the cache's entries are now behind an `Arc` the registry can watch). `iai_jwt_verify` and the rest of the instruction-count gate run in the pull request's Checks (`cargo xtask bench-gate`, 3 %, unchanged). The pull request gives the result.

## Technical choices Paul can overrule

- **`GET /metrics` in the Prometheus text format, with no authentication.** This is a new public route. Spec 13 names metrics but no export, and the engine had none. It was the smallest path the ticket allowed for. Its name and whether it needs authentication are product questions.
- **The metric names** (`mokeql_jwt_verified_token_cache_*`, with a `cause` label of `size`, `expiry` or `key_change`) are provisional. The ticket asks them to follow #164's naming, and #164 is being built at the same time and has set none. They are defined once in `crates/auth/hasura-authn-jwt/src/metrics.rs`, and the harness parses the same lines (`cache_stats.rs`, pinned by a test on each side), so a rename touches those two files.
- **`key_change` is a third cause** beside the ticket's size and expiry, because moka reports `invalidate_all` removals too.
- **The engine depends on the JWT crate renamed `authn-jwt`**, as `tier1-cache` does with the auth core crate, so the new engine code does not name the upstream crate. That added 2 matches in `crates/engine/Cargo.toml` and 1 in `Cargo.lock`, both allowlisted with their reason.
- **The counters share a cache line** across cores. On one core, as in this run, that costs nothing to see. On many cores the hit counter is a shared atomic; padding or per-core counters can come if a run shows the contention.

## Boat starts used

| # | What |
|---|---|
| 1 | `.github/boat/run`: `cargo xtask pr` stopped at `cargo check` (a type that did not coerce), 43 s; sandbox deleted |
| 2 | `.github/boat/run`: `cargo xtask pr` passed in 7 min 00 s (855 tests), then the load test above; sandbox deleted after 2,806 s |
