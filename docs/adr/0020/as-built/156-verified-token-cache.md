# As built: JWT keys built once, the JWKS cache and the verified-token cache (#156)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 3 ("JWT verification caching") and open question 9 (resolved by Paul on 2026-12-08), and the "Auth, JWT" row of [spec 02](../../../spec/02-north-star-and-latency-budget.md) (10 µs p50 / 50 µs p99). Ticket [#156](https://github.com/pyowell/mokeql/issues/156). The baselines are [#154](https://github.com/pyowell/mokeql/pull/154)'s ([as-built note](153-jwt-rs256-3072.md)).

## What was built

All of it is in the JWT crate under `crates/auth/`. The new code is MokeQL's own modules (`verified_token_cache.rs`, `jwks.rs`, `prepared.rs`, `cache_tests.rs`). The upstream files it touches (`jwt.rs`, `lib.rs`, the crate's `Cargo.toml`, and the `lib.rs` of the auth crate that resolves the auth config) carry the MokeQL notice.

- **Keys built once.** Each JWT config value keeps its own state: the fixed key's decoding key, the JWKS cache and the verified-token cache. Resolving the auth config builds the fixed key (`JWTConfig::prepare`, called for every JWT mode, alternative modes included). A key that fails to build is not kept, so each request reports the error as before. JWKS keys are built at each fetch. No request parses a PEM or a JWK.
- **JWKS cached per URL.** Freshness comes from `Cache-Control: max-age`, clamped to 60 s to 24 h, with 5 minutes as the default. Refreshes are joined: one fetch per URL at a time, and requests that waited for it use its result. A fetch never starts less than 10 s after the last one finished, so made-up `kid`s cost no fetches. While a refresh runs, stale keys are served without waiting. When a refresh fails, the last good keys are used for up to 24 h after their fetch, and the failure is recorded as an event on the request's span. Before #156, every JWT request in `jwkFromUrl` mode fetched the key set.
- **Verified tokens cached.** The cache is a moka `sync` cache, as in [ADR 0015](../../0015-tier-1-caches.md)'s tier 1 caches. Reads take no global lock, and eviction is O(1) per operation. Each rule is enforced in code and has a test:

| Constraint (ADR 0020, section 3) | As built | Test |
| --- | --- | --- |
| Key: digest of the full token | SHA-256 over the audience-validation mode (one byte) followed by every byte of the token | `a_token_that_differs_by_one_byte_misses`, `a_token_that_differs_by_one_byte_is_verified_in_full_and_fails`, `the_context_is_part_of_the_key` |
| An entry holds the verified result, not the token | The claims the identity is built from, plus `exp`, `nbf` and the key generation | |
| Lifetime: the earlier of `exp` and a maximum, 30 s by default | `until = min(exp, insert time + maxLifetime)`; moka drops the entry at that time | `a_verified_token_hits_until_its_exp`, `an_entry_lives_at_most_the_maximum_lifetime`, `the_maximum_lifetime_is_a_setting` |
| `nbf` and `exp` re-checked on every hit | Every hit compares the clock with `until` and `nbf` | `nbf_is_rechecked_on_every_hit` |
| Never cache a token without `exp` | No whole-number `exp`, no entry. A token whose `nbf` is still ahead is not cached either | `a_token_without_a_whole_number_exp_is_not_cached`, `a_token_without_exp_is_never_cached`, `a_token_whose_nbf_is_ahead_is_not_cached` |
| Never cache failures | Only a token that fully verified is inserted, after every check, including the default role | `failures_are_never_cached` |
| Key rotation | A refresh that removes a `kid` or changes a key bumps the key generation and empties the cache. Every entry carries the generation it was verified under and is served only while that generation is current, so a verification still in flight during the change never serves its entry. Added keys alone change nothing | `a_removed_kid_invalidates_what_it_verified`, `an_added_kid_keeps_what_the_others_verified`, `a_key_change_invalidates_every_entry_even_one_in_flight` |
| A changed fixed key clears the cache | The state belongs to one config value. A config loaded again, or a clone, starts with none | `a_changed_fixed_key_starts_with_an_empty_cache` |
| Byte cap, 32 MiB by default, O(1) eviction | moka's `max_capacity` on a weigher of 256 bytes plus 4 bytes per token byte | `the_byte_cap_bounds_the_cache_and_evicts` |
| Off switch | `enabled: false` (or a zero `maxBytes` or `maxLifetime`): nothing is digested or stored | `the_off_switch_stores_and_digests_nothing`, `the_off_switch_caches_nothing`, `the_settings_parse_and_a_zero_cap_turns_the_cache_off` |
| No identity in a shared place | The cache is in the node's memory only. No header carries it | |

The JWKS rules have their own tests: `an_unknown_kid_soon_after_a_fetch_fails_without_another_fetch`, `the_last_good_keys_verify_while_a_refresh_fails`, `requests_waiting_for_a_failing_first_fetch_share_it` and `freshness_is_max_age_clamped_to_a_minute_and_a_day`.

## Settings

The settings are new optional fields of the JWT auth config, in its camelCase style (beside `allowedSkew`). The names are proposals for Paul to confirm (ADR 0020, open question 9).

```json
"jwt": {
  "key": { "...": "..." },
  "verifiedTokenCache": {
    "enabled": true,
    "maxLifetime": 30,
    "maxBytes": 33554432
  }
}
```

Without `verifiedTokenCache`, the cache is on with these defaults. The cap applies to each JWT mode: a V4 auth config with JWT alternative modes has one cache per mode.

**The revocation lag.** With the cache on, a token whose user was disabled at the issuer, or whose signing key was revoked without a change MokeQL sees (a new key set at the JWKS URL, or a new config), is still accepted for at most `maxLifetime` (30 s by default) or until its `exp`, whichever is earlier. A `kid` removed from the JWKS stops verifying, and drops what it verified, at MokeQL's next fetch of the key set: when the cached set goes stale (its `max-age`, 5 minutes without one), or when a token names a new `kid`. That second lag comes from the JWKS cache, not the verified-token cache, so `enabled: false` does not remove it. Before #156, every request fetched the key set.

## The weigher

An entry weighs 256 bytes, plus 4 bytes for each byte of the token. The 256 bytes are the 32-byte key, the entry, its `Arc` and moka's bookkeeping, rounded up. The value holds a subset of the token's claims, parsed, and a small parsed claim takes about four times the room of its base64 text. The weight comes from the token's length alone, so the weigher never walks the claims. This ratio is an estimate, not a measurement. ADR 0015's tier 1 weigher was measured with dhat, and the same measurement for this one is still to do. At the bench tokens' 700 to 900 bytes, an entry weighs about 3 to 4 KiB, and 32 MiB holds about 9,000 entries. A session that sends 0.1 requests a second gets 3 requests out of one 30 s entry. With more active sessions than that, the hit ratio falls and memory stays at the cap.

## Run

One boat `large` sandbox (AMD EPYC, 8 vCPU), set up with `.github/boat/setup --audit --bench`, on 2026-12-08. The same sandbox ran every bench back to back, then `cargo xtask pr`. Criterion ran pinned to one core (`taskset -c 2 cargo bench --bench jwt_verify`, from the crate's folder). The iai bench ran with `cargo bench --bench iai_jwt_verify`.

- **`verify`** is now the cache-off path, with the key built at config load. Until #156 the key was built per request (#154's `verify`).
- **`verify_miss`** has the cache on and the token not in it: `verify` plus the digest, the lookup and the insert. The criterion bench empties the cache before each iteration, outside the timing (`BatchSize::PerIteration`).
- **`verify_hit`** has the token in the cache: the token taken from the header, its digest, the lookup, the `exp` and `nbf` re-check, a clone of the cached claims and the identity.

## Results

Instructions (Ir, iai-callgrind) and criterion's median wall time with its 95 % interval, from the second of two runs on the sandbox. The first run, on the code before review fixes that do not touch these paths, gave Ir within 0.01 %.

| Case | Bench | Ir | Median µs [95 % interval] | Against #154's `verify` |
| --- | --- | ---: | ---: | ---: |
| RS256-2048 | #154 `verify` (key built per request) | 503,055 | 17.67 [17.58, 17.76] | 1 |
| RS256-2048 | `verify` (cache off) | 449,706 | 15.88 [15.81, 15.94] | 0.89 Ir |
| RS256-2048 | `verify_miss` | 494,846 | 16.42 [16.29, 16.72] | 0.98 Ir |
| RS256-2048 | `verify_hit` | **65,192** | **1.83** [1.80, 1.85] | **0.13 Ir, 0.10 time** |
| RS256-3072 | #154 `verify` (key built per request) | 964,650 | 32.61 [32.43, 32.75] | 1 |
| RS256-3072 | `verify` (cache off) | 894,309 | 32.47 [32.13, 32.81] | 0.93 Ir |
| RS256-3072 | `verify_miss` | 953,190 | 31.51 [31.34, 31.84] | 0.99 Ir |
| RS256-3072 | `verify_hit` | **80,476** | **2.06** [2.02, 2.12] | **0.083 Ir, 0.063 time** |

3072 / 2048: `verify` 1.99 in Ir and 2.04 in time; `verify_miss` 1.93 and 1.92; `verify_hit` 1.23 and 1.13. In the same run, `rsa_pem_parse` measured 69,221 and 86,211 Ir (2.15 and 2.49 µs), the same counts as #154.

- **The key built once** takes 53,349 Ir off `verify` at 2048 bits and 70,341 Ir at 3072 bits (11 % and 7 %). That is less than `rsa_pem_parse`'s count. The call now also reads the clock once more and copies the key's algorithm list, but the difference is not broken down here.
- **A miss costs little more than the uncached path.** The digest, the lookup and the insert add 45,140 Ir at 2048 bits and 58,881 Ir at 3072 bits over cache-off `verify` (10 % and 7 %). In wall time the difference is inside the two benches' noise. A miss still costs less than #154's uncached path (−1.6 % and −1.2 % Ir), because the key is no longer built per request.
- **A hit costs no signature check.** What is left is reading the token from the header, its SHA-256 digest, the lookup, a clone of the cached claims and the identity. Only the digest and the header read depend on the token's length, which is why the 3072-bit hit (a longer signature) costs a little more.
- This sandbox is not #154's, and wall times move between sandboxes. `rsa_pem_parse` took 2.15 µs here against 1.96 µs in #154. Compare instruction counts across runs, and wall times only within this run.

## What this means for the budget

| Stage | Budget p50 / p99 | RS256-2048 | RS256-3072 |
| --- | --- | --- | --- |
| Auth, JWT (spec 02) | 10 µs / 50 µs | hit 1.8 µs; miss 16.4 µs | hit 2.1 µs; miss 31.5 µs |

A hit is well inside the row's 10 µs p50 at both key sizes. A miss is still over it, as #154's uncached path was: the signature check is the cost. How often a request is a hit depends on the workload: a session's first request after its entry expires (30 s by default) misses. At ADR 0020's assumed 0.1 requests a second per session, about two requests in three hit, so the row's p50 is a hit and its p99 is a miss, under 50 µs at both sizes. That figure is an estimate from the workload's assumption, not a measurement. The row's own measurement is still the stage run of a JWT variant of chinook, which is not built.

**H3** (memory per session) is not re-measured with the cache full. The load test that measures it ([#135](https://github.com/pyowell/mokeql/issues/135)) has not run yet. The cache is node-wide and capped in bytes (32 MiB by default), so it adds at most its cap to a node's memory, whatever the number of sessions. Per session, it adds nothing once the cap is reached.

## Gate

`iai_jwt_verify` gains four benches: `verify_miss` and `verify_hit`, each for `rs256_2048` and `rs256_3072`. The merge base of this pull request has none of them, so on this pull request they are shown and not compared. After it merges, they are gated at the unchanged 3 % threshold. `verify` keeps its name and is compared with #154's. It is now the cache-off path without the per-request key build, so its count drops. The gate and its code are unchanged.

## Left for later

- A stale JWKS key set is refreshed in the request that finds it stale, while the others are served the stale keys. ADR 0020 has a background refresh. Failed refreshes are recorded on the span but not counted.
- The weigher's ratio is an estimate (above).
- `nbf`: the uncached path does not check `nbf` (upstream's default, `validate_nbf` off). The cache therefore never caches a token whose `nbf` is still ahead, and it re-checks `nbf` on every hit, so it accepts nothing the uncached path rejects. Whether the uncached path should check `nbf` too is a question for Paul.
