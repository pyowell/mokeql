---
status: proposed
---

# Hybrid post-quantum key exchange on by default for every TLS hop; post-quantum signatures behind configuration; the rest follows in phases

Paul's ask of Dec 8, 2026 is "we need to get this app to have post quantum security level." [Spec 17](../spec/17-post-quantum-security.md) is the inventory, the threat model, the costs and the plan. This ADR is what it recommends. In short:

- **Key exchange first, because it is the only part exposed to harvest-now-decrypt-later.** Every TLS connection the engine makes offers `X25519MLKEM768` first ([RFC 10024](https://datatracker.ietf.org/doc/rfc10024/)) and falls back to classical groups for a peer that does not offer it. Default profile `hybrid`. Optional `hybrid-only` refuses classical peers; `classical` is a documented escape hatch for a peer that breaks on the larger ClientHello.
- **One crypto provider, aws-lc-rs, replacing ring.** ring has no post-quantum algorithms, and rustls 0.23.48 deprecated its default provider for that reason. Today the shared outbound client is rustls on ring (reqwest 0.12's `rustls-tls`), so outbound is classical only. A new small crate, `crates/mokeql-crypto`, builds the provider and profiles in one place, so every algorithm choice is a configuration value and a change of algorithm is one edit.
- **The engine stays plain HTTP inbound by default.** It has no TLS listener today (`axum::serve` over a `TcpListener`) and every benchmark runs plain HTTP. Inbound post-quantum is a documented, tested proxy configuration (phase 2a). An optional native listener on the same provider is a Cargo feature, off by default (phase 2b), so nothing is added to the plain-HTTP path.
- **Post-quantum JWT verification is added, not swapped in.** ML-DSA-44, -65 and -87 as in [RFC 9964](https://www.rfc-editor.org/rfc/rfc9964.html) (`alg` names, JWK type `AKP`), per key in the auth config, next to the existing algorithms. `jsonwebtoken` is first moved from 9 to 12, after the JWT workload gives a classical baseline. ML-DSA then comes from the upstream release if it has shipped, otherwise from a small verifier on aws-lc-rs used only for `ML-DSA-*`, with the algorithm pinned by the configured key. No unaudited crate.
- **Verification keys should be pinned.** With a post-quantum-capable attacker, a JWKS fetched over classically authenticated TLS can be substituted. Pinned keys in the config are the safe recommendation; `jwkFromUrl` stays available.
- **Symmetric and hash sizes: no algorithm change.** `sha256Hash` for persisted queries stays (an identifier fixed by the persisted-query protocol, not a secret). HMAC secrets under 32 bytes get a warning in the default profile and a refusal in a `cnsa2` profile. AES-256-GCM stays rustls's default.
- **FIPS and CNSA 2.0 are a later profile**, built only if a customer needs it: a `fips` build on aws-lc-rs with the version pinned and the certificate re-checked, and a `cnsa2` profile (ML-KEM-1024, ML-DSA-87). rustls ships no `SecP384r1MLKEM1024`, so that part is open.
- **Nothing here adds a per-pull-request run.** Post-quantum key exchange is a per-connection cost, which the instruction-count gate (plain HTTP) cannot see, so it is measured on demand: a TLS step in `cargo xtask perf-full` ([#131](https://github.com/pyowell/mokeql/issues/131)) and a provider variant in the size and memory measurement ([#132](https://github.com/pyowell/mokeql/issues/132)). A change that swaps the provider is a dependency change, so the gate runs on it as usual.

This is a technical decision, and Paul can overrule it. Every number it leans on is sourced, derived or marked an estimate in the spec; none was measured on MokeQL. Targets PQ1 to PQ9 are proposals the first measurement may revise.

Spec: [17 Post-quantum security](../spec/17-post-quantum-security.md) (inventory C1 to C15, targets PQ1 to PQ9, phases 0 to 6, open questions), [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) (H1 to H6; the "Auth, JWT" budget row), [14 Benchmarking plan](../spec/14-benchmarking-plan.md) ("Expensive checks run on demand"). Decisions it builds on: [ADR 0003](0003-x-mokeql-headers-only.md), [ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md), [ADR 0008](0008-caching-is-opt-in-and-guarded.md), [ADR 0010](0010-metadata-may-diverge-from-stock-v3.md), [ADR 0020](0020-session-and-cache-model-for-high-concurrency.md).

## Why this order

1. **Harvest now, decrypt later is the only attack that is already happening to traffic recorded today.** A signature cannot be harvested, so signatures wait for an identity provider that issues them. Key exchange can be fixed on the engine's own hops now, with one dependency and one default.
2. **It costs nothing per request.** The hybrid exchange runs once per connection. The estimate is about 18 µs of server CPU and 2,272 extra bytes per full handshake, and a reconnect storm at the 50,000-session floor of spec 02 (H2a) is about 0.9 core-seconds per node. Connection reuse (keep-alive, HTTP/2, a sized connector pool) is what keeps this out of the latency numbers, so the idle timeout must exceed a session's gap between requests.
3. **Resumption helps less than it sounds.** rustls resumes TLS 1.3 with `psk_dhe_ke` only, so a resumed connection still runs the hybrid exchange; it skips certificate verification. It becomes valuable when private PKI uses ML-DSA certificates.
4. **The JWT side is where speed is at risk.** One ML-DSA-44 verification (about 52 µs on the benchmark machine, derived) is above the 50 µs p99 budget for the whole auth stage, and the token adds about 3.1 KB to every request. That is why the plan builds the JWT baseline first, makes ML-DSA opt-in per key, and links the result to the verified-token cache question in ADR 0020.

## Where it departs from the current code and spec

Each is a technical choice Paul can overrule.

1. **ring to aws-lc-rs.** A C and assembly dependency with a CMake build, for a library whose size cost is not yet known. The answer to a size objection is to measure before merging phase 1, not to skip the provider.
2. **Plain HTTP inbound stays.** Spec 02 leaves TLS out of its targets; this keeps that and adds an optional listener rather than making TLS the default.
3. **Spec 02's H3 (16 KiB per session) was set without TLS.** A TLS deployment's per-session memory is a new measurement, whichever key exchange it uses.

## Consequences

- A new `crates/mokeql-crypto`, `crypto-allowlist.toml` and `cargo xtask crypto-check` (phase 0), a provider swap and profile setting (phase 1), TLS notes and an optional listener (phase 2), a `jsonwebtoken` migration and ML-DSA (phase 3). Follow-up tickets are listed in the pull request that proposes this ADR.
- The persisted-query id, `/metadata-hash`, cache hashing and WebSocket hashes are recorded as "not a security use" so the inventory check stays quiet about them.
- Spec 02's "Auth, JWT" row is revised from the JWT workload, not from this ADR.

## Open questions for Paul

Spec 17 lists them with reasons. In short: what "post-quantum security level" means (commercial hybrid, or CNSA 2.0 and FIPS); proxy-only or a native inbound listener; whether classical fallback is allowed by default; whether aws-lc-rs's size is acceptable, and what ceiling; the JWT path (wait for upstream or write the small verifier) and who issues the tokens; pinned keys over `jwkFromUrl`; whether the verified-token cache trigger in ADR 0020 is now met for post-quantum tokens; a per-connector classical exception; and whether a TLS-on run of the load test (#135) is worth its cost before there is a listener.

## Notes as built

None yet.
