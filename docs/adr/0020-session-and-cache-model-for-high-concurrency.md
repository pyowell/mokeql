---
status: proposed
---

# Session and cache model for high concurrency: no per-session server state, caches keyed by what each stage reads, admission control with a bounded queue

Paul's goal of Dec 7, 2026 is "no degradation across 500k concurrent user sessions". Spec 02's section "High concurrency" turns it into targets H1 to H6. This ADR says how the engine is built to meet them. In short:

- **No per-session server state.** A node keeps nothing keyed by a session, token, user or connection beyond the open connection itself. Section 1 lists the bounded exceptions. Any node can answer an ordinary request, so the balancer needs no affinity. Only [working-set operations](0029-mcp-working-sets.md#owner-node-routing) require an owner node.
- **Caches are keyed by what their stage reads, never by session identity.** The normalized-query cache, the persisted-query store and the per-role catalogs are keyed by query and role (with variable values where the stage reads them), so every session of a role shares them. Two caches must key on session variables to be correct: [ADR 0015](0015-tier-1-caches.md)'s plan cache and [ADR 0008](0008-caching-is-opt-in-and-guarded.md)'s result cache. That is a tension with this goal, stated below with what each would need at 500,000 sessions. It is not settled here.
- **JWT verification.** Decoding keys are built once and JWKS documents are cached per URL, both shared by every session. Upstream today parses the key on every request and, in JWK-URL mode, fetches the JWKS over HTTP on every request. Verified tokens are cached in a bounded, short-lived, node-local cache (Paul's decision of Dec 8, 2026, section 3).
- **Connections.** HTTP/1.1 keep-alive and HTTP/2 with an idle timeout, a header-read timeout, a stream limit per connection and a connection bound per node.
- **MCP.** `/mcp` holds **0 bytes** of protocol session state, because MCP 2026-07-28 has no sessions. Anything a later decision adds is capped at 256 bytes and must travel with the client, not live in a server map.
- **Connector pools are sized on purpose.** Each data connector gets a per-node limit on requests in flight, and the idle pool matches it. Today the shared `reqwest::Client` has no limit at all.
- **Admission control.** At most L requests in flight per node, a FIFO queue of at most Q waiting, and at most W of waiting. Anything past that gets an immediate `503` with `Retry-After`. Admission runs before authentication and before the body is read, so shedding costs almost nothing. L = 256, Q = 512, W = 10 ms by default, set with `--max-in-flight`, `--max-queued` and `--max-queue-wait-ms` (open question 5).
- **Per-session memory budget.** At most 16 KiB per idle connected session on HTTP/1.1 and 40 KiB on HTTP/2 (section 8), measured as RSS growth per connection (spec 02, H3).

This is a technical decision, and Paul can overrule it. Every number in it is proposed, to be measured by the load test sliced with it on the map ([#1](https://github.com/pyowell/mokeql/issues/1)). Where it touches a decision that is still open, it says what that decision would need to hold at 500,000 sessions and does not pick: the per-session plan cache ([#86](https://github.com/pyowell/mokeql/issues/86)), request coalescing at high concurrency ([#120](https://github.com/pyowell/mokeql/pull/120), [ADR 0018](0018-request-coalescing-at-the-connector-client.md)), the MCP protocol era ([#94](https://github.com/pyowell/mokeql/issues/94)), and the nightly benchmark ([#115](https://github.com/pyowell/mokeql/pull/115)).

Spec: [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) (section "High concurrency", targets H1 to H6, and the budget rows "Auth, JWT" and "IR and plan"), [05 Caching](../spec/05-caching.md) (tiers 1 and 2), [03 Request pipeline](../spec/03-request-pipeline.md) (stage 1, auth, and the connector stage: "Tune HTTP/2 and keep-alive", "Cache JWKS"), [10 MCP frontend design](../spec/10-mcp-frontend.md) (items 5 and 6: connection reuse, "No session map, no locks"), [13 Observability](../spec/13-observability.md), [14 Benchmarking plan](../spec/14-benchmarking-plan.md). Decisions it builds on: [ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md), [ADR 0007](0007-own-mcp-layer-on-axum.md), [ADR 0008](0008-caching-is-opt-in-and-guarded.md), [ADR 0013](0013-latency-harness-is-our-own-rust-load-generator.md), [ADR 0015](0015-tier-1-caches.md), [ADR 0016](0016-crates-mcp-shape.md), [ADR 0017](0017-revised-latency-budgets.md), [ADR 0018](0018-request-coalescing-at-the-connector-client.md), [ADR 0019](0019-persisted-queries-by-hash.md), and the [MCP 2026-07-28 research note](../research/0029-mcp-stateless-http-and-protected-resource-metadata.md). The code was read at `1fb7dee00`. Nothing was built or run.

## What a session costs a node today

| Part | Today (read at `1fb7dee00`) | At 500,000 sessions |
|---|---|---|
| Connection | `axum::serve` on a `TcpListener` (`crates/engine/bin/engine/main.rs` line 236). axum 0.7 is built with `http2`, so it serves HTTP/1.1 and, it appears, HTTP/2 with prior knowledge (unverified). `axum::serve` sets no idle timeout, header-read timeout, stream limit or connection bound, and offers no way to set them. | Each connected session holds a socket, a connection task and hyper's buffers until the client closes it. Nothing bounds how many there are. |
| Authentication | JWT mode builds the decoding key from the configured PEM or secret on every request. In JWK-URL mode it fetches the JWKS over HTTP on every request, with a 60 s timeout (`jwt.rs` lines 472 to 512 and 612 to 622, in the JWT authentication crate under `crates/auth/`). | One identity-provider round trip per engine request in JWK-URL mode, which is 50,000 a second at the fleet workload's rate. An RSA PEM parse per request in fixed-key mode. |
| Session | Built per request from the token's claims and dropped with it. | Nothing kept. |
| Tier 1 caches | The normalized-query cache (role, operation name, text, variable values; 32 MiB) and the persisted-query store (digest; 16 MiB). Both are shared by every session ([ADR 0015](0015-tier-1-caches.md), [ADR 0019](0019-persisted-queries-by-hash.md), [#85](0015/as-built/85-parse-and-normalized-query-caches.md)). The plan cache is not built ([#87](https://github.com/pyowell/mokeql/issues/87)). | Bounded in bytes, whatever the session count. |
| MCP | Stateless: no `Mcp-Session-Id` and no session map ([ADR 0016](0016-crates-mcp-shape.md), research note item 6). Per-role catalogs are prebuilt bytes. | Nothing kept. |
| Connector client | `reqwest::Client::new()` (`crates/engine/src/state.rs` line 64): no limit on connections per host, an unbounded idle pool per host, and a 90 s idle timeout. | Connector connections grow with requests in flight. Nothing limits what one node sends to one connector. |
| Admission | None. Every accepted request is served, however many are in flight. | Overload shows up as latency for everyone and then as timeouts. Spec 02 H4 wants it to show up as `503`s. |

So the engine already keeps almost no state per session. What it lacks is the bounds: on connections, on requests in flight, on connector concurrency, and a cache in front of JWT keys.

## 1. No per-session server state

**The rule.** No node holds data keyed by a session's identity: not the token, the `sub`, a session id, the client address or the connection. The exceptions are data with a global bound that is keyed by the inputs a pure stage reads (section 2), or state that lives for one request (a coalescing flight, an SSE stream). Every request carries everything needed to answer it: its token, headers and body.

**Proposed Phase 6 exception.** Alongside section 3's verified-token cache, [ADR 0031](0031-mandatory-entitlement-stage.md#for-paul-to-confirm) proposes a node-local, byte-bounded, short-TTL entitlement cache keyed by principal, provider, metadata version and token marker if present. Any node can refill it without affinity. See [As built: entitlement cache](0031/as-built/261-entitlement-cache.md) for the storage switch.

**Working-set exception.** [ADR 0029](0029-mcp-working-sets.md#owner-node-routing) needs an owner index keyed by the verified issuer and subject plus a digest of the owning token or session so revocation can retire every affected handle immediately. Only the owner keeps the index, in-memory rows, temp-table lease descriptors and quota counters. Charge them against a [separate node memory cap](../spec/02-north-star-and-latency-budget.md#working-set-budget) outside H3. Enforce row and byte limits per set and fleet-wide quotas per principal. Sets expire after 15 minutes idle and never outlive the owner credential. Drop all sets on reload or permission change.

Only for working-set create, read and drop, the entry engine uses a hash of the verified issuer and subject to select an owner from a shared node list and forwards remote calls over mutual TLS, while any non-owner destination returns `-32603` for reads or `WORKING_SET_UNAVAILABLE` for tools.

**Write previews.** [ADR 0030](0030-selective-mcp-writes.md#from-dry-run-to-one-execution) uses bounded records keyed by handle digest in a store shared by eligible executors.

**Why.** Spec 02's H5 sends each request to any node, round robin. A per-session map would have to be either copied to every node (memory × N) or made sticky (a node failure drops sessions, and load follows sessions rather than requests). Per-session memory would also grow with the session count, not with the load, which breaks H3.

**How it is checked.**

- The load test sends each session's requests round robin over the nodes, and H1 and H5 must hold.
- H3 checks that memory per idle session stays within its budget and does not grow over the measured phase.
- A code review rule, added with the build: any new map or cache in the engine names its key and its bound in its doc comment, and a key that holds a token or a session id needs a reason in an ADR.

## 2. Caches keyed by what each stage reads, never by session identity

A cache shared by every session of a role is what makes "caching helps" true at 500,000 sessions. A cache with an entry per session holds 500,000 times as many entries for the same hit ratio.

| Cache | Key | Shared by | At 500,000 sessions |
|---|---|---|---|
| Normalized query ([ADR 0015](0015-tier-1-caches.md), built in #85) | Role, operation name, text, variable values | Every session of a role that sends the same text and values | Fits. The hit ratio depends on how many clients send the same variable values. The fleet workload's 90 % repeat share is an assumption, and the run reports the measured ratio. If clients send a per-user value as a GraphQL variable (a user id, say), this cache becomes per user too. Moving that value into a session variable, where permissions read it, keeps the normalized query shared. |
| Persisted-query store ([ADR 0019](0019-persisted-queries-by-hash.md)) | SHA-256 digest of the text | Everyone | Fits. |
| Per-role catalog and `tools/list` bodies ([ADR 0016](0016-crates-mcp-shape.md)) | Role, metadata version | Every session of a role | Fits. Session variables never change what is listed. |
| JWT decoding keys and JWKS (section 3) | Configured key, or JWKS URL and `kid` | Everyone | Fits. |
| Plan cache ([ADR 0015](0015-tier-1-caches.md), not built, #87) | Role, **every session variable**, forwarded header values, OpenDD query | Only sessions whose session variables and forwarded headers are all equal | **Tension**, below. |
| Result cache ([ADR 0008](0008-caching-is-opt-in-and-guarded.md), spec 05, phase 5) | Role and every session variable, always, plus the query and variable values | Same as the plan cache | Out of scope for the targets (spec 02). ADR 0008's rule that session variables are always in the key stands. |
| Coalescing flights ([ADR 0018](0018-request-coalescing-at-the-connector-client.md), #120) | The connector request as sent, plus the write epoch | Requests in flight at the same moment with the same connector request | **Open at high concurrency**, below. |

**The plan cache at 500,000 sessions (#86 is undecided; this does not decide it).** ADR 0015 keys the plan on every session variable, because authorization-rule conditions make some of them change the plan's structure. That key is right by construction, and this ADR does not narrow it. What it would need to hold to pay off at 500,000 sessions:

- **Entries.** With requests spread round robin (H5), every node sees every session. When a role's permissions read a per-user variable, a node needs about sessions × queries per session keys to hit: 500,000 × 5 = 2.5 million for the fleet workload. At an entry size of a few KiB (not measured; #87 measures it), that is several GiB per node, against a 32 MiB bound. At that bound, almost every per-user plan lookup misses. W-TinyLFU keeps one-off keys from pushing out hot ones, so the cost is the miss path, not thrashing.
- **What would make it pay.** One of these, none chosen here: (a) a bound large enough to hold every per-user key, which costs far more than the 16 KiB per session budget; (b) balancer affinity, so a node sees 1/N of the sessions, which drops H5's "any node answers any request" for plan hits and still needs about 1/N of (a); (c) a key that holds only the session variables the role's permissions read. That key is still exact, but it differs from ADR 0015's and needs its own proof and leak test, and it stays per user wherever a permission reads a per-user variable.
- **What it must not do.** When it does not pay, its miss path must stay within spec 02's "IR and plan, plan-cache miss" budget (70 / 150 µs). Its memory must stay under its global byte bound, never per session. The load test reports the plan cache's hit ratio on the fleet workload, so #86 and #87 can be decided with that number.
- **#86's questions stay open:** whether it obeys `MOKEQL_CACHE=off`, and whether the tier 1 bounds get a setting.

**Request coalescing at 500,000 sessions (#120 / ADR 0018: undecided at high concurrency; this does not decide it).** What it would need to hold:

- **Bounded memory.** The flight map holds at most one entry per connector request in flight. Under admission control (section 7) that is at most L per node, so its memory is at most L × the largest connector request body. It needs no bound of its own.
- **A share that joins.** Requests join only when the connector request is byte for byte the same, and that includes the predicates built from session variables. When a role filters on a per-user variable, only requests of the same user, or of users with the same values, can join. The load test reports the joined share on the fleet workload.
- **No tail rise.** #120 measured p99 up about 8 % at one core and concurrency 8, likely because every waiter wakes at once. On the fleet workload, H1's 105 % must hold with coalescing on, paired against a build with it off (`HttpContext::ndc_flights = None`), and the miss path must stay within ADR 0018's instruction bound on the requests that do not join.
- **Its switch stays Paul's** (ADR 0018, questions 1 and 2).

## 3. JWT verification caching

Session verification stays per request: each request's signature, expiry, issuer and audience are checked, as today. What is cached is what every session shares:

- **Fixed keys are parsed once.** The decoding key, and the list of algorithms it accepts, are built when the auth config is resolved and reused for every request. Today they are built per request (`get_decoding_key`, `jwt.rs` line 454), which for RSA and EC means a PEM parse every time.
- **JWKS is cached per URL.** One cache entry per configured JWKS URL holds the parsed decoding keys by `kid`:
  - Freshness comes from the response's `Cache-Control: max-age`, clamped to between 60 s and 24 h. With no `max-age`, it is 5 minutes.
  - A token with a `kid` that is not cached triggers one refresh. Refreshes are joined (one fetch in flight per URL) and rate-limited to one every 10 s per URL, so a flood of tokens with made-up `kid`s cannot turn into a flood of fetches.
  - When a refresh fails, the last good keys are used for up to 24 h after they were fetched, and the failure is logged and counted. Past that, requests fail as they do today.
  - The 60 s fetch timeout stays, but no request waits for a refresh while there are cached keys whose freshness has merely run out. That request uses the cached keys, and the refresh runs in the background.
- **Verified tokens are cached, bounded and short-lived** (decided by Paul, Dec 8, 2026: "Build keys once and add the bounded verified-token cache"). The first version of this ADR held the cache back unless the JWT stage missed its budget. [#154](https://github.com/pyowell/mokeql/pull/154) measured it (one core, one batched run, [as-built note](0020/as-built/153-jwt-rs256-3072.md)) and it does miss, at both key sizes:

  | Per token, RS256 | Instructions | Wall time (median) | Key build alone | Without the key build |
  | --- | ---: | ---: | ---: | ---: |
  | 2048-bit | 503,055 | 17.67 µs | 69,239 (1.96 µs) | about 15.7 µs |
  | 3072-bit | 964,650 | 32.61 µs | 86,229 (2.57 µs) | about 30.0 µs |

  Spec 02's "Auth, JWT" row is 10 µs p50 / 50 µs p99. Building the key once removes only about 2 µs; the signature check is the cost, and 3072-bit keys (Clerk's new default) nearly double it. A cache hit replaces the signature check with a digest and a lookup. The constraints, each of which the build must meet and test:

  - **Keys.** Decoding keys are built once, at config load and on each JWKS refresh, never per request (the first bullet of this section).
  - **Key of an entry: a digest of the full token bytes** (SHA-256, collision-resistant), never a prefix, never the claims alone. A token that differs by one byte misses. An entry holds the verified result (the identity inputs and the `exp` and `nbf` the check read), not the token.
  - **Lifetime.** An entry lives until the earlier of the token's `exp` and a configurable maximum, **30 s by default** (conservative on purpose: it is also the longest a revoked token or a removed key can stay accepted). Every hit re-checks `nbf` and `exp` against the current time, so a cached token never outlives its own expiry or acts before its start.
  - **What is never cached.** A token without `exp`. Any failure (bad signature, expired, wrong issuer or audience, unknown `kid`): a failed token costs a full check every time, so a flood of bad tokens cannot fill the cache.
  - **Key rotation.** When a JWKS refresh changes the key set, entries tied to a removed `kid` are invalidated, or the whole cache is cleared, whichever is simpler to make correct. A fixed key (PEM or secret) that changes with the config clears the cache.
  - **A byte bound, not only an entry bound.** The cache has a configurable cap in bytes on the weighed size of its entries (**32 MiB by default**), a node-wide bound and not a per-session one. Eviction costs O(1) per operation. At 500,000 sessions the cache cannot grow with the sessions: past the cap it evicts, and a session whose entry was evicted pays one full check (the hit ratio falls, memory does not rise). The cap counts toward the node's memory and H3 is re-measured with it full.
  - **Low contention.** The hot path takes no global lock: a sharded or lock-free structure (the workspace already has `moka` with a weigher, per-entry expiry and O(1) eviction, as in [ADR 0015](0015-tier-1-caches.md)'s tier 1 caches).
  - **Off switch and the revocation lag.** The operator can turn the cache off (and set the maximum lifetime and the cap). The docs say plainly that with the cache on, a token whose user was disabled, or whose signing key was revoked at the issuer without a JWKS change, is still accepted for at most the lifetime (30 s by default) or the token's `exp`, whichever is earlier.
  - **No identity in a shared place.** The cache is local to the node and is never shared or sent anywhere; no header carries it. Operator-facing names, if any are exposed, are `x-mokeql-*` or MokeQL setting names.

  Section 1's rule is kept: this is the one place where state is keyed by a token, and this decision is the "reason in an ADR" that rule asks for. The state is bounded by bytes, short-lived, rebuilt from the token on a miss, and a node that has none answers any request.
- **Webhook mode is out of the target.** It costs a network round trip per request (spec 03). Caching webhook results (spec 03: "only with a short TTL keyed by token hash") is per-session state and is not proposed here.

**Upstream files.** The key and JWKS caches edit the JWT crate's `jwt.rs` and the place where its config is resolved, and each edited file gets its notice ([ADR 0012](0012-patch-list-generated-from-notices-in-files.md)). The cache itself is MokeQL's own code. Size: about 2 upstream files and 40 to 80 lines (estimate).

## 4. Connections: HTTP/1.1 keep-alive and HTTP/2

- **Both protocols, on purpose.** The node serves HTTP/1.1 with keep-alive and HTTP/2 with prior knowledge (h2c) on the same port, as `axum::serve` appears to today. TLS and ALPN stay with the balancer (spec 02 leaves TLS out of the targets).
- **Connection settings.** `axum::serve` exposes none of these, so the build serves through hyper-util's connection builder in `main.rs` instead of `axum::serve`. That file is already marked as edited.

| Setting | Proposed | Why |
|---|---|---|
| Keep-alive idle timeout | 600 s | Longer than the load test's longest gap between a session's requests (about 330 s at its lightest steps), so a quiet session keeps its connection; a parked HTTP/1.1 connection costs about 1.7 KiB meanwhile ([#167](0020/as-built/167-memory-per-session.md)). |
| Header-read timeout | 5 s | A client that trickles its headers holds a connection without ever reaching admission. |
| HTTP/2 concurrent streams per connection | 100 | Bounds one connection's share of L. |
| HTTP/2 keep-alive ping | Every 30 s, closing the connection after a 10 s timeout | Finds dead peers behind a balancer. |
| Connection bound per node | 65,536 | Above the 50,000 floor (spec 02, H2a). Past the bound, a new connection's first request gets `503` and the connection is closed (H6). |

- **Behind a balancer.** When an L7 balancer pools its connections to the nodes, a node sees the balancer's connections, not the sessions'. The targets are set for the worse case, where each session holds its own connection to a node, because that is what bounds memory per session. The load test runs that case.
- **Engine to connector.** HTTP/2 to connectors stays in phase 3 (spec 15). Section 6 sizes the HTTP/1.1 pool.

## 5. MCP session state: zero bytes, at most 256 if a later decision needs any

MCP 2026-07-28 has no sessions: no `initialize`, no `Mcp-Session-Id`, and every request carries its protocol version and client capabilities in `_meta` (research note, items 1 to 6). So a `/mcp` client holds **0 bytes** of protocol state on the server, apart from its connection, which falls under the same 16 / 40 KiB budget as `/graphql`.

| What a `/mcp` session could hold | Bytes on the server | Where it lives |
|---|---|---|
| Protocol version, client capabilities | 0 | In each request's `_meta` and headers |
| Role, session variables | 0 | In each request's token, resolved per request |
| `tools/list` and other list bodies | 0 per session | Per role, prebuilt ([ADR 0016](0016-crates-mcp-shape.md)) |
| Paging cursors | 0 | Opaque cursors returned to the client |
| A `subscriptions/listen` stream, if ever answered | One held request | Counts as one request in flight under admission control (section 7) for as long as it is open |
| [Working sets (ADR 0029)](0029-mcp-working-sets.md) | Separate node cap and fleet-wide principal quotas | Owner only, 15 minutes idle at most and never past credential expiry or revocation (section 1) |
| [Write previews (ADR 0030)](0030-selective-mcp-writes.md) | Separately bounded per operation | Single-use records keyed by handle digest |

**The cap.** If a later decision needs per-client protocol state, it is capped at **256 bytes** per client. It must be carried by the client, as an opaque value the server signs, and never kept in a server map. For example, if #94 chooses dual-era serving for 2025-11-25 clients, that older revision lets a server skip `Mcp-Session-Id` altogether (research note, "Legacy clients"), so dual-era serving would also stay at 0 bytes. Which era `/mcp` serves stays open in #94.

## 6. Connector pool sizing

Today a node sends a connector as many requests at once as it has in flight. The shared `reqwest::Client` opens a new connection whenever its idle pool is empty, and it has no limit per host.

- **A limit per connector per node.** Each data connector URL gets a semaphore of P permits, held for the connector round trip (`send_request` and `read_response_body`). A request waiting for a permit shows in the connector stage's time. It is still bounded overall, because it already counts as one of the L requests admitted (section 7).
- **P is sized from the connector, not from the engine:** P = (the requests a connector deployment can serve at once, for ndc-postgres about its database pool size) ÷ (the number of nodes sending to it), rounded up. The proposed constant until it has a setting is **P = 64** per connector per node. The load test records the connector's pool size and the observed connector concurrency at C_rps.
- **The idle pool matches P.** `pool_max_idle_per_host(P)`, a 90 s idle timeout as today, and `tcp_nodelay(true)`. Once warm, a node keeps P connections per connector open and opens none per request.
- **Coalescing comes before the permit.** A request that joins a flight (ADR 0018, if it stays) takes no permit, since it sends nothing.
- **Upstream files.** `crates/engine/src/state.rs` (the client builder, already marked as edited) and `execute/src/ndc/client.rs` (taking the permit around the round trip). The semaphores are MokeQL's own code, kept per connector URL in `HttpContext`. Size: about 3 upstream files and 30 to 60 lines (estimate).

## 7. Admission control: a bounded queue, a bounded wait, an explicit `503`

**The layer.** One tower layer of MokeQL's own, in a new crate `crates/admission` of about 150 lines plus tests, outermost on the request routes:

- It runs **before authentication and before the body is read**. A shed request costs a header parse and a `503`, with no JWT check and no body read. A waiting request holds only its headers.
- It is built on a `tokio::sync::Semaphore` with L permits, which hands them out in FIFO order, plus a waiter count and a `tokio::time::timeout` of W on the wait.
- **The rules.** If fewer than L requests are in flight, the request is admitted. If L are in flight and fewer than Q are waiting, it waits, at most W. If Q are already waiting, or the wait reaches W, it is answered at once with `503` and `Retry-After: 1`.
- **The `503` body.** `/graphql` and JSON:API get a GraphQL-style `{"errors":[{"message": …}]}`. `/mcp` gets a JSON-RPC error with no id, through `mcp::middleware_error_response`, the one function where ADR 0016 shapes `/mcp`'s middleware errors.
- **What is exempt.** The health route, and the metadata route if served. They take no permit.
- `tower`'s own layers do not fit. `ConcurrencyLimitLayer` lets requests wait without bound. `LoadShedLayer` has no queue at all.

| Bound | Proposed | Reasoning, to be replaced by the load test's numbers |
|---|---|---|
| L, requests in flight per node | 256 | By Little's law, 5,000 req/s at about 3 ms each is about 15 in flight at H2a's floor. 256 leaves room for slow queries and connector waits, and caps the in-flight memory. |
| Q, requests waiting | 512 | Absorbs a burst of about 100 ms at the floor rate. |
| W, longest wait | 10 ms | About three times the single-user p99 of the reference workload (3.6 ms, upstream at one core, concurrency 1). H4(d) promises admitted requests at most this much over single-user p99. |

- **Fixed first, adaptive if needed.** Fixed bounds are simple to reason about and to test. If the step test shows that no fixed L meets both H2 (flat up to C_rps) and H4 (bounded past it) on the node type, an adaptive limit is the next step. That would be gradient or AIMD style, moving L by measured latency, under the same Q, W and `503` rules.
- **Observability.** In flight, waiting, shed (by reason: queue full or wait timeout) and the wait time become counters and a histogram next to spec 13's latency metrics. A request that waited gets a `Server-Timing` stage `admission_wait`. That name is technical, as `join_ndc_flight` was, and Paul can overrule it. Whether the `503` also names its reason in an `x-mokeql-*` response header is a naming question (below), so the build adds none.
- **Upstream files.** `main.rs` or `routes.rs` gains one `.layer(...)`. Both are already marked as edited. Size: about 1 to 2 upstream files and under 10 lines.

## 8. Per-session memory budget: 16 KiB on HTTP/1.1, 40 KiB on HTTP/2

**The budget** is what one idle connected session adds to the engine's RSS: its socket's user-space side, the connection task, hyper's connection state and buffers, and, for HTTP/2, the stream and header-compression tables. Estimated, not measured:

- hyper's HTTP/1.1 read buffer starts at 8 KiB and is kept between requests on a keep-alive connection;
- the task and connection state are about 1 to 2 KiB;
- HTTP/2 adds two 4 KiB HPACK tables and its flow-control state.

Hence the proposed **16 KiB** for HTTP/1.1 and **32 KiB** for HTTP/2. At the 50,000-session floor that is 0.8 / 1.6 GiB per node.

**Revised for HTTP/2: 40 KiB** (Paul, Dec 9, 2026, [#167](https://github.com/pyowell/mokeql/issues/167), [as-built note](0020/as-built/167-memory-per-session.md)). Measured, an idle HTTP/2 session holds about 37 KiB of heap and 40 to 41 KiB of RSS. About 28 KiB of that is three buffers the HTTP/2 library (h2) allocates for every connection and keeps while it is idle (16 KiB to write, 8 KiB to read, 4 KiB for HPACK), with no setting to shrink them. Getting under 32 KiB would mean patching h2, which is not done. At the 50,000-session floor, 40 KiB is 2.0 GiB per node. HTTP/1.1 stays at 16 KiB: idle connections measure about 3.4 KiB.

**Not counted in it:**

- the tier 1 caches and JWKS cache, which have global byte bounds (80 MiB at most for tier 1, ADR 0015);
- requests in flight, which admission control bounds at L + Q, and whose memory H4(f) caps at 110 % of RSS at C_rps;
- kernel socket buffers, reported beside it (spec 02, H3).

**How it is measured** (spec 02, H3):

1. Warm up with one session.
2. Read RSS from `/proc/<pid>/smaps_rollup`.
3. Open C_conn sessions. Each sends one request and then stays idle for at least 5 s.
4. Read RSS again. (RSS after − RSS before) ÷ C_conn is the figure.
5. Repeat after the 300 s measured phase. Growth of more than 10 % of the budget (1.6 KiB on HTTP/1.1, 4 KiB on HTTP/2) is a leak (Paul, Dec 9, 2026, [#167](https://github.com/pyowell/mokeql/issues/167): against the budget, not the figure, which the change to idle HTTP/1.1 connections made nine times smaller).
6. Report HTTP/1.1 and HTTP/2 separately.

The engine uses mimalloc. If its retained pages blur the figure, the result also reports mimalloc's own committed-bytes statistic.

**If it does not fit**, the levers are, in order:

1. shrink hyper's idle read buffer between requests;
2. shorten the idle timeout;
3. lower the connection bound per node and add nodes.

## Tests and measurement

- **The load test** ([#134](https://github.com/pyowell/mokeql/issues/134), the harness; [#135](https://github.com/pyowell/mokeql/issues/135), the test and its first run) checks H1 to H6 on the fleet workload. It runs only on a `perf-full`-labelled pull request, by manual dispatch, or before a release. It never runs on every pull request, and this ADR does not change any workflow. Beside the connected sessions' p99, the report gives the load generator's send lag, the engine's root span less the connector round trip, and the connector round trip, each paired the same way. A step whose send lag rose past 105 % of the run at the bound's is **not measured**: the load generator, not the node, fell behind. A step is backend-bound only when the connector's p99 rose and the send lag did not.
- **Offline tests the build adds:**
  - admission: a test with a stub service that holds permits checks the queue bound, the wait bound, FIFO order, the `503`s and the exempt routes;
  - JWKS: a local HTTP stub checks freshness from `max-age`, the unknown-`kid` refresh and its rate limit, joined refreshes, and serving the last good keys on failure;
  - connector permits: a test checks that at most P connector requests are in flight per connector.
- **Instruction counts.** An `iai_admission` bench joins the gate (`cargo xtask bench-gate`). It measures the uncontended admit path, which every request pays, and that path must cost less than 1 % of `build_ndc_request` for the reference query.
- **No change to single-user latency.** `chinook.json` against `main` at `one-core-c1` shows no p50 or p99 rise beyond the run-to-run spread. The admission layer, the key cache and the permits must cost nothing measurable at concurrency 1.

## Considered options

- **Balancer affinity (sticky sessions).** It would let per-session caches hit, the plan cache in particular. Rejected as the default: a node failure moves its sessions all at once, load follows sessions rather than requests, and it ties H5 to the balancer. It stays an option for #86 (section 2, (b)).
- **No verified-token cache.** The first position. Reversed by Paul on Dec 8, 2026 after #154 showed the JWT stage over its budget at both key sizes (section 3). What remains rejected is an unbounded or long-lived cache, one keyed by a prefix or the claims, and one shared between nodes.
- **Shedding on CPU or latency signals instead of an in-flight limit.** These are harder to test offline and react after the fact. They are kept as inputs to an adaptive limit if the fixed one fails.
- **A LIFO queue under overload** (newest first, so the requests still likely to be wanted are served). It gives better goodput when clients time out, but it is unfair to the oldest waiters. FIFO with W bounding the wait gives the same bound on staleness and is simpler. Revisit if H4(e) fails.
- **tower's `ConcurrencyLimitLayer` plus `LoadShedLayer`.** Rejected: one waits without bound and the other has no queue (section 7).
- **A shared cache tier (Redis-compatible) for tier 1.** Rejected: tier 1 entries are cheap to rebuild and a network hop would exceed the hit-path budgets. Spec 05 keeps a shared L2 for the result cache only, in phase 7.
- **Leaving `axum::serve` as it is.** Rejected: it offers no idle timeout, header-read timeout or connection bound, and H3 and H6 need them.

## Consequences

- **Spec 02** gains the targets (section "High concurrency"). This ADR adds no row to its existing tables.
- **ADR 0015's plan cache and ADR 0008's result cache keep their session-variable keys.** This ADR records that at 500,000 sessions such keys hit only for sessions with equal session variables, and asks that #86 and #87 be decided with the load test's measured hit ratio. It overrules neither.
- **ADR 0018** gains a high-concurrency condition to meet (section 2) but keeps its own keep-or-remove rule. Its switch stays Paul's.
- **ADR 0013's harness** gains an open-loop mode, a way to hold many idle connections, and RSS sampling, through the load-test tickets. Its closed loop stays the default for the existing workloads.
- **New code:**
  - `crates/admission`;
  - a JWKS and key cache beside the JWT crate;
  - a bounded verified-token cache in the same place (section 3);
  - per-connector permits in `HttpContext`;
  - the serve loop in `main.rs`.

  Altogether about 6 upstream files and 100 to 170 lines, each file with its notice.
- **Settings.** L, Q, W and the connection bound are settings (`--max-in-flight`, `--max-queued`, `--max-queue-wait-ms`, `--max-connections` and their `MOKEQL_` environment variables; open question 5). The timeouts and P are constants.

## Open questions

These are for Paul. Each is decided later, not here.

1. **Is 105 % the "few percent"?** H1 and H2 say p99 at most 105 % of single-user. #9 saw an 8 to 31 % p50 spread between unpaired runs of one build, so the targets are judged on ratios paired within rounds. If even paired ratios spread past 5 %, either more rounds or a looser number is needed. Which?
2. **The workload's shape is a product assumption:** 0.1 req/s per session, 10 roles with a Zipf spread, 90 % repeated requests, 80 / 20 `/graphql` to `/mcp`. Does it match the users you expect?
3. **The capacity floor.** Is at least 50,000 sessions and 5,000 req/s per node, so at most 10 nodes for 500,000, the right sizing? Or should the floor be per core?
4. ~~**The overload response.** `503` with `Retry-After: 1` is proposed. Should it also carry an `x-mokeql-*` header naming the reason (queue full, wait timeout, connection bound), and what is it called?~~ Resolved by Paul, Dec 9, 2026 ([#164](https://github.com/pyowell/mokeql/issues/164)): the `503` carries `Retry-After: 1` and the reason header `x-mokeql-overload-reason` (`queue_full`, `wait_timeout` or `connection_bound`). On `/mcp` the body is a JSON-RPC error with the server-defined code `-32001`.
5. ~~**Operator settings.** Should L, Q, W, the connection bound, the idle timeout and P get settings, and what are they called?~~ Resolved by Paul, Dec 9, 2026: the connection bound is `--max-connections` / `MOKEQL_MAX_CONNECTIONS` ([#165](https://github.com/pyowell/mokeql/issues/165)), and L, Q and W are `--max-in-flight`, `--max-queued` and `--max-queue-wait-ms`, env `MOKEQL_MAX_IN_FLIGHT`, `MOKEQL_MAX_QUEUED` and `MOKEQL_MAX_QUEUE_WAIT_MS` ([#173](https://github.com/pyowell/mokeql/issues/173)). As built, those four are settings with the defaults of sections 4 and 7 (65,536; 256, 512 and 10 ms), and `0` is rejected for each. The idle timeout (600 s, section 4) and P (section 6, not built) have no setting yet. Paul's #173 decisions: L = 256 stays the default, tuned per deployment with the flags; admitted p99 under overload is judged against the connector's own p99, not single-user p99; L = 96 and 128 get no separate run.
6. **The per-session plan cache (#86)** and **coalescing at high concurrency (#120, ADR 0018)** stay open. Section 2 says what each would need at 500,000 sessions.
7. **Balancer affinity.** [Paul, Dec 14, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7715780898) requires later working-set reads to reach their owner ([ADR 0029](0029-mcp-working-sets.md#owner-node-routing)). Section 1 routes create, read and drop to one owner. Ordinary traffic and H5 need no affinity.
8. **Webhook authentication.** Is it right to leave webhook mode out of the 500,000-session target?
9. ~~**A verified-token cache** is held back unless the JWT stage misses its budget. Is that the right trigger?~~ Resolved by Paul, Dec 8, 2026: build keys once and add the bounded verified-token cache, with the constraints in section 3. Still open inside it: the default lifetime (30 s) and byte cap (32 MiB) are proposals the load test tunes, and the operator-facing setting names are Paul's.
10. **Working sets.** [Paul, Dec 13, 2026](https://github.com/pyowell/mokeql/issues/239#issuecomment-7687162271) chose storage by size with a separate budget ([ADR 0029](0029-mcp-working-sets.md#quotas-and-store-choice)).

## Notes as built

- [As built: the open loop, generated sessions and the fleet workload in the latency harness (#134)](0020/as-built/134-harness-open-loop-and-sessions.md)
- [As built: RS256 JWT verification with 3072-bit keys next to 2048-bit (#153)](0020/as-built/153-jwt-rs256-3072.md)
- [As built: the high-concurrency load test and its first run on main (#135)](0020/as-built/135-first-load-test.md)
- [As built: the load test judges flatness against its 10 % step, not the single-user pass (#168)](0020/as-built/168-flatness-against-the-light-step.md)
- [As built: verified-token cache counters at /metrics, and the load test's measured hit ratio (#166)](0020/as-built/166-verified-token-cache-counters.md)
- [As built: admission control, a 503 with Retry-After and a reason header (#164)](0020/as-built/164-admission-control.md)
- [As built: a connection bound per node, 65,536 by default, and the same 503 past it (#165)](0020/as-built/165-connection-bound.md)
- [As built: L, Q and W as settings, the wait bound held, and a run over L = 64 to 256 (#173)](0020/as-built/173-admission-tuning.md)
- [As built: memory per idle session, parked HTTP/1.1 connections and never-indexed HTTP/2 headers (#167)](0020/as-built/167-memory-per-session.md)
- [As built: /health answers 503 at the connection bound, and ADR 0020's open questions 4 and 5 resolved (#175)](0020/as-built/175-health-at-the-bound.md)
- [As built: H6 judged against a run at exactly the connection bound, paired within rounds (#176)](0020/as-built/176-h6-against-the-run-at-the-bound.md)
- [As built: where H6's over-bound p99 goes, the engine's server-side total beside the connector's (#181)](0020/as-built/181-where-the-over-bound-p99-goes.md)
- [As built: H6's send-lag rule, the send lag at every step, and the refused sessions in their own process (#183)](0020/as-built/183-send-lag-rule-and-refused-sessions-apart.md)
- [As built: the load test caps TIME_WAIT itself, and the load generator's bind failures are infrastructure (#184)](0020/as-built/184-time-wait-cap-and-load-generator-failures.md)
- [As built: per-node connector limits and idle connections (#213)](0020/as-built/213-connector-limits.md)
- [As built: NDC connector transport (#232)](0020/as-built/232-connector-transport.md)
- [As built: opt-in role labels for result-cache counters (#236)](0020/as-built/236-metrics-role-labels.md)
