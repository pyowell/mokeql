# As built: NDC connector transport (#232)

Under [ADR 0020](../../0020-session-and-cache-model-for-high-concurrency.md), section 6, “Connector pool sizing”.

## Pinned transport semantics

The [workspace](../../../../Cargo.toml#L164) disables reqwest defaults and enables `http2` and `rustls-tls`. The [lockfile](../../../../Cargo.lock) resolves `engine` and `execute` to reqwest 0.12.28, hyper 1.10.1, hyper-util 0.1.20 and Tokio 1.53.3. Only `rmcp` uses reqwest 0.13.5.

**Protocol selection.** By default [rustls offers `h2` and `http/1.1` over ALPN](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#823-843). [hyper-util selects HTTP/2](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/client.rs.html#523-547) when negotiated or forced. Plain HTTP therefore starts with HTTP/1.1. [`http2_prior_knowledge()`](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#1557-1563) forces HTTP/2 across the client, leaving no HTTP/1.1 fallback.

**Flow control.** [hyper defaults](https://docs.rs/hyper/1.10.1/src/hyper/proto/h2/client.rs.html#48-94) to fixed receive windows of 2 MiB per stream and 5 MiB per connection. [Adaptive mode resets both initial windows](https://docs.rs/hyper/1.10.1/src/hyper/client/conn/http2.rs.html#360-374) and [uses PINGs to estimate the bandwidth-delay product](https://docs.rs/hyper/1.10.1/src/hyper/proto/h2/ping.rs.html#1-21). Separate [HTTP/2 keepalive PINGs](https://docs.rs/hyper/1.10.1/src/hyper/client/conn/http2.rs.html#431-465) default to off. Enabling an interval leaves a 20 s acknowledgement timeout and skips idle connections by default.

**TCP.** [reqwest requests](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#301-305) keepalive after 15 s idle, a 15 s interval and three retries [where supported](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/connect/http.rs.html#102-210). [`TCP_NODELAY` is already on](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#372), [disabling Nagle’s algorithm](https://docs.rs/tokio/1.53.3/src/tokio/net/tcp/stream.rs.html#1158-1179).

**Reuse.** [Client clones share a pool](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#76-95). [The engine](../../../../crates/engine/src/state.rs#L118-L119) sets the [idle cap](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/pool.rs.html#348-405) per [scheme and authority](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/client.rs.html#933-936) to [P = 64](../../../../crates/engine-types/src/lib.rs#L92-L99). It opens no sockets in advance. [Separate permits](../../../../crates/execute/src/ndc/limits.rs) bound in-flight sends per connector base URL. [HTTP/1.1 waits for sender readiness](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/client.rs.html#348-363), so drain the response body when prewarming. [Checkout](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/pool.rs.html#299-335) refreshes a shared HTTP/2 entry’s timestamp and skips closed entries or those [older than](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/pool.rs.html#772-778) the [90 s default](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#301). [reqwest’s pool timer](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#973-976) reads [Tokio time](https://docs.rs/hyper-util/0.1.20/src/hyper_util/rt/tokio.rs.html#299-301).

## Where the time goes

A **send** is one physical NDC request. A [joined request](../../0018-request-coalescing-at-the-connector-client.md) builds and decodes separately but waits for a flight. A **round trip** runs from the start of `send_request` through `read_response_body`, measured here as the sum of those two spans per send. **Database time** is ndc-postgres’s `Database request`, including its driver and database link. Connector work outside that span includes planning and waiting for a database connection.

One Boat large sandbox ran release main `9d4d7e8e5`, the pinned ndc-postgres `122d80f6c` and synthetic Chinook. The engine ran on core 0 and the harness, database and connector on the other cores. For attribution only, start the workload’s Compose services plus Jaeger together, then use `latency-harness bench` with a temporary workload copy omitting `stack.compose`, one profile, a distinct `--otel-service-name` per run, `OTEL_TRACES_SAMPLER=always_on` and a 25 ms export interval. The engine and connector export to the same collector. Each pass issued 20 warm-up and 800 measured requests, plus the twins’ equality checks. The trace sample includes warm-up and equality checks. All 6,400 measured requests succeeded.

Within each trace, follow the parent IDs from `send_request` to the connector’s `request` → `/query` → `Execute query` → `Database request`. Pair the body read by the send’s parent. Require one complete chain and read per send, and one build, `query_post` and decode per send or join. The table uses 6,481 complete roots, excluding 32 incomplete roots returned by Jaeger. Export can also miss the last roots when the harness stops the process.

Mean µs of NDC work per complete root. **Build** measures typed NDC construction. **Other client** is `query_post` less send, read, join wait and decode. It includes JSON serialization, HTTP request construction, flight bookkeeping and scheduling gaps. **Send** subtracts connector time and includes permit wait, HTTP and scheduling through response headers. **Connector** subtracts database time. **Engine + HTTP** is build + other client + send residual + read + decode. Shares use the sum of the seven columns as denominator. Concurrent siblings contribute their separate work. Joined waits are excluded to avoid charging the same work twice. These shares describe NDC work, not wall-clock fractions of end-to-end latency. The final column is a distribution over actual sends, subtracting database time **before** taking percentiles.

| Workload | c | Roots | Sends / joins | Build | Other client | Send | Connector | DB | Read | Decode | DB share | Engine + HTTP | Round trip less DB p50 / p99 µs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| chinook | 1 | 813 | 813 / 0 | 3.7 | 15.1 | 150.6 | 155.2 | 278.0 | 4.6 | 4.8 | 45.4% | 29.2% | 271 / 1,034 |
| chinook | 8 | 820 | 240 / 580 | 2.0 | 54.9 | 197.4 | 74.8 | 127.0 | 1.2 | 4.2 | 27.5% | 56.3% | 575 / 4,596 |
| chinook-unique | 1 | 817 | 817 / 0 | 5.0 | 17.9 | 166.4 | 186.1 | 527.6 | 5.6 | 6.1 | 57.7% | 22.0% | 322 / 792 |
| chinook-unique | 8 | 796 | 796 / 0 | 2.6 | 11.7 | 553.0 | 185.1 | 671.1 | 1.8 | 4.2 | 46.9% | 40.1% | 528 / 3,921 |
| remote_joins | 1 | 816 | 2,448 / 0 | 7.3 | 38.3 | 558.5 | 442.2 | 602.9 | 7.5 | 7.8 | 36.2% | 37.2% | 294 / 917 |
| remote_joins | 8 | 769 | 1,570 / 738 | 5.6 | 127.5 | 1,539.1 | 448.2 | 721.4 | 6.3 | 8.8 | 25.2% | 59.1% | 699 / 5,733 |
| mcp_twins | 1 | 827 | 827 / 0 | 3.4 | 14.4 | 142.5 | 151.0 | 260.9 | 3.2 | 3.6 | 45.1% | 28.9% | 269 / 818 |
| mcp_twins | 8 | 823 | 409 / 414 | 2.1 | 50.6 | 278.8 | 92.1 | 147.6 | 1.0 | 3.1 | 25.7% | 58.3% | 525 / 6,922 |

The four [remote join queries](../../../../crates/latency-harness/workloads/remote_joins.json) make 2, 3, 4 and 3 NDC calls respectively, counting both sends and joins. Three calls per root is the average for an even mix. The 769 complete c8 roots contain 1,570 sends + 738 joins = 2,308 calls (3.001 per root). Filtering to complete traces does not preserve an even mix.

A 240-request pilot overlapped compilation. Chinook c8 p99 less DB reached 20,903 µs, versus 4,596 µs in the isolated pass. The latter’s slowest send took 6,195 µs, of which the connector occupied 1,071 µs. The tail includes time outside the connector. Use the separate unsampled measurements below to judge transport settings.

## Transport experiments

The existing [latency harness](../../0013-latency-harness-is-our-own-rust-load-generator.md) ran two variants back to back in each of 20 rounds, reversing order every round. All comparisons below use the median of within-round candidate/main ratios, which can differ from the ratio of medians. Percentages under 100 favor the candidate.

For the steady-state screen, use `chinook-unique.json` so each query exercises the transport. Use only the one-core profiles, 48 warm-up requests and 256 measured requests per run. Each candidate must first show a gain without loss here to justify testing it on other traffic. The two arms used the same temporary release executable with the builder choice made once at construction. The reference arm used the main settings. All arms retained the idle cap P. The connector answered an HTTP/2 prior-knowledge GET of `/capabilities` with HTTP/2, so cleartext HTTP/2 was tested only in this isolated stack.

| Builder change | c1 p50 / p99 µs, reference → candidate | c1 paired | c8 p50 / p99 µs, reference → candidate | c8 paired |
|---|---|---|---|---|
| HTTP/2 prior knowledge | 859 / 1,652 → 982 / 1,799 | 114.0 / 114.3% | 1,495 / 2,784 → 1,577 / 2,905 | 108.3 / 105.7% |
| HTTP/2 prior knowledge + adaptive window | 815 / 1,560 → 932 / 1,632 | 118.4 / 107.5% | 1,486 / 2,880 → 1,624 / 2,927 | 105.0 / 103.5% |
| TCP keepalive after 30 s | 784 / 1,457 → 796 / 1,426 | 98.8 / 97.7% | 1,433 / 2,525 → 1,390 / 2,635 | 100.4 / 97.9% |
| Pool idle timeout 15 s | 779 / 1,416 → 737 / 1,393 | 96.2 / 98.5% | 1,336 / 2,526 → 1,338 / 2,576 | 98.4 / 100.6% |
| TCP_NODELAY off | 740 / 1,334 → 738 / 1,365 | 99.0 / 102.4% | 1,379 / 2,656 → 1,316 / 2,433 | 94.0 / 91.0% |

All 102,400 measured requests succeeded. Both prior-knowledge HTTP/2 variants were slower on both profiles. TCP_NODELAY off won only 11 of 20 c8 tails and lost the c1 tail. Continuous traffic did not exercise the TCP keepalive or pool idle timers. Both stay at today’s defaults. The 100.4% and 100.6% ratios fall within the 91.4–105.9% range of the later same-binary controls and give no evidence about the first request after idle.

This screen covered only Chinook Unique and had no same-setting control. Its c1 reference p50 ranged from 740 to 859 µs. The later main comparison used a separate build, longer runs (80 warm-up and 500 measured requests) and confirmation rounds. Its c1 reference p50 rose from 840 µs in the first 20 rounds to 1,046 µs across all 40. The change in level appeared even within the main comparison. The runs cannot isolate its cause, so compare settings only within paired rounds.

**Prewarm.** Drain one GET of `/capabilities` on the shared client at startup. The harness sent Chinook’s first `album_by_id` without warm-up, one request per fresh engine. Median first request fell from 2,755 to 2,162 µs (80.2% paired, 19/20 faster). With one sample per run its p50 and p99 coincide. A second, alternating 20-pair Rust probe on the same builds measured process launch to first successful TCP connection and through the last byte of the verified GraphQL row. Median GET cost 614 µs. Readiness rose from 4,882 to 5,609 µs (113.2% paired). Launch through first result rose from 6,696 to 6,888 µs (102.5%, 8/20 faster). Reject the extra startup dependency and request.

The isolated `albums_artist_50` c1 reference returned 820 complete traces with a round trip less DB of **233 / 601 µs**, inside [spec 02](../../../spec/02-north-star-and-latency-budget.md)’s proposed 300 / 1,000 µs budget on this sandbox. The full Chinook mix at c1 measured **271 / 1,034 µs** and Chinook Unique **322 / 792 µs**. The budget applies to the isolated reference query. These diagnostic samples do not establish a speedup.

## Zero-database reference and coverage

[The transport test](../../../../crates/engine/tests/connector_transport.rs) serves a canned one-row NDC response over TCP. A real GraphQL request must return the fixture ID and report build, send, body read and decode through `Server-Timing`. The same four header stages on the first cold Chinook probe above were 17, 1,690, 17 and 7 µs, versus 19, 982, 18 and 13 µs with prewarm. The header alone cannot isolate database time or separate overlapping siblings, hence the trace joins.

On Linux, run `taskset -c 0 cargo test --release -p engine --test connector_transport zero_database_workload -- --nocapture` on Boat. The test feeds its in-process `connector-zero-db` workload to the harness’s existing `load::run`. That function does not apply `engine_cores: "one"`. The original measurement pinned the test executable externally with `taskset`, before the workload definition moved from a JSON file into the test. The query and counts stayed the same. Twenty runs of 32 warm-up and 256 measured requests per profile yielded median client p50 / p99 **62.8 / 161.0 µs at c1** and **376.2 / 725.5 µs at c8**. All 10,240 measured requests succeeded. This small HTTP/1.1 reference includes GraphQL, HTTP and JSON, with zero Postgres calls. Client, engine and stub share one Tokio thread. Repeated c8 requests can join a flight. Do not subtract this different shape or topology from Chinook.

For each protocol the test drains the prewarm response and observes the peer on the next real NDC requests. Advancing Tokio time only between requests checks reuse after 30 s and expiry after another 91 s. HTTP/1.1 uses the engine’s unchanged shared client. HTTP/2 uses a test-only client with prior knowledge. The existing [connector limit tests](../../../../crates/engine/tests/connector_limits.rs) separately exercise held permits through body completion or cancellation, and two waves of 65 simultaneous connections across paths retaining exactly 64.

## Session impact

No candidate was adopted. No operator option, startup traffic, per-session allocation or stored response was added. [The current bounds](213-connector-limits.md) still apply. Each physical send holds one of P = 64 slots per base URL through body read. Each shared client retains at most P idle sockets per origin. Session count alone changes neither bound. At the proposed 5,000 requests/s per node, a mean of one send per request to a single URL consumes all 64 slots at 12.8 ms mean occupancy. Extra sends and bursts can queue sooner. Reuse across users carries no results or session variables from a previous request.

**Unmeasured** are TCP keepalive and pool idle timeout after idle gaps, HTTP/2 negotiated by ALPN, TLS, long-idle network failures, all-core profiles, isolated tool throughput and H1–H6, including 500,000 connected sessions, the 105% latency target at rated load, per-session RSS and overload. No fleet or full performance run. The 3% instruction gate remains in Checks.

## Branch against main

The measured change was a test and this note. After restoring the experimental constructor, the rebuilt release engine and main at `9d4d7e8e5` had identical SHA-256 (`7cce24f4e4662e64` prefix). The separate control explicitly ran the main executable twice. This makes variation visible even where the paired result crosses the harness’s 5% comparison threshold. The raw JSON reports were deleted with the benchmark sandbox and are unavailable. The tables preserve the recorded summaries.

Reproduction on the same sandbox and stack as above, without sampling or concurrent builds. Copy each original workload to a scratch file, omit `stack.compose` with the pinned stack already up, select `one-core-c1` and `one-core-c8`, set `warmup` to 80 requests and `measure` to 500 requests. Keep the workload queries, draws, shuffle and twin checks. Run each copy twice.

```sh
target/release/latency-harness bench --workload "$copy" --repeat 20 \
  --variant main="$base" --variant head="$head" --out "$result"
target/release/latency-harness bench --workload "$copy" --repeat 20 \
  --variant main="$base" --variant control="$base" --out "$control"
```

Where either arm’s paired p50 or p99 moved by more than 5% in either direction, both comparisons ran again for that profile with the control first. This covered c8 for Chinook, remote joins and MCP twins, and c1 for Chinook Unique. The profile selector also picked up Chinook c1 because its filename prefix matched Chinook Unique. Both workloads still ran separately. All original and confirmation rounds count. The client numbers are medians of each run’s p50 / p99 in µs. Paired percentages are candidate / reference within rounds, including the control’s own reference.

| Workload | c | Pairs per arm | Main µs | Branch µs | Branch paired % | Control paired % |
|---|---:|---:|---:|---:|---:|---:|
| chinook | 1 | 40 | 537 / 1,146 | 564 / 1,142 | 99.8 / 99.9 | 98.5 / 97.2 |
| chinook | 8 | 40 | 736 / 1,639 | 781 / 1,665 | 104.0 / 104.7 | 95.0 / 94.0 |
| chinook-unique | 1 | 40 | 1,046 / 2,230 | 1,033 / 2,086 | 97.2 / 97.6 | 105.9 / 97.9 |
| chinook-unique | 8 | 20 | 1,362 / 2,636 | 1,400 / 2,664 | 99.9 / 101.1 | 101.1 / 97.5 |
| remote_joins | 1 | 20 | 963 / 1,708 | 938 / 1,640 | 97.2 / 96.6 | 100.9 / 99.6 |
| remote_joins | 8 | 40 | 1,976 / 3,790 | 1,867 / 3,983 | 101.1 / 100.7 | 99.4 / 92.0 |
| mcp_twins | 1 | 20 | 595 / 1,394 | 630 / 1,412 | 97.5 / 96.9 | 98.1 / 98.3 |
| mcp_twins | 8 | 40 | 841 / 1,898 | 816 / 1,871 | 99.3 / 98.0 | 94.6 / 91.4 |

All 520,000 measured requests succeeded across both arms. The twin checks compared returned rows before measurement. After the first 20 rounds, Chinook c8 was 105.3 / 105.4% paired with a 93.6 / 94.0% control. The confirmation control included one run with p99 25,914 µs. The final ratios show how much even the same binary can move. They establish no speedup. The identical production executable is the stronger evidence that these new tests and measurements add no request-path cost.
