# As built: `nbf` checked on the uncached JWT path, with the `exp` leeway (#159)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section 3 ("JWT verification caching"). Ticket [#159](https://github.com/pyowell/mokeql/issues/159). This settles the `nbf` question left in [#156's note](156-verified-token-cache.md) ("Left for later"). Paul's decision, on 2026-12-08: the uncached path rejects a token before its `nbf`, with the same leeway as `exp`.

## What changed

- The token check on a cache miss or with the cache off (in `jwt.rs`, in the JWT crate under `crates/auth/`) turns on `nbf` validation. The leeway is the one `exp` already uses: `allowedSkew` (`JWTConfig::allowed_skew`), or 60 s when unset (jsonwebtoken's default). There is no new setting.
- A token is rejected when its `nbf` is more than the leeway ahead of the clock. The error is jsonwebtoken's `ImmatureSignature`, which already mapped to `JWTValidationError` (a 400, like an expired token). A token without `nbf` is accepted, as before. So is one whose `nbf` is not a number, which jsonwebtoken skips.
- The verified-token cache is unchanged and stays stricter. It never caches a token whose `nbf` is still ahead, and every hit re-checks `nbf` with no leeway. A token within the leeway is therefore accepted, but it is verified in full on every request until its `nbf` passes.
- The `allowedSkew` description, in the doc comment and the auth config's JSON Schema, now names `nbf` and the 60 s default.

## Tests

In `cache_tests.rs`, through `auth::authenticate_request`. Each case runs with the cache off (the uncached path) and on.

| Case | Expected | Test |
| --- | --- | --- |
| `nbf` 45 s ahead with `allowedSkew` 30; 1 h ahead with it unset | Rejected (`ImmatureSignature`), not cached | `a_token_before_nbf_beyond_the_leeway_is_rejected` |
| `nbf` 10 s ahead with `allowedSkew` 30; 45 s ahead with it unset (60 s) | Accepted, not cached | `a_token_before_nbf_within_the_leeway_is_accepted` |
| `nbf` 1 h ago, or none, with `allowedSkew` 0 | Accepted, cached when the cache is on | `a_token_after_its_nbf_or_without_one_is_accepted` |

Each bound has a margin of at least 15 s, so a slow test run does not cross one. No existing test changed.

Against main's `jwt.rs`, on the same sandbox, `a_token_before_nbf_beyond_the_leeway_is_rejected` fails and the other two pass: the first test is the one the change makes pass.

## Run

One boat `large` sandbox (AMD EPYC, 8 vCPU), set up with `.github/boat/setup --bench`, on 2026-12-09. It ran `cargo xtask pr`, then both benches twice, back to back: first with main's `jwt.rs`, then with this change. Everything else was the same. The commands were #156's: `cargo bench --bench iai_jwt_verify`, and `taskset -c 2 cargo bench --bench jwt_verify` from the crate's folder (main saved as criterion's baseline, the change compared with it).

## Results

Instructions (Ir, iai-callgrind), then criterion's median wall time. The #157 columns are from [#156's note](156-verified-token-cache.md), on another sandbox.

| Case | Bench | Ir #157 | Ir main | Ir #159 | #159 − main | µs #157 | µs main | µs #159 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RS256-2048 | `verify` (cache off) | 449,706 | 449,642 | 449,633 | −9 | 15.88 | 20.70 | 21.46 |
| RS256-2048 | `verify_miss` | 494,846 | 494,781 | 494,782 | +1 | 16.42 | 21.68 | 20.35 |
| RS256-2048 | `verify_hit` | 65,192 | 65,193 | 65,204 | +11 | 1.83 | 1.98 | 1.88 |
| RS256-3072 | `verify` (cache off) | 894,309 | 894,311 | 894,246 | −65 | 32.47 | 40.02 | 38.79 |
| RS256-3072 | `verify_miss` | 953,190 | 952,498 | 952,565 | +67 | 31.51 | 40.27 | 39.02 |
| RS256-3072 | `verify_hit` | 80,476 | 80,486 | 80,477 | −9 | 2.06 | 2.12 | 2.09 |

- **The change costs nothing measurable.** Every case moves by less than 0.01 % in Ir, in both directions, and iai-callgrind reports no regressions. The fixture tokens have no `nbf`, so all the check adds is a test of one flag, and jsonwebtoken already reads the clock for `exp`. A token with an `nbf` adds one comparison. The 3 % gate and its code are unchanged.
- **The hit does not run the changed code.** Its Ir moves by about 10 either way, which is the size of the change's effect from code layout alone.
- **The wall times here are noise.** Criterion reports no change for `verify` (p = 0.16 and 0.21). It reports small "improvements" for the miss and hit cases, and a 9 % "regression" for `rsa_pem_parse` at 3072 bits, whose code did not change. This sandbox ran about 25 % slower than #156's, so compare its µs only with each other, and compare Ir across runs.
- Main's Ir is within 0.07 % of #157's in every case (the 3072-bit miss is 692 Ir lower). `rsa_pem_parse` gave the same counts as #154 and #157: 69,221 and 86,211 Ir.
