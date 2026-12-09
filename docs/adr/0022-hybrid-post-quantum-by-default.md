---
status: accepted
---

# Commercial hybrid post-quantum by default: `X25519MLKEM768` on every TLS hop, ML-DSA-65 as the reference signature level, inbound through a proxy, JWT waits for upstream

Paul's ask of Dec 8, 2026 is "we need to get this app to have post quantum security level." [Spec 17](../spec/17-post-quantum-security.md) has the inventory, the threat model, the costs, the plan and the reasons for each decision ("Decisions"). The likely users are school districts and other government agencies in the US and other countries, not the US federal government for now. In short:

- **Target level: commercial hybrid.** Every TLS connection offers `X25519MLKEM768` first ([RFC 10024](https://datatracker.ietf.org/doc/rfc10024/)) and falls back to classical groups for a peer that does not offer it. Default profile `hybrid`; `hybrid-only` refuses classical peers; `classical` is a documented escape hatch for a peer that breaks on the larger ClientHello. The reference signature level is **ML-DSA-65** (FIPS 204 category 3, the same as ML-KEM-768). Made on Paul's delegation, Dec 8, 2026.
- **CNSA 2.0 is out of scope for now.** It targets US national-security systems, costs more speed and bytes (ML-KEM-1024, ML-DSA-87), and ends in pure post-quantum rather than hybrid. Hybrid matches the defaults of browsers, Cloudflare and rustls, and Germany's BSI and France's ANSSI both recommend hybrid during the transition (sources in spec 17).
- **FIPS 140-3 is an optional later phase.** It would be a build on aws-lc-rs's FIPS mode, with the version pinned and the certificate re-checked, because some state and education contracts require FIPS-validated cryptography.
- **Key exchange first**, because it is the only part exposed to harvest-now-decrypt-later.
- **One crypto provider, aws-lc-rs, replacing ring.**
  - ring has no post-quantum algorithms; rustls 0.23.48 deprecated its default provider for that reason.
  - Today the shared outbound client is rustls on ring (reqwest 0.12's `rustls-tls`), so outbound is classical only.
  - Approved by Paul, Dec 8, 2026. Before phase 1 merges, [#132](https://github.com/pyowell/mokeql/issues/132) measures its binary-size cost against ring, and the result is recorded as the input for the size ceiling.
  - A new small crate, `crates/mokeql-crypto`, builds the provider and profiles in one place, so every algorithm choice is a configuration value.
- **Inbound: proxy only for now.** The engine stays plain HTTP behind a TLS proxy that offers `X25519MLKEM768`; the docs give a tested proxy configuration (phase 2a).
  - A native listener (a Cargo feature, off by default) is added later only if the TLS-on run of the load test ([#135](https://github.com/pyowell/mokeql/issues/135)) shows that the proxy hop costs a measurable share of latency, or a customer needs encryption to the engine.
  - Made on Paul's delegation, Dec 8, 2026.
- **JWT: wait for upstream ML-DSA.** The issuers are Auth0, Okta and Clerk (Paul, Dec 8, 2026). All three sign with RSA today. None has shipped ML-DSA signing. Clerk has announced post-quantum signatures without a date (spec 17, decision 4).
  - `jsonwebtoken` moves from 9 to 12 after the JWT workload gives a baseline. ML-DSA-44/65/87 per [RFC 9964](https://www.rfc-editor.org/rfc/rfc9964.html) comes from the upstream release; MokeQL writes no verifier of its own.
  - Reason: signature forgery has no harvest-now risk, and MokeQL can only verify what those issuers sign.
  - Interim protection: hybrid TLS on the JWKS fetch.
- **Symmetric and hash sizes: no algorithm change.**
  - `sha256Hash` for persisted queries stays: it is an identifier fixed by the persisted-query protocol, not a secret.
  - HMAC secrets under 32 bytes get a warning in the default profile and a refusal in `hybrid-only`.
  - AES-256-GCM stays rustls's default.
- **Nothing here adds a per-pull-request run.** Post-quantum key exchange is a per-connection cost, which the instruction-count gate (plain HTTP) cannot see, so it is measured on demand:
  - a TLS step in `cargo xtask perf-full` ([#131](https://github.com/pyowell/mokeql/issues/131));
  - a provider variant in #132.

  A change that swaps the provider is a dependency change, so the gate runs on it as usual.

The level, the inbound choice, aws-lc-rs and the JWT path are settled as above. The rest are technical choices Paul can overrule. Every number this ADR leans on is sourced, derived or marked as an estimate in the spec; none was measured on MokeQL. Targets PQ1 to PQ9 are proposals that the first measurement may revise.

Spec: [17 Post-quantum security](../spec/17-post-quantum-security.md) (decisions 1 to 4, inventory C1 to C15, targets PQ1 to PQ9, phases 0 to 6, open questions), [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) (H1 to H6; the "Auth, JWT" budget row), [14 Benchmarking plan](../spec/14-benchmarking-plan.md) ("Expensive checks run on demand"). Decisions it builds on: [ADR 0003](0003-x-mokeql-headers-only.md), [ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md), [ADR 0008](0008-caching-is-opt-in-and-guarded.md), [ADR 0010](0010-metadata-may-diverge-from-stock-v3.md), [ADR 0020](0020-session-and-cache-model-for-high-concurrency.md).

## Why this order

1. **Harvest now, decrypt later is the only attack already happening to traffic recorded today.** A signature cannot be harvested, so signatures wait for the issuers. Key exchange can be fixed on the engine's own hops now, with one dependency and one default.
2. **It costs nothing per request.** The hybrid exchange runs once per connection.
   - The estimate is about 18 µs of server CPU and 2,272 extra bytes per full handshake.
   - A reconnect storm at spec 02's 50,000-session floor (H2a) is about 0.9 core-seconds per node.
   - Connection reuse (keep-alive, HTTP/2, a sized connector pool) keeps this out of the latency numbers, so the idle timeout must exceed a session's gap between requests.
3. **Resumption helps less than it sounds.** rustls resumes TLS 1.3 with `psk_dhe_ke` only, so a resumed connection still runs the hybrid exchange and skips only the certificate verification.
4. **The JWT side is where speed is at risk, later.** Spec 02 budgets the whole auth stage at 50 µs p99, unmeasured.
   - One ML-DSA-65 verification takes about 92 µs on the benchmark machine (derived), and one ML-DSA-44 about 52 µs; both are above that budget.
   - An ML-DSA-65 token adds about 4.3 KB to every request.
   - That is why the plan builds the JWT baseline first and makes ML-DSA opt-in per key, and why the result is linked to the verified-token cache question in ADR 0020.

## Where it departs from the current code and spec

Each is a technical choice Paul can overrule.

1. **ring to aws-lc-rs.** It brings a C and assembly dependency with a CMake build. Approved, with the size measured before merging.
2. **Spec 02's H3 (16 KiB per session) was set without TLS.** A TLS deployment's per-session memory is a new measurement, whichever key exchange it uses; the proxy-only decision keeps that memory in the proxy for now.

## Consequences

- Phase 0 adds a new `crates/mokeql-crypto`, `crypto-allowlist.toml` and `cargo xtask crypto-check`.
- Phase 1 swaps the provider and adds the profile setting.
- Phase 2 adds proxy docs and the TLS-on load-test variant.
- Phase 3 migrates `jsonwebtoken` and adds ML-DSA once upstream ships it.
- Follow-up tickets are listed in the pull request that proposes this ADR.
- The persisted-query id, `/metadata-hash`, cache hashing and WebSocket hashes are recorded as "not a security use", so the inventory check stays quiet about them.
- Spec 02's "Auth, JWT" row is revised from the JWT workload, not from this ADR.
- Issuer support (Auth0, Okta, Clerk) is re-checked each quarter. The first issuer that dates ML-DSA signing starts phase 3's ML-DSA work if upstream has not shipped by then.

## Open questions for Paul

Spec 17 lists them with reasons. The target level, inbound TLS, aws-lc-rs and the JWT path are resolved. The verified-token cache question is settled by ADR 0020 (Paul, Dec 8, 2026: build keys once and add the bounded verified-token cache, [#155](https://github.com/pyowell/mokeql/pull/155), built in [#157](https://github.com/pyowell/mokeql/pull/157)); a hit skips the signature check whatever the algorithm, and a miss still pays the full ML-DSA verify. Still open:

- whether classical fallback is allowed by default;
- whether to recommend pinned keys at all with hosted issuers;
- a per-connector classical exception;
- when to run the TLS-on load test.

## Notes as built

None yet.
