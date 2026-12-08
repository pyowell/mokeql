# 17 Post-quantum security

Part of [MokeQL spec v0.8](README.md).

> **Paul's ask (Dec 8, 2026):** "we need to get this app to have post quantum security level."
>
> **Decided (Dec 8, 2026), after Paul's answers on the pull request:** commercial hybrid by default (`X25519MLKEM768`, ML-DSA-65 as the reference signature level), CNSA 2.0 out of scope, FIPS 140-3 an optional later phase; inbound TLS through a proxy only for now; aws-lc-rs approved, its size cost measured in #132 first; JWT waits for upstream ML-DSA support from the issuers Auth0, Okta and Clerk, with hybrid TLS on the JWKS fetch as the interim protection. Paul delegated the first two calls and asked for the reasons, which are in "Decisions" below. The likely users are school districts and other government agencies in the US and other countries, not the US federal government for now.

This section says what "post-quantum" means for MokeQL, where the engine uses cryptography today, what a quantum computer would break, and the order in which to fix it without costing speed. Nothing in it is built. The decision record is [ADR 0022](../adr/0022-hybrid-post-quantum-by-default.md) (proposed). Every number below is marked **sourced** (with a link in "Sources"), **derived** (arithmetic on sourced numbers, shown) or **estimate** (a guess, to be replaced by a measurement). Nothing here was run on MokeQL. Written Dec 8, 2026 from a read of `main` at `8b7635dd` and of the sources listed at the end.

## Terms

| Term | Meaning |
|---|---|
| CRQC | A cryptographically relevant quantum computer: one big and reliable enough to run Shor's algorithm against real keys. None is known to exist. |
| Shor | Breaks RSA, finite-field Diffie-Hellman, and elliptic-curve key exchange and signatures (ECDH, ECDSA, EdDSA, X25519, Ed25519) outright. Key size does not save them. |
| Grover | Roughly halves the effective bits of a symmetric key or a hash's preimage resistance. AES-256 and SHA-256 stay usable; short keys do not. Not a break. |
| HNDL | Harvest now, decrypt later: record encrypted traffic today, decrypt it when a CRQC exists. Only confidentiality is exposed to it. |
| Hybrid | A key exchange that runs a classical and a post-quantum exchange and uses both secrets, so it is at least as strong as the stronger half. `X25519MLKEM768` is X25519 plus ML-KEM-768 ([RFC 10024](https://datatracker.ietf.org/doc/rfc10024/)). |
| ML-KEM, ML-DSA, SLH-DSA | The NIST post-quantum key encapsulation ([FIPS 203](https://csrc.nist.gov/pubs/fips/203/final)), lattice signature (FIPS 204) and hash-based signature (FIPS 205) standards. |

## Threat model

**Two different threats, two different clocks.**

1. **Confidentiality (HNDL), urgent.** An attacker who records traffic now can read it later. It applies to every hop that carries something still sensitive in the future: client to node, node to connector, node to JWKS, webhook and plugin endpoints. The most valuable payloads on the engine-to-connector hop are long-lived secrets in forwarded headers (connector API keys, webhook credentials), because a decrypted secret is reusable; query results come next, by how long the data stays confidential. A bearer JWT is the least valuable to harvest: it expires, so a decrypted one is usually dead. Fixed by a post-quantum **key exchange**; no certificate change is needed for it.
2. **Authenticity (forgery), later but with a long lead.** Signatures cannot be harvested: an attacker needs the CRQC at the moment of the attack. Two places matter for MokeQL. (a) **JWT verification keys.** With RSA or EC verification keys, a CRQC lets an attacker derive a signing key and mint a token for any role, which is a full authorization bypass. (b) **Outbound server authentication.** The engine fetches JWKS (`jwkFromUrl`) and calls webhooks over TLS whose certificates are RSA or ECDSA. With a CRQC, an attacker in the path can impersonate the JWKS host and hand the engine a key of their choosing. That defeats the JWT check even if tokens were signed with a post-quantum algorithm. Mitigations are pinning the verification key in the auth config (`key`, not `jwkFromUrl`) or a JWKS host under a private CA with ML-DSA certificates; the public web PKI has no ML-DSA certificates ([rustls 0.23.44 notes](https://github.com/rustls/rustls/releases)). Neither fits hosted issuers well: Auth0, Okta and Clerk rotate keys and publish them at a JWKS URL, and Clerk's docs tell verifiers to prefer the JWKS URL over a copied key. Because this attack needs a working quantum computer at the time of the attack, the decided interim protection is hybrid TLS on the JWKS fetch (phase 1). It removes the harvest-now exposure of that hop today, and certificate forgery stays a later concern that follows the public PKI.

**Not in scope:** implementation bugs and side channels in the libraries, a compromised host or insider, and a CRQC attack on the database's own storage. **Deployment hops outside the engine** (a proxy's TLS, the database driver's TLS inside a connector, OTLP to a collector) are named below but are decided by whoever runs them; the spec tells them what to ask for.

**What "post-quantum security level" means for MokeQL** (decided Dec 8, 2026; see "Decisions"): key exchange on every TLS hop is hybrid `X25519MLKEM768` (ML-KEM-768 is NIST category 3 in FIPS 203); the reference signature level is **ML-DSA-65** (category 3 in FIPS 204), and ML-DSA-44 and -87 are accepted where an issuer uses them; symmetric keys are 256-bit and hashes at least 256-bit. [CNSA 2.0](https://media.defense.gov/2025/May/30/2003728741/-1/-1/0/CSA_CNSA_2.0_ALGORITHMS.PDF) (ML-KEM-1024, ML-DSA-87, AES-256, SHA-384 or SHA-512) is out of scope for now.

## Decisions (Dec 8, 2026)

### 1. Commercial hybrid by default; CNSA 2.0 out of scope; FIPS 140-3 optional later

Made on Paul's delegation ("You can make the call on this but I want to know why"). Default: hybrid `X25519MLKEM768` for TLS, ML-DSA-65 as the reference signature level. CNSA 2.0 is out of scope for now. A FIPS 140-3 build through aws-lc-rs's FIPS mode stays an optional later phase (phase 5), because some state and education contracts require FIPS-validated cryptography.

Why hybrid rather than CNSA 2.0:

- **CNSA 2.0 is written for US national-security systems.** Its own text says it applies to "all NSS use of public cryptographic algorithms" ([CNSA 2.0 advisory](https://media.defense.gov/2025/May/30/2003728741/-1/-1/0/CSA_CNSA_2.0_ALGORITHMS.PDF)). The likely users, school districts and other government agencies in the US and other countries, are not national-security systems.
- **It costs more speed and bytes.** CNSA 2.0 calls for ML-KEM-1024 and ML-DSA-87. ML-KEM-1024's key share and ciphertext are 1,568 B each, against 1,184 B and 1,088 B for ML-KEM-768 ([RFC 10024](https://datatracker.ietf.org/doc/rfc10024/) §4). An ML-DSA-87 signature is 4,627 B against 3,309 B for ML-DSA-65 ([RFC 9964](https://www.rfc-editor.org/rfc/rfc9964.html)), and verifying it takes about 129.5 µs against 91.8 µs (derived from [aws-lc PR 3195](https://github.com/aws/aws-lc/pull/3195)).
- **Its end state is pure post-quantum, not hybrid.** CNSA 2.0 lists ML-KEM-1024 and ML-DSA-87 as the algorithms, with no classical half. NSA's Dec 2026 advisory still allows hybrid key exchange per RFC 10024 during the transition ([NSA advisory](https://media.defense.gov/2026/Dec/01/2004039413/-1/-1/0/CSA_Immediate_Actions_Push_Toward_PQC.PDF)), so "drops hybrid" describes where CNSA 2.0 ends up, not a ban today. rustls also ships no `SecP384r1MLKEM1024`, the CNSA-sized hybrid group.
- **Hybrid is what the rest of the stack already does.** Chrome and Edge 131+ and Firefox use `X25519MLKEM768` by default ([Cloudflare PQC support page](https://developers.cloudflare.com/ssl/post-quantum-cryptography/pqc-support/)). Cloudflare offers it to origins ([Cloudflare blog](https://blog.cloudflare.com/automatic-key-exchange-for-origins/)). rustls with aws-lc-rs prefers it by default ([rustls 0.23.48](https://github.com/rustls/rustls/releases)).
- **European guidance asks for hybrid.** Germany's BSI says quantum-safe mechanisms "should be used in 'hybrid' form", and recommends classical-only key agreement only until the end of 2031 ([BSI TR-02102-1, version 2026-01](https://www.bsi.bund.de/SharedDocs/Downloads/EN/BSI/Publications/TechGuidelines/TG02102/BSI-TR-02102-1.pdf?__blob=publicationFile)). Its TLS guideline page says the RFC 10024 groups can now be used compliantly, and "In addition to these two groups, X25519MLKEM768 can also be used" ([BSI TR-02102 page](https://www.bsi.bund.de/EN/Themen/Unternehmen-und-Organisationen/Standards-und-Zertifizierung/Technische-Richtlinien/TR-nach-Thema-sortiert/tr02102/tr-02102.html)). France's ANSSI recommends hybridisation during the transition, for key exchange and for signature authentication ([ANSSI-FT-115, Feb 2, 2026](https://messervices.cyber.gouv.fr/documents-guides/transition_post_quantique_tls_1_3.pdf), in French). Caveat: BSI names the two NIST-curve groups as the ones it will recommend and lists X25519MLKEM768 as usable, not recommended. An operator who must follow BSI to the letter can pick `SecP256r1MLKEM768`, which rustls also ships (phase 1 profile setting).

Why ML-DSA-65 as the reference signature level: it is category 3, the same level as ML-KEM-768. ML-DSA-44 (category 2) is smaller and faster and is accepted when an issuer uses it. ML-DSA-87 is CNSA-sized.

### 2. Inbound TLS: proxy only for now

Made on Paul's delegation (he asked what the cost and benefit would be).

- **Cost of a native listener:** TLS code and a crypto provider on the request path, a per-connection TLS state in every session (spec 02's H3 was set without it), certificate and ticket-key handling on each node, and more test surface.
- **Benefit:** only end-to-end encryption to the engine process. The proxy terminates TLS with `X25519MLKEM768` either way, so the internet-facing hop gets the same post-quantum protection.

Decision: the engine stays plain HTTP behind a TLS proxy. A native listener (a Cargo feature, off by default) is added later only if (a) the TLS-on run of the load test ([#135](https://github.com/pyowell/mokeql/issues/135)) shows that the proxy hop costs a measurable share of end-to-end latency, or (b) a customer needs encryption all the way to the engine.

### 3. aws-lc-rs is approved

Paul, Dec 8, 2026: yes. Before the phase 1 change merges, [#132](https://github.com/pyowell/mokeql/issues/132) measures its binary-size cost (ring against aws-lc-rs, the same build otherwise), and the result is recorded as the input for the size ceiling (PQ6).

### 4. JWT: wait for upstream ML-DSA; the issuers are Auth0, Okta and Clerk

Paul, Dec 8, 2026: tokens are issued by Auth0, Okta and Clerk. Decision: wait for ML-DSA support in `jsonwebtoken` ([PR 535](https://github.com/Keats/jsonwebtoken/pull/535)), not write MokeQL's own verifier. Reasons:

- Signature forgery has no harvest-now risk: it needs a quantum computer at the moment of attack.
- MokeQL can only verify what these issuers sign, and none of them signs with ML-DSA yet (below).

Meanwhile, hybrid TLS on the JWKS fetch (phase 1) is the interim protection.

**Issuer status, checked Dec 8, 2026:**

| Issuer | Token signing algorithms today | Post-quantum signing | Sources |
|---|---|---|---|
| Auth0 | RS256, PS256, HS256 (RS256 recommended) | **None announced.** A community request for ML-DSA (Oct 2025) was passed to engineering with no plan given. An open draft pull request in Auth0's own JavaScript API library (Dec 4, 2026) adds ML-DSA algorithm names and tests for *verifying* ML-DSA access tokens; it is not an announcement that Auth0 signs with ML-DSA. A third-party test (Dec 4, 2026) found Auth0 tenant endpoints negotiating hybrid `X25519MLKEM768` TLS. | [Auth0 signing algorithms](https://auth0.com/docs/get-started/applications/signing-algorithms), [Auth0 community thread](https://community.auth0.com/t/will-jwt-support-pqc-post-quantum-cryptography-replace-rsa-and-ecdsa-as-a-new-standard/192970), [auth0/auth0-auth-js#388](https://github.com/auth0/auth0-auth-js/pull/388), [third-party test](https://startwithidentity.com/rankings/best-post-quantum-ciam-vendors/) (secondary) |
| Okta | Classical (RSA) | **None announced.** Okta's published two-phase roadmap (Aug 6, 2026) is (1) hybrid key exchange at the edge and in federation, then (2) the integration network and admin controls to move tenants to "PQC-ready standards". It names no date and no ML-DSA token signing. On Dec 3, 2026 Okta said it is accelerating that roadmap. | [Okta blog, Aug 6, 2026](https://www.okta.com/blog/product-innovation/quantum-computing-identity-security-risks/), [Okta Security, Dec 3, 2026](https://sec.okta.com/articles/2026/12/Oktas-response-to-the-2-December-joint-statement-on-post-quantum-cryptography/) |
| Clerk | RS256; new applications get 3072-bit RSA keys since Dec 4, 2026 (tokens about 170 characters longer) | **Announced, not dated.** Clerk will first add self-service signing-key rotation, then "move on to post-quantum signatures and release SDK updates to support them". Clerk says connections to it already support post-quantum key exchange over TLS 1.3. | [Clerk changelog, Dec 4, 2026](https://clerk.com/changelog/2026-12-04-rsa-3072-signing-keys), [Clerk manual JWT verification](https://clerk.com/docs/guides/sessions/manual-jwt-verification) |

What this means for MokeQL:

- **All three sign with RSA today.** That is quantum-vulnerable to forgery, but not harvestable.
- **Clerk is the only one with a stated plan for post-quantum signatures**, and it gives no date. MokeQL needs ML-DSA verification by the time an issuer turns it on, not before.
- **A Clerk 3072-bit RS256 token is slightly larger** than a 2048-bit one. Since `jsonwebtoken` verifies any RSA key size, MokeQL needs no change for it.

## Timelines

| Source | Date | What it says | Reading for MokeQL |
|---|---|---|---|
| [NIST IR 8547](https://csrc.nist.gov/pubs/ir/8547/final), final Oct 27, 2026 | after 2030, after 2035 | Quantum-vulnerable public-key cryptography is deprecated after 2030 and disallowed in NIST standards and guidelines after 2035. | RSA, ECDSA, EdDSA and (EC)DH are on a clock that ends in 2035 for any customer who follows NIST. |
| NIST IR 8547, quoting OMB M-26-15 | Dec 31, 2030 and Dec 31, 2031 | Federal high-value and high-impact systems adopt post-quantum key establishment by the end of 2030 and signatures by the end of 2031; TLS 1.3 support is required by Jan 2, 2030. | A federal customer would need hybrid or pure post-quantum key exchange on the engine's hops before 2031. |
| [CNSA 2.0](https://media.defense.gov/2025/May/30/2003728741/-1/-1/0/CSA_CNSA_2.0_ALGORITHMS.PDF) (NSA) | 2025 to 2033 | Web browsers, servers and cloud services: support and prefer CNSA 2.0 by 2025, use it exclusively by 2033. | Out of scope for now (decision 1): the likely users are not national-security systems. |
| [NSA advisory, Dec 2026](https://media.defense.gov/2026/Dec/01/2004039413/-1/-1/0/CSA_Immediate_Actions_Push_Toward_PQC.PDF) | Dec 1, 2026 | First step is an inventory of cryptography; then move TLS to 1.3 with post-quantum settings where available, hybrid per RFC 10024. | This section's inventory and phase 1 follow that order. |
| [RFC 10024](https://datatracker.ietf.org/doc/rfc10024/) | Aug 2026 | Standards Track: `X25519MLKEM768`, `SecP256r1MLKEM768`, `SecP384r1MLKEM1024` for TLS 1.3. | The hybrid group is now a published standard, not a draft. |
| [RFC 9964](https://www.rfc-editor.org/rfc/rfc9964.html) | May 2026 | ML-DSA-44, -65 and -87 registered as JOSE `alg` values; keys are JWK type `AKP`. | A standard JWT format for post-quantum signatures exists. |

## Inventory: every cryptographic use in the code and its dependencies

Read from `Cargo.lock` and the source on `main`. "Vulnerable" means Shor breaks it; "weakened" means only Grover applies; "not a security use" means the code uses a hash or RNG for something that is not an attack surface.

| # | Use | Where | Algorithms and library today | Quantum status | Plan |
|---|---|---|---|---|---|
| C1 | **Inbound TLS** | `crates/engine/bin/engine/main.rs`: `TcpListener::bind` then `axum::serve`; no TLS code in the engine | None in the engine: it serves plain HTTP and expects a proxy or load balancer to terminate TLS (spec 02's load test runs plain HTTP, as every benchmark here does). | **Exposure is the proxy's.** HNDL applies to the client-to-proxy hop and, if the proxy re-encrypts, to proxy-to-engine. | Phase 2: say what the proxy must offer, test it; optionally add a native listener. |
| C2 | **Outbound TLS** to connectors, JWKS, webhooks and plugins | One shared `reqwest::Client::new()` (`crates/engine/src/state.rs`), used by `crates/execute/src/ndc/client.rs`, the JWT and webhook auth crates and the five plugin crates. Workspace `Cargo.toml` pins `reqwest 0.12` with feature `rustls-tls`. | `rustls 0.23.40` with the **ring** provider: the lockfile has no `aws-lc-rs`, and reqwest 0.12's `rustls-tls` feature enables ring (reqwest 0.12.28 `Cargo.toml`). ring has no post-quantum algorithms ([rustls 0.23.48 notes](https://github.com/rustls/rustls/releases)). | **Vulnerable, and HNDL-exposed**: key exchange is classical (X25519, P-256, P-384). Server certificates are verified with `webpki` against `webpki-roots`: RSA or ECDSA, vulnerable to forgery. | Phase 1. |
| C3 | **JWT signature verification** | the JWT authentication crate under `crates/auth`, `src/jwt.rs` (`get_decoding_key`, `get_acceptable_algorithms_for_key`), `jsonwebtoken 9.3.1` on ring | `HS256/384/512`, `RS256/384/512`, `PS256/384/512`, `ES256`, `ES384`, `EdDSA`. Key from config (`key`) or from a JWKS URL (`jwkFromUrl`), where the algorithm is inferred from the key type. | **RS, PS, ES, EdDSA vulnerable** (forgery). **HS weakened only**: safe with a 256-bit or longer secret, and the engine does not enforce a minimum (the example config uses a five-byte key). | Phase 3 (ML-DSA), phase 4 (HS key length). |
| C4 | **JWKS fetch** | Same file, `get_decoding_key_from_jwk_url`: an HTTP GET through the shared client on every request in this mode ([ADR 0020](../adr/0020-session-and-cache-model-for-high-concurrency.md) already plans to cache it) | Trust is the TLS certificate of the JWKS host (C2). | **Vulnerable to forgery of the JWKS host** with a CRQC; see the threat model. | Pin keys (config) or private CA; phases 1 and 3. |
| C5 | **Webhook authentication** | the webhook authentication crate under `crates/auth`, `src/webhook.rs`: GET or POST to the configured URL, 60 s timeout, through the shared client; forwards client headers | Transport only (C2). The reply is not signed. | **Vulnerable via C2** (HNDL on the forwarded `Authorization` and `Cookie` values). With an `http://` URL there is no cryptography at all: a deployment matter. | Phase 1; docs. |
| C6 | **Engine plugins** (pre-parse, pre-route, pre-ndc-request and -response, pre-response) | `crates/plugins/*`: HTTP calls through the shared client | Transport only (C2). | As C2. | Phase 1. |
| C7 | **Persisted-query ids** | `crates/tier1-cache/src/persisted.rs`: `sha2::Sha256::digest(text)`, the id is the hex digest the client sends in `extensions.persistedQuery.sha256Hash` ([ADR 0019](../adr/0019-persisted-queries-by-hash.md)) | SHA-256 | **Weakened, no action.** It is an identifier checked against the text (`HashMismatch`), not a secret or a signature. Preimage search drops from 2^256 to about 2^128 of quantum work, which is not a practical break. The wire format is fixed by the persisted-query protocol (version 1), so it stays. | None; recorded in the allow list (phase 0). |
| C8 | **`/metadata-hash`** | `crates/engine/src/routes.rs`: `std::hash::DefaultHasher` of the metadata file, base64 | SipHash with fixed keys, not a cryptographic hash | **Not a security use.** Must not be used to prove integrity. | Note in the allow list. |
| C9 | **Cache hashing** | `crates/tier1-cache`, `crates/mcp/src/decoded_calls.rs`: `foldhash::fast::RandomState` for moka | Non-cryptographic, randomly seeded | Not a security use. | None. |
| C10 | **WebSocket and subscriptions** | `axum` and `tungstenite` use SHA-1 for the `Sec-WebSocket-Accept` handshake; `crates/graphql/graphql-ws/src/protocol/subscribe.rs` hashes each response with Blake2b to skip repeats; connection ids are `uuid::Uuid::new_v4()` | SHA-1 (protocol-mandated), Blake2b-512, random UUIDs | Not a security use: none is a secret, signature or key. | None; allow list. |
| C11 | **MCP** | `crates/mcp`; [ADR 0020](../adr/0020-session-and-cache-model-for-high-concurrency.md) | No session ids or tokens are minted (MCP 2026-07-28 has no sessions, 0 bytes of protocol state). Bearer JWTs are verified by C3. | Follows C3 and C1. The `rmcp` client (tests only) brings `sha2 0.11`. | None beyond C1 and C3. |
| C12 | **OTLP trace export** | `opentelemetry-otlp` 0.31 with `grpc-tonic`; `tonic 0.14.6` has no TLS dependency in the lockfile | Plain gRPC unless a sidecar or proxy encrypts it | No cryptography in the engine. Trace attributes can include query text, so the collector hop is HNDL-exposed whenever it leaves the host. | Phase 4: decide whether to add TLS. |
| C13 | **Connectors** | `crates/custom-connector` (datafusion, parquet): `md-5`, `blake2`, `blake3` are SQL functions a user can call, not security controls. Other connectors (for example the Postgres one) are separate projects. | n/a | Not a security use. The connector's own TLS to its database is that project's. | Ask each connector; no engine work. |
| C14 | **Randomness** | `getrandom`, `rand` 0.8, 0.9 and 0.10, `chacha20` 0.10 (only as `rand`'s generator) | OS entropy, ChaCha | Fine. No quantum issue. | None. |
| C15 | **Tests and tooling only** | `jsonwebkey` (git-pinned), `p256 0.13`, `ecdsa`, `crypto-bigint 0.5.5`, `openssl 0.10` are dev-dependencies of the JWT crate; `latency-harness` signs HS256 JWTs for load | ECDSA P-256, RSA (test keys) | Not shipped. | Move with C3's tests. |

**Cryptographic crates in the lockfile, for the allow list** (versions as on `main`; the open cargo-audit pull request [#147](https://github.com/pyowell/mokeql/pull/147) moves `rustls` to 0.23.48 and `webpki-roots` to 1.0.12 without changing the provider): `rustls 0.23.40`, `rustls-webpki 0.103.13`, `webpki-roots 1.0.7`, `ring 0.17.14`, `hyper-rustls`, `tokio-rustls`, `quinn-proto 0.11.16` (HTTP/3 is off; it is in the lockfile as reqwest's optional dependency), `jsonwebtoken 9.3.1`, `sha2 0.10.9` and `0.11.3`, `sha1 0.10.6`, `hmac 0.12.1` (via `rfc6979`, tests only), `blake2`, `blake3`, `md-5` (datafusion), `chacha20`, `subtle`, `zeroize`. **`aws-lc-rs` is not present.** `reqwest 0.13.5` is also in the lockfile, pulled in by the test-only `rmcp`; reqwest 0.13's default TLS feature is `rustls` with aws-lc-rs (reqwest `master` `Cargo.toml`).

### What the inventory says

- **Key exchange, in and out, is the whole HNDL problem and the cheapest fix.** The engine has no inbound TLS, so inbound is a deployment question; outbound is classical only because of one feature flag (ring), not because of a design choice.
- **The JWT crate is two majors behind** (`jsonwebtoken 9.3.1`; 12.0.0 was released Nov 13, 2026, [crates.io](https://crates.io/crates/jsonwebtoken)) and has no ML-DSA; ML-DSA support is an open pull request in that project ([Keats/jsonwebtoken#535](https://github.com/Keats/jsonwebtoken/pull/535)), held for the next major. Until it ships, MokeQL cannot verify a post-quantum JWT without its own code or a different library.
- **Nothing in the engine mints a signature or a token.** MokeQL only verifies, so the signing-side migration (and any key ceremony) belongs to the identity provider.
- **Symmetric and hash use is already fine**, apart from the unenforced HMAC key length.

## State of the art, Dec 2026

| Topic | Finding | Source |
|---|---|---|
| rustls hybrid key exchange | With the **aws-lc-rs** provider, rustls 0.23.48 (Dec 3, 2026) always prefers `X25519MLKEM768`, whatever the crate features. Before it, the `prefer-post-quantum` feature was needed and was easily lost with `default-features = false`. | [rustls releases](https://github.com/rustls/rustls/releases), [PR 3484](https://github.com/rustls/rustls/pull/3484) |
| ring | `rustls::crypto::ring::default_provider()` is deprecated in 0.23.48 "because ring does not support post-quantum algorithms". | rustls releases |
| Groups rustls ships (aws-lc-rs) | `X25519MLKEM768` (default first), `SECP256R1MLKEM768`, plus stand-alone `MLKEM768` and `MLKEM1024` (not in the default list). **No `SecP384r1MLKEM1024`**, the CNSA-style hybrid in RFC 10024. | [docs.rs kx_group](https://docs.rs/rustls/latest/rustls/crypto/aws_lc_rs/kx_group/index.html), [defaults rationale](https://docs.rs/rustls/latest/rustls/manual/_05_defaults/index.html) |
| rustls and ML-DSA | ML-DSA certificates are on by default with aws-lc-rs since 0.23.44, for private PKI only (not in the public web PKI). | rustls releases |
| Resumption in rustls | A TLS 1.3 client advertises only `psk_dhe_ke` (`psk: false, psk_dhe: true` in `client/hs.rs`): **a resumed connection still runs a fresh key exchange**, hybrid included. Server session storage defaults to 256 sessions in memory; stateless tickets need an explicit ticketer. | [rustls source](https://docs.rs/rustls/latest/src/rustls/client/hs.rs.html), [ServerConfig docs](https://docs.rs/rustls/latest/rustls/server/struct.ServerConfig.html) |
| aws-lc-rs | ML-KEM stable since 1.12.0. ML-DSA stable since 1.18.0 (Aug 7, 2026). The FIPS 140-3 certificates for the AWS-LC v3 module (#5314 static, #5298 dynamic, validated June 2026) approve ML-KEM; ML-DSA is in no certificate, and the v4 module that has it is submitted, not certified. Release notes and a third-party read disagree on which module aws-lc-rs 1.19.0's `fips` feature builds, so a FIPS build must pin the exact version and re-check the certificate. | [v1.18.0](https://github.com/aws/aws-lc-rs/releases), [v1.17.1](https://github.com/aws/aws-lc-rs/releases/tag/v1.17.1), [third-party read](https://rya-sge.github.io/access-denied/2026/12/04/aws-lc-ml-kem-ml-dsa-fips-library/) |
| Pure-Rust crates | RustCrypto `ml-kem 0.3.4` and `ml-dsa 0.1.2` (first stable ML-DSA release May 2026; both below 1.0); `slh-dsa 0.2.0` (Dec 3, 2026). | [crates.io](https://crates.io/crates/ml-dsa), [ml-kem](https://crates.io/crates/ml-kem), [slh-dsa](https://crates.io/crates/slh-dsa) |
| JWT in Rust | `jsonwebtoken 12.0.0` has no ML-DSA; [PR 535](https://github.com/Keats/jsonwebtoken/pull/535) (open, Dec 3, 2026) adds ML-DSA-44/65/87 per RFC 9964 with aws-lc-rs and RustCrypto backends, and the maintainer says it waits for the next major. `jwt-simple 0.15.1` already supports ML-DSA-44/65/87. `latticegate-jose 0.1.0` (RFC 9964) was published Dec 6, 2026 and describes itself as unaudited. | PR 535, [jwt-simple](https://docs.rs/jwt-simple/latest/jwt_simple/), [latticegate-jose](https://crates.io/crates/latticegate-jose) |
| JOSE standard | RFC 9964: `alg` values `ML-DSA-44/65/87`; JWK type `AKP` with `pub` (raw public key) and `priv` (32-byte seed); signing context must be empty. | [RFC 9964](https://www.rfc-editor.org/rfc/rfc9964.html) |
| HQC | Selected by NIST in March 2025 as a backup to ML-KEM; no standard text is final. Not planned here. | [NIST](https://www.nist.gov/news-events/news/2025/03/nist-selects-hqc-fifth-algorithm-post-quantum-encryption) |
| Deployed peers | Cloudflare measured about 0.34% of origins failing to complete a handshake when sent a post-quantum key share first, and a 1,216-byte hybrid share pushes the ClientHello past one packet. For the origins it scanned, a first-guess classical key share forced a HelloRetryRequest on about 52% of connections; its fix cut that to 3.7% and saved more than 150 ms at p90. | [Cloudflare blog](https://blog.cloudflare.com/automatic-key-exchange-for-origins/) |

## What it costs

### Sizes (sourced from the standards, differences derived)

| Item | Classical | Post-quantum | Added |
|---|---|---|---|
| TLS client key share | X25519: 32 B | `X25519MLKEM768`: 1,216 B ([RFC 10024](https://datatracker.ietf.org/doc/rfc10024/) §4.1) | +1,184 B |
| TLS server key share | 32 B | 1,120 B (§4.2) | +1,088 B |
| **Full handshake, both directions** | | | **+2,272 B** (derived: 1,184 + 1,088), once per new connection, not per request |
| JWT signature, raw | ES256: 64 B | ML-DSA-44: 2,420 B; -65: 3,309 B; -87: 4,627 B ([RFC 9964](https://www.rfc-editor.org/rfc/rfc9964.html) table 1) | +2,356 B for ML-DSA-44 |
| JWT signature as it travels (base64url) | about 86 chars | ML-DSA-44: 3,227 chars (derived: ⌈2,420 × 8 / 6⌉) | **+about 3.1 KB on every request** (derived: 3,227 − 86) |
| Public key in a JWKS entry | EC P-256: about 64 B | ML-DSA-44: 1,312 B raw, 1,750 chars base64url (derived) | about 1.7 KB per key, cached once per URL, negligible |

### Time (sourced throughput, per-operation time derived as 1 / throughput; single benchmark machines, not MokeQL)

| Operation | Throughput | Derived per op | Machine and source |
|---|---|---|---|
| ML-KEM-768 keygen / encaps / decaps | 61,248 / 54,329 / 45,912 per s | 16.3 / 18.4 / 21.8 µs | Xeon Platinum 8488C, [aws-lc PR 2631](https://github.com/aws/aws-lc/pull/2631) |
| ML-DSA-44 keygen / sign / verify | 18,151 / 4,794 / 19,064 per s | 55 / 209 / 52.5 µs | Xeon Platinum 8175M at 2.5 GHz, [aws-lc PR 3195](https://github.com/aws/aws-lc/pull/3195) |
| ML-DSA-65 verify; ML-DSA-87 verify | 10,894; 7,723 per s | 91.8; 129.5 µs | same |

No classical numbers are quoted because none came from the same machine and harness. The first measurement ticket records X25519, ECDSA P-256 and Ed25519 on the same box so the ratios are real.

### Estimates for MokeQL (to be replaced by measurement)

- **Per request on a reused connection: no change** for key exchange. The hybrid exchange happens once, in the handshake; after it the traffic is the same symmetric record layer. This is why connection reuse is the lever (below).
- **Per new connection, server side: about 18 µs of extra CPU** (estimate: one ML-KEM-768 encapsulation, from the 18.4 µs above; the X25519 half the server already pays), plus the 2,272 extra bytes. **A reconnect storm** (a node restart, a balancer failover): spec 02's floor is 50,000 connected sessions per node (H2a); if every one reconnects, that is 50,000 × 18.4 µs ≈ **0.9 core-seconds** of extra work per node, and about 114 MB of extra bytes (50,000 × 2,272 B), spread over however long the clients take to come back. Fine for one node; the H4 admission controls decide what happens when the storm is faster than that.
- **Per request with an ML-DSA-65 JWT (the reference level): about 92 µs of verification** (estimate, from the 91.8 µs above) **plus about 4.3 KB more on the wire per request** (derived: a 3,309 B signature is 4,412 base64url characters, minus ES256's 86). At 50,000 req/s that is about 216 MB/s of extra inbound traffic fleet-wide (derived). The token no longer fits HTTP/2's default 4,096 B header table, so header compression cannot help with it (estimate). For ML-DSA-44 tokens:
- **Per request with an ML-DSA-44 JWT: about 52 µs of verification** (estimate, from the 52.5 µs above) **plus about 3.1 KB more on the wire per request.** Spec 02 and [ADR 0017](../adr/0017-revised-latency-budgets.md) budget the whole auth stage at 10 µs p50 and 50 µs p99, **unmeasured**, because no JWT workload exists. One ML-DSA-44 verify alone is above that p99 budget on the benchmark machine; a post-quantum token on every request therefore needs a revised budget, a verified-token cache, or both. At spec 02's fleet workload (50,000 req/s) the extra token bytes are about 157 MB/s of inbound traffic (derived: 3,141 B × 50,000), about 1.3 Gbit/s fleet-wide, on HTTP/1.1; HTTP/2's header compression can help only if the token fits its dynamic table (4,096 B by default), which one 3.3 KB token does and several do not (estimate).
- **Memory:** the hybrid exchange's state (the ML-KEM keys) lives only through the handshake; a steady connection holds no more than before (hypothesis: to confirm with RSS). The bigger memory fact is not post-quantum: **spec 02's H3 (16 KiB per session) was set for plain HTTP, and turning TLS on adds per-connection TLS state to every session** whichever key exchange it uses. H3 must be re-measured with TLS on before anyone quotes a per-session number for a TLS deployment.
- **Binary size and build:** unknown. aws-lc-rs brings a C and assembly library with a CMake build requirement ([rustls docs](https://docs.rs/rustls/latest/src/rustls/lib.rs.html)) where ring has its own; the size difference is measured by [#132](https://github.com/pyowell/mokeql/issues/132), not guessed.

### Connection reuse, resumption and caches

- **Reuse is the main amortizer.** A handshake is paid per connection. ADR 0020's keep-alive and HTTP/2 model, a connector pool sized on purpose and one shared client mean most requests pay nothing for key exchange. Its idle timeout must be longer than the gap between a session's requests (10 s in the fleet workload), or each request re-handshakes; that is a pass/fail condition for PQ2 below.
- **Resumption amortizes the certificate, not the key exchange.** rustls resumes with `psk_dhe_ke` only, so a resumed TLS 1.3 connection still performs a hybrid key exchange (about 18 µs server side, by the estimate above). What resumption skips is certificate verification and the signature. Today that saves a classical chain; once private PKI uses ML-DSA certificates (each carries a 2,420 B signature and a 1,312 B key at ML-DSA-44) it saves much more. Server-side, the default session storage holds 256 sessions in memory, which is a near-zero hit rate at 500,000 sessions. **Stateless tickets** (`aws_lc_rs::Ticketer`) keep no per-session state, in line with ADR 0020, but need a ticket key shared across nodes and rotated; that is a design item for phase 2, not decided here.
- **0-RTT early data stays off** (rustls default `max_early_data_size` is 0); it has replay risk and no post-quantum angle.
- **Caches are unaffected by post-quantum key exchange.** The tier 1 caches are keyed by query text, role and metadata version, never by a token or a connection ([ADR 0015](../adr/0015-tier-1-caches.md), [ADR 0021](../adr/0021-decoded-call-cache-for-mcp-tool-calls.md)). Two cache questions do change: the JWKS cache (ML-DSA keys are bigger but few) and the open **verified-token cache** of ADR 0020. A post-quantum verify is several times the cost the budget allows, which strengthens the case for that cache; the risk it carries (a revoked token is accepted until its entry expires) is unchanged. It must key on a digest of the token, hold a bounded number of bytes, and never be keyed by anything the client can choose to inflate.

## Targets (proposed, to measure)

Numbered PQ1 to PQ9 like H1 to H6 in [spec 02](02-north-star-and-latency-budget.md). Every number is a proposal that the first measurement may revise, as ADR 0017 revised the budgets.

| # | Target | Checked by |
|---|---|---|
| PQ1 | **Inventory stays complete.** Every cryptographic crate in `Cargo.lock` is listed with a class (shipped or test only; vulnerable, weakened or not a security use; plan). A new crypto crate fails the check until it is classified. | Phase 0: `crypto-allowlist.toml` and `cargo xtask crypto-check`, an offline check run by `cargo xtask pr`, in the style of `brand-allowlist.toml`. |
| PQ2 | **Outbound is hybrid by default, with no new round trip and no failure for classical peers.** With the default profile, a connection to a test server that offers `X25519MLKEM768` negotiates it; a connection to a server that offers only classical groups completes **without a HelloRetryRequest** (zero extra round trips) and negotiates X25519 or P-256. Reusing connections holds: at the fleet workload's 10 s gap, no request re-handshakes. | Offline tests with an in-process rustls server (negotiated group, HelloRetryRequest count). The reuse check is part of the H2 step test run with TLS on. |
| PQ3 | **Inbound is covered.** Behind a proxy (decision 2): a documented, tested configuration for the proxies the docs name, checked by a test client that asserts the negotiated group. If a native listener is ever added (phase 2b): the same as PQ2, server side. | Test client in `xtask`; offline listener test. |
| PQ4 | **No cost on the request path.** A request on an established connection adds **0** instructions in the engine for post-quantum key exchange (the record layer is the same), and the instruction-count gate (`cargo xtask bench-gate`, 3%) passes unchanged for the change that switches the provider. | The existing gate, which covers every change to dependencies; no new per-PR run. |
| PQ5 | **New-connection cost is measured and bounded.** Handshake CPU per connection, handshake p50 and p99, and bytes on the wire are reported for classical and hybrid on the same machine. Proposed bound: hybrid adds at most **50 µs** of server CPU and at most **2,300 B** per full handshake (the estimates above plus margin). | A TLS step in `cargo xtask perf-full` ([#131](https://github.com/pyowell/mokeql/issues/131)), on demand only. |
| PQ6 | **Memory and size are reported, then capped.** RSS per idle connected session with TLS on (H3's method), with aws-lc-rs and with ring; binary size and build time for the same two builds. aws-lc-rs is approved (decision 3). The size increase #132 measures, ring against aws-lc-rs, is recorded as the input for the ceiling before phase 1 merges. No ceiling is proposed before that measurement exists. | [#132](https://github.com/pyowell/mokeql/issues/132)'s on-demand size and memory measurement, with the provider as one more variant. |
| PQ7 | **Post-quantum tokens verify correctly and safely.** ML-DSA-44, -65 and -87 tokens verify from a static key and from a JWKS entry of type `AKP`; a token whose `alg` does not match the configured key's algorithm is rejected (no algorithm confusion, no `none`); classical tokens still verify unless the config forbids them. A token of at least 4.5 KB (the reference level, ML-DSA-65, with claims) passes the node's header limits on HTTP/1.1 and HTTP/2. | Offline tests with the RFC 9964 examples as vectors. |
| PQ8 | **Post-quantum JWT verification has a measured budget.** With a JWT variant of the chinook workload (not built yet, spec 02), the auth stage's p50 and p99 are reported for HS256, RS256 (the algorithm Auth0, Okta and Clerk use today, including 3072-bit keys), ES256, ML-DSA-65 and ML-DSA-44, with the verified-token cache off and on. The budget row ("Auth, JWT", 10 / 50 µs, unmeasured) is revised from the result. | The JWT workload, run on demand. |
| PQ9 | **Crypto agility.** Algorithms, groups and profiles change by configuration alone, with no rebuild; an unknown or unsupported name stops startup with a message that names it. | Offline config tests. |

## Plan

Each phase is a set of tickets sized for one agent session; the PR lists them. Phases 0 to 2 touch the request path only through a dependency swap that the existing gate covers.

0. **Inventory as code.** `crypto-allowlist.toml` plus `cargo xtask crypto-check` (PQ1). Docs and one xtask; no engine change.
1. **Outbound hybrid (C2, C4, C5, C6).** A small `crates/mokeql-crypto` owns provider construction. Switch the shared client from ring to aws-lc-rs: either reqwest 0.12's `rustls-tls-webpki-roots-no-provider` feature plus an explicitly installed aws-lc-rs provider, or reqwest 0.13, whose default is aws-lc-rs but which also changes how roots are loaded (it depends on `rustls-platform-verifier` on `master`, not `webpki-roots`), so the choice is one for the ticket to measure. Profiles: `hybrid` (default: prefer `X25519MLKEM768`, fall back to classical), `hybrid-only` (refuse classical) and `classical` (the escape hatch for a peer that breaks on a large ClientHello, a documented exception). Tests for PQ2.
2. **Inbound (C1), proxy only (decision 2).** (a) A deployment page: which proxy settings give hybrid key exchange and how to test them (PQ3). (b) The TLS-on variant of H2 and H3 with the proxy in front, as part of #135. (c) **Later, only if (b) shows the proxy hop matters or a customer needs encryption to the engine:** a native TLS listener on the same provider and profiles, behind a Cargo feature and off by default, including the ticket policy above.
3. **Post-quantum JWT (C3).** First move `jsonwebtoken` 9 to 12 (also removes the direct ring dependency), after the JWT chinook workload gives the classical baseline (PQ8). Then add ML-DSA-44/65/87 and `kty: AKP` per RFC 9964, config-gated by algorithm. **Wait for upstream** (decision 4): ML-DSA comes from `jsonwebtoken` once PR 535 or its successor ships; MokeQL writes no verifier of its own and takes no unaudited crate. The trigger to start is whichever comes first: the upstream release, or an issuer (Auth0, Okta or Clerk) announcing a date for ML-DSA signing. Re-check the issuers each quarter. Until then, the hybrid TLS of phase 1 on the JWKS fetch is the interim protection.
4. **Symmetric, hash and the rest.** HMAC secret length: warn below 32 bytes in the default profile, refuse in `hybrid-only`; keep `sha256Hash` for persisted queries (C7); prefer AES-256-GCM and SHA-384 in profiles; decide TLS for OTLP (C12); doc what a webhook or plugin endpoint must offer.
5. **FIPS 140-3 build, optional (decision 1).** A `fips` build variant on aws-lc-rs's FIPS mode, with the version pinned and the certificate re-checked (the v3 module approves ML-KEM and not ML-DSA), for state and education contracts that require FIPS-validated cryptography. Built when such a contract is in view. A CNSA 2.0 profile is out of scope for now (it would need ML-KEM-1024 and ML-DSA-87, and rustls ships no `SecP384r1MLKEM1024`).
6. **Watch list.** HQC when it is a standard; hybrid and composite JOSE algorithms (none confirmed in an RFC); a post-quantum public web PKI; release artifact signing (CNSA 2.0 names LMS and XMSS for software signing, a CI matter, outside the engine).

## Measuring it without a per-PR bill

Nothing here adds a run to every pull request. The instruction-count gate keeps covering Rust and dependency changes; the cost of post-quantum TLS is a per-connection cost that the gate (plain HTTP) cannot see, so it is measured on demand:

- **Handshake, bytes, reconnect storm, reuse (PQ2, PQ5):** one TLS step in `cargo xtask perf-full` ([#131](https://github.com/pyowell/mokeql/issues/131), label `perf-full`, dispatch or release tag), classical and hybrid on one machine in one run, paired as spec 14 requires.
- **Size, memory, build time (PQ6):** the same measurement as [#132](https://github.com/pyowell/mokeql/issues/132), once by hand, with the provider as an extra variant, as input to the ADR's size ceiling.
- **Per-session memory and fleet tail with TLS on (H2, H3):** the load test ([#135](https://github.com/pyowell/mokeql/issues/135)), run once with TLS on through the proxy, as the input to decision 2's listener trigger, and not again until something changes.
- **JWT stage (PQ8):** the JWT workload, on demand.

## Open questions for Paul

Resolved Dec 8, 2026 (see "Decisions"):

1. ~~What does "post-quantum security level" mean?~~ **Resolved:** commercial hybrid (`X25519MLKEM768`, ML-DSA-65 reference); CNSA 2.0 out of scope; FIPS 140-3 optional later (decision 1).
2. ~~Inbound TLS: proxy or native listener?~~ **Resolved:** proxy only now; listener later only on the #135 result or a customer need (decision 2). Which proxies the docs name is left to the phase 2a ticket.
3. ~~aws-lc-rs instead of ring?~~ **Resolved:** approved; size measured in #132 first and recorded as the ceiling input (decision 3).
4. ~~JWT path, and who issues the tokens?~~ **Resolved:** Auth0, Okta and Clerk; wait for upstream ML-DSA support, no own verifier; hybrid TLS on the JWKS fetch in the meantime (decision 4).

Still open, each with a recommendation:

5. **Classical fallback:** may a peer that does not offer a hybrid group still connect? Recommended: yes by default (MCP agents and connectors run on many stacks), `hybrid-only` as an option for operators who want to refuse.
6. **Pinned keys over `jwkFromUrl`:** with hosted issuers that rotate keys (Clerk's docs advise the JWKS URL over a copied key), should the docs recommend pinning at all? Recommended: keep `jwkFromUrl` as the normal path with hybrid TLS, and describe pinning only as an option for self-run issuers.
7. **The verified-token cache (ADR 0020, question 9):** a post-quantum verify (about 92 µs at ML-DSA-65, about 52 µs at ML-DSA-44, estimates) is above the 50 µs p99 budget for the whole auth stage. Should the trigger "unless the JWT stage misses its budget" be treated as met once post-quantum tokens arrive? Not urgent while all three issuers sign with RSA.
8. **A per-connector classical exception:** a global `classical` profile only, or a per-data-connector setting in metadata (allowed by [ADR 0010](../adr/0010-metadata-may-diverge-from-stock-v3.md))? Recommended: global first.
9. **When to run the TLS-on load test:** decision 2 makes its result the trigger for a native listener. Should it run with the first #135 run, or after phase 1? Recommended: after phase 1, so the outbound side is measured in the same run.

## Sources

- [rustls releases, 0.23.44 to 0.23.48](https://github.com/rustls/rustls/releases) and [PR 3484, always prefer post-quantum key exchange](https://github.com/rustls/rustls/pull/3484)
- [rustls defaults rationale](https://docs.rs/rustls/latest/rustls/manual/_05_defaults/index.html), [aws-lc-rs key exchange groups](https://docs.rs/rustls/latest/rustls/crypto/aws_lc_rs/kx_group/index.html), [ServerConfig](https://docs.rs/rustls/latest/rustls/server/struct.ServerConfig.html), [client handshake source](https://docs.rs/rustls/latest/src/rustls/client/hs.rs.html), [crate docs](https://docs.rs/rustls/latest/src/rustls/lib.rs.html)
- [reqwest 0.12.28 Cargo.toml](https://github.com/seanmonstar/reqwest/blob/v0.12.28/Cargo.toml) and [reqwest master Cargo.toml](https://github.com/seanmonstar/reqwest/blob/master/Cargo.toml)
- [RFC 10024: PQ/T hybrid key agreement for TLS 1.3](https://datatracker.ietf.org/doc/rfc10024/) (Aug 2026)
- [RFC 9964: ML-DSA for JOSE and COSE](https://www.rfc-editor.org/rfc/rfc9964.html) (May 2026)
- [NIST IR 8547 final](https://csrc.nist.gov/pubs/ir/8547/final) and [PDF](https://nvlpubs.nist.gov/nistpubs/ir/2026/NIST.IR.8547.pdf) (Oct 27, 2026); [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final), [FIPS 204](https://csrc.nist.gov/pubs/fips/204/final), [FIPS 205](https://csrc.nist.gov/pubs/fips/205/final)
- [NSA, CNSA 2.0 algorithms advisory](https://media.defense.gov/2025/May/30/2003728741/-1/-1/0/CSA_CNSA_2.0_ALGORITHMS.PDF); [NSA, Immediate actions to push toward post-quantum (Dec 1, 2026)](https://media.defense.gov/2026/Dec/01/2004039413/-1/-1/0/CSA_Immediate_Actions_Push_Toward_PQC.PDF)
- [aws-lc-rs releases](https://github.com/aws/aws-lc-rs/releases), [v1.17.1](https://github.com/aws/aws-lc-rs/releases/tag/v1.17.1), [aws-lc PR 2631 (ML-KEM x86_64)](https://github.com/aws/aws-lc/pull/2631), [aws-lc PR 3195 (ML-DSA x86_64)](https://github.com/aws/aws-lc/pull/3195), [a third-party read of the FIPS certificates](https://rya-sge.github.io/access-denied/2026/12/04/aws-lc-ml-kem-ml-dsa-fips-library/) (secondary)
- [jsonwebtoken on crates.io](https://crates.io/crates/jsonwebtoken), [ML-DSA pull request 535](https://github.com/Keats/jsonwebtoken/pull/535), [jwt-simple](https://docs.rs/jwt-simple/latest/jwt_simple/), [latticegate-jose](https://crates.io/crates/latticegate-jose), RustCrypto [ml-dsa](https://crates.io/crates/ml-dsa), [ml-kem](https://crates.io/crates/ml-kem), [slh-dsa](https://crates.io/crates/slh-dsa)
- [Cloudflare: Automatic Key Exchange for origins](https://blog.cloudflare.com/automatic-key-exchange-for-origins/)
- Decision 1: [BSI TR-02102-1, version 2026-01](https://www.bsi.bund.de/SharedDocs/Downloads/EN/BSI/Publications/TechGuidelines/TG02102/BSI-TR-02102-1.pdf?__blob=publicationFile), [BSI TR-02102 page](https://www.bsi.bund.de/EN/Themen/Unternehmen-und-Organisationen/Standards-und-Zertifizierung/Technische-Richtlinien/TR-nach-Thema-sortiert/tr02102/tr-02102.html), [ANSSI-FT-115, TLS 1.3 post-quantum transition](https://messervices.cyber.gouv.fr/documents-guides/transition_post_quantique_tls_1_3.pdf), [Cloudflare PQC support by browser and library](https://developers.cloudflare.com/ssl/post-quantum-cryptography/pqc-support/)
- Decision 4: [Auth0 signing algorithms](https://auth0.com/docs/get-started/applications/signing-algorithms), [Auth0 community thread on ML-DSA](https://community.auth0.com/t/will-jwt-support-pqc-post-quantum-cryptography-replace-rsa-and-ecdsa-as-a-new-standard/192970), [auth0/auth0-auth-js#388](https://github.com/auth0/auth0-auth-js/pull/388), [Okta PQC roadmap blog](https://www.okta.com/blog/product-innovation/quantum-computing-identity-security-risks/), [Okta Security, Dec 3, 2026](https://sec.okta.com/articles/2026/12/Oktas-response-to-the-2-December-joint-statement-on-post-quantum-cryptography/), [Clerk changelog: 3072-bit signing keys](https://clerk.com/changelog/2026-12-04-rsa-3072-signing-keys), [Clerk manual JWT verification](https://clerk.com/docs/guides/sessions/manual-jwt-verification), [a third-party CIAM hybrid-TLS test](https://startwithidentity.com/rankings/best-post-quantum-ciam-vendors/) (secondary), [OpenID Foundation: Post-Quantum OpenID Connect](https://openid.net/post-quantum-openid-connect/)
- [NIST selects HQC](https://www.nist.gov/news-events/news/2025/03/nist-selects-hqc-fifth-algorithm-post-quantum-encryption) (Mar 2025)
