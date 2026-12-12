# As built: per-node connector limits and idle connections (#213)

Under [ADR 0020](../../0020-session-and-cache-model-for-high-concurrency.md), section 6, “Connector pool sizing”.

## Pinned semantics

The [lockfile](../../../../Cargo.lock) resolves both `engine` and `execute` to reqwest 0.12.28. The 0.13.5 entry belongs to `rmcp`.

**Two limits use P.** [reqwest passes `pool_max_idle_per_host(P)` to hyper-util](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#973-976). hyper-util 0.1.20 [keys the pool by scheme and authority](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/client.rs.html#933-936) and [drops excess idle connections](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/pool.rs.html#348-405). P is a ceiling on retained connections. It neither preopens sockets nor bounds active sends. [HTTP/2 can share one connection across requests](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/pool.rs.html#57-72). Under section 6, two connector base URLs differing only in path share that idle cap but each gets P permits. Aliases of one URL share its permits.

**Client defaults.** [`Client::new()` uses the default builder](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#2482-2491). Setting only the idle cap replaces `usize::MAX` and preserves the [90 s idle timeout, TCP keepalive and timeout defaults](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#299-314) and [`TCP_NODELAY` enabled](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#372). Keepalive starts after 15 s with a 15 s interval and three retries where supported. Linux, Android and Fuchsia get a 30 s TCP user timeout. The builder sets no connect, read or total request deadline.

**Body lifetime.** [`bytes()` consumes the response and collects the body, `chunk()` borrows it, and `json()` also decodes it](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/response.rs.html#269-331). Hold the permit through the body read, including error bodies, then release it before buffered decoding. [`bytes_stream()` moves the body into the stream](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/response.rs.html#356-358), so the stream must carry the permit until EOF or drop.

**Cancellation.** Tokio 1.53.3 [queues `acquire_owned()` in FIFO order](https://docs.rs/tokio/1.53.3/src/tokio/sync/semaphore.rs.html#754-765). [Dropping a pending acquisition](https://docs.rs/tokio/1.53.3/src/tokio/sync/batch_semaphore.rs.html#758-781) removes the waiter and returns any permits already assigned. After acquisition, [dropping the permit releases it](https://docs.rs/tokio/1.53.3/src/tokio/sync/semaphore.rs.html#1225-1235), including when a body read is cancelled.

## What counts as one send

A **connector** for this limit is a configured base URL on one node. A role, a connector name, a root field and a frontend can all change without changing that URL. Two links pointing to the same URL draw from the same 64 slots, including while old and new engine states overlap. Distinct paths on one origin draw from independent sets of 64. The key ignores fragments and treats a final slash on the base path the same way as the NDC endpoint builder. Query strings remain distinct. The idle cap applies to each shared HTTP client's pool, so overlapping clients can each have an idle pool.

A [flight](../../0018-request-coalescing-at-the-connector-client.md) represents one in-progress query. Only the leader's send waits for a slot. A **joined request** can drive that same send after the original caller leaves. Dropping the last waiter cancels it. With coalescing off, identical requests each send. A plugin that answers a query before the client runs consumes no slot. Auth, JWKS and plugin HTTP calls use no NDC permits.

The existing admission policy applies while a send waits. The wait contributes to connector time inside `send_request`. A parent releases its slot before decoding buffered rows and starting child joins. A streaming response can outlive the call that opened it, so its body owns the slot.

## Saturation on boat

The offline Rust tests hold stub response bodies open past the headers. With coalescing off, aliases using the typed 0.1 and raw 0.2 query paths filled 64 slots. A fresh client had to wait at the same base URL, while another path on the same listener completed. A raw leader and a typed joined request shared one error response alongside 63 independent sends, even after the leader left.

In the mixed test, 62 open relational streams plus one GraphQL query and one MCP tool call filled all 64 slots. The next relational send stayed pending across a health check, then woke when the GraphQL response finished. One sample from first poll to stub arrival was 2.84 ms, including the deliberately held interval, health check, GraphQL completion and transport. This is a synchronization observation. There is no new queue deadline. Cancelling a waiter or a body read, dropping a stream, reaching EOF and rejecting an oversized response all returned capacity.

Two waves of 65 simultaneous HTTP/1.1 requests to two paths used the shared client directly, bypassing NDC to exercise the pool separately. The original client reused 65 peer ports. The capped client reused 64.

## Unsaturated latency on boat

Release builds of main `09da3c575` and this change ran on the same large sandbox against ndc-postgres and the synthetic Chinook database. The latency harness alternated build order for five paired rounds per profile. To keep this check small, each workload used its one-core c1 and c8 profiles, with one second of warm-up and four seconds of measurement per build and round. The MCP twins workload mixes the GraphQL queries and their corresponding read-only tool calls. The harness checks row equality before measuring.

Client-observed microseconds below are medians across rounds. Each percentage is the median of the within-round branch/main ratios (ten for MCP twins after confirmation, five for each other workload), so it can differ from the ratio of the two displayed medians.

| Workload | Clients | p50 main → branch (µs) | Paired p50 | p99 main → branch (µs) | Paired p99 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chinook | 1 | 1,837 → 1,811 | 96.5% | 2,946 → 3,001 | 94.4% |
| Chinook | 8 | 1,881 → 1,817 | 99.5% | 3,798 → 3,862 | 101.0% |
| Chinook Unique | 1 | 2,700 → 2,644 | 99.8% | 5,096 → 4,532 | 93.0% |
| Chinook Unique | 8 | 3,704 → 3,510 | 96.0% | 6,767 → 6,482 | 99.6% |
| Remote joins | 1 | 3,299 → 3,187 | 100.6% | 5,031 → 5,230 | 104.0% |
| Remote joins | 8 | 4,724 → 4,520 | 95.7% | 9,247 → 8,999 | 93.8% |
| MCP twins | 1 | 1,516 → 1,518 | 102.7% | 2,601 → 2,748 | 101.2% |
| MCP twins | 8 | 1,536 → 1,603 | 101.9% | 3,161 → 3,330 | 104.3% |

Across both builds and all rounds, 772,792 measured requests succeeded with zero errors. All eight profiles passed the harness's 5% paired comparison. The short runs show substantial variation. These measurements do not establish a speedup or rule out smaller slowdowns.

**MCP confirmation.** In the first five rounds the paired c1 p50 and p99 ratios were 109.1% and 107.4%, and c8 p99 was 106.2%. Following the [nightly comparison rule](../../../../xtask/src/main.rs), the table includes five more rounds for this workload and judges all ten. Across those rounds the c8 p99 ratio ranged from 91.4% to 115.6%. The initial signal did not persist above the threshold. No samples were discarded. The release builds preceded test cleanup, elision of a Rust lifetime and a review fix for base URLs with queries or fragments. The measured connector URLs have neither. The final revision was checked with targeted tests and Clippy.

The MCP half of each pair below ran interleaved with GraphQL. Values are median client p50 / p99 in µs across the ten rounds. The comparison above judges each workload profile as a whole. Individual calls varied more, particularly at c8.

| Tool call | c1 main | c1 branch | c8 main | c8 branch |
| --- | ---: | ---: | ---: | ---: |
| Album by ID | 1,286 / 2,146 | 1,286 / 2,167 | 1,409 / 2,692 | 1,484 / 2,842 |
| Albums with artist | 1,781 / 2,965 | 1,777 / 2,988 | 1,953 / 3,428 | 2,046 / 3,627 |
| 50 tracks | 1,471 / 2,244 | 1,483 / 2,398 | 1,453 / 2,769 | 1,512 / 2,986 |
| Tracks by album | 1,444 / 2,275 | 1,432 / 2,289 | 1,492 / 2,795 | 1,575 / 2,954 |

## Memory and the session targets

The registry keeps a weak reference per live base URL. Only sends and tasks waiting to send keep the connector alive. The last one removes the entry, checking its identity under the lock so an overlapping replacement survives. The lock covers lookup or retirement only. Waiting uses Tokio's semaphore queue. There is no background task, session key, response storage or per-idle-session allocation.

A temporary Rust probe on boat opened 64 streams on one URL, then opened and dropped one stream on each of 1,000 other paths in turn. The registry went from zero entries to one, alternated between two and one exactly 1,000 times, then fell to zero when the original streams dropped. On that x86-64 test build, `size_of` gave 24 bytes for the connector, 40 for its semaphore, 24 for a map key and weak reference, and 24 per held permit (1,536 bytes for 64). The acquisition future measured 112 bytes. These are type sizes, excluding URL bytes, Arc headers, map nodes, allocator overhead and the enclosing HTTP futures and buffers.

[Spec 02](../../../spec/02-north-star-and-latency-budget.md) proposes 500,000 sessions across the fleet. With a fixed set of connectors, session count alone adds no registry entries. Each outstanding send attempt still needs its own future. Admission bounds requests, and a request can fan out to multiple sends. At 5,000 requests/s per node and one real send per request to one URL, 64 slots allow at most 12.8 ms mean occupancy per send before average demand consumes all slots. Bursts and extra sends can queue earlier. Coalescing reduces that demand.

**Unmeasured** here are H1–H6 including the 500,000-session latency, capacity and memory targets, sustained overload, per-session RSS and kernel memory, all-core profiles and isolated tool throughput. The 3% instruction gate remains in CI. No fleet or full performance run was launched.
