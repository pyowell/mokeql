---
status: proposed
---

# Request coalescing joins identical connector requests in flight, keyed on the request as sent

Request coalescing (singleflight) joins **NDC query requests at the connector client**, not whole GraphQL responses. In short:

- **Layer.** A request whose connector request is byte for byte the same as one already in flight waits for that one's response instead of sending its own. The join is around the connector round trip only: sending the request and reading the response body. Everything before it (auth, plugins, parse, plan, NDC request build, the pre-NDC-request plugin) and everything after it (decoding, the pre-NDC-response plugin, assembling and serializing) still runs once per request.
- **Key.** The request as the connector would receive it: the endpoint URL, every header sent except the trace-identity headers, and the body bytes. To that is added a write epoch that every mutation bumps when it finishes. Keys are exact, not hashes.
- **Edges.** Only `/query` requests are joined. Mutations, procedures, explain and relational requests are never joined. Joined requests share the leader's response, including a connector error. When the leader's client goes away, the followers' wait is not cancelled. The flight is dropped only when no request is waiting for it any more.
- **Mechanism.** A small map of `futures::future::Shared` flights, held by `WeakShared`, in a new MokeQL crate, `crates/coalesce`. No new third-party crate, and no moka loader.
- **Switch.** On by default, as spec 05 says. Whether it obeys `MOKEQL_CACHE=off`, has a switch of its own, or both, is a question for Paul (below). The build does not choose.
- **Upstream diff.** About 8 upstream files, roughly 110 to 150 lines, most of it in `execute/src/ndc/client.rs`.
- **Benchmark.** `chinook.json` main against branch: p50 and p99 down at concurrency 8, and the joined share reported. A new `chinook-unique.json`, in which no two requests are the same, must not get slower beyond the run-to-run spread, and neither may anything at concurrency 1.

This is a technical decision made on ticket [#78](https://github.com/pyowell/mokeql/issues/78) (Dec 7, 2026), and Paul can overrule it. It is built in [#84](https://github.com/pyowell/mokeql/issues/84).

Spec: [05 Caching](../spec/05-caching.md) (tier 2, "Request coalescing (singleflight)", "On by default", "Same key as results", "None: only joins queries already in flight"), [15 Roadmap](../spec/15-roadmap.md) (phase 1). Decisions it builds on: [ADR 0008](0008-caching-is-opt-in-and-guarded.md), [ADR 0015](0015-tier-1-caches.md) (exact keys, and the style of its property test), [ADR 0017](0017-revised-latency-budgets.md), and [As built: the upstream baseline](0005/as-built/9-upstream-baseline.md). The code was read at `fb514e172`. Nothing was built or run.

## Why coalescing, and why at concurrency 8

At concurrency 1, the connector round trip is 60 to 71 % of end-to-end latency. At one core and concurrency 8, it grows to 1.8 to 2.8 ms at p50 (2.0 to 3.0 ms on all cores). With all cores, the engine serves about the same 2,200 to 2,400 req/s as it does on one core. So at concurrency 8 the connector and Postgres set the pace, not the engine ([baseline](0005/as-built/9-upstream-baseline.md#what-the-numbers-say), items 1 and 7). The workload's eight workers send five queries round robin, so the same query is often in flight more than once. Each request that joins a flight takes one query off ndc-postgres and Postgres. That shortens the queue for every request, not only for the ones that join. At concurrency 1 nothing is ever in flight twice, so coalescing can only cost something there: the miss path.

## Where requests are joined

### What a connector request is made of

`fetch_from_data_connector` (`crates/execute/src/ndc.rs` line 81) is the one read path to a connector. GraphQL root fields (`execute/src/execute.rs` line 221), remote joins (`execute/src/execute/remote_joins.rs` line 166), JSON:API, the MCP frontend ([ADR 0006](0006-mcp-frontend-inside-the-engine.md)) and `graphql-ws` subscription polling (`graphql/graphql-ws/src/protocol/subscribe.rs` line 443) all reach a connector through it. It does four things:

1. It runs the pre-NDC-request plugins (lines 91 to 110). These may replace the request or answer it themselves.
2. It builds the headers. These are the connector link's `headers` (resolved from metadata when it loads, `metadata-resolve/src/stages/data_connectors/types.rs` line 242), plus `x-mokeql-connector-name` and an optional `project-id` (`append_request_context_headers`, line 149). The OSS engine passes `None` for `project-id` (`engine/src/routes/graphql.rs` line 114).
3. It calls `client::query_post` (`execute/src/ndc/client.rs` line 316). That serializes the body with `reqwest`'s `.json` and adds the NDC protocol version header (`ndc_models::VERSION_HEADER_NAME`, in `construct_request`, line 616). In `send_request`, it then adds the propagator's trace headers (`execute_request`, line 670), sends the request, reads the body (`read_response_body`) and decodes it (`deserialize_response`).
4. It runs the pre-NDC-response plugins (lines 140 to 148).

**No per-request header reaches a connector except through the body or the trace propagator.** A session variable, a permission filter, a preset, or a header a connector link forwards (`plan/src/query/arguments.rs` lines 508 and 509, `http_headers.forward` into an argument) is in the NDC request body by the time it is serialized. The trace propagator (`utils/tracing-util/src/setup.rs` lines 59 to 68) injects three things:

- the W3C trace context (`traceparent`, `tracestate`),
- Zipkin's B3 headers,
- and `baggage`. With `PropagateBaggage::Disable`, which is what the engine binary sets (`engine/bin/engine/main.rs` line 142), the caller's baggage is not forwarded. The baggage the engine sets itself still goes out, and that can be **session variables mapped to baggage by the auth config** (`extract_session_vars_as_baggage` and its caller, lines 535 and 676 of the authentication crate's `src/lib.rs` under `crates/auth/`). So `baggage` is per user, and it goes in the key.

The connector's response headers are never read; only its status and body are (`execute_request`, `construct_error`).

### Options

| | Whole response (spec 05's result key) | NDC request at the connector client (chosen) |
|---|---|---|
| Key | Built from the inputs: role, every session variable, normalized operation, variable values, the forwarded headers, *and* every header a pre-NDC or pre-response plugin may read (they receive all request headers). Leaving out any input that some stage reads is a leak. | The request as sent. If two requests are the same on the wire, the connector cannot tell them apart. Leaving out an input is impossible, because the inputs have already been turned into bytes. |
| Right by construction | Only as long as every stage that reads an input has been found, and stays found across upstream syncs. Plugins make "every header" the only safe set. | Yes, as long as the connector's answer depends only on what it receives. Trace-identity headers are the one exception, and they are excluded by name (below). |
| Who can join | The same user, with the same session and headers. Different users with the same permissions never join. | Anyone whose permissions produce the same request: every user of a role-based filter, and every request of a role with no filter. Per-user filters join only within that user. |
| What a follower saves | Everything, including about 600 to 1,150 µs of engine overhead. | The connector round trip (1.0 to 3.0 ms at p50) and the load it puts on the connector. Its own engine work still runs. |
| Per-request parts to rebuild for a follower | `Server-Timing`, trace ids, the response headers forwarded from a connector, pre-response plugins. | None: decoding and everything after it run per request. |
| Diff | Inside the routes, beside the result cache's lookup, so in practice it is built with phase 5. | One function in the NDC client. |

**The connector client is chosen** because it is right by construction, it joins across users, and it is a small diff that phase 1 can build. Its gain is the connector round trip, which is the share of latency the baseline found largest, and the queue behind it.

**The later result cache does not build on this key.** Phase 5's result cache keeps spec 05's key, at the response layer, because a stored response is served to later requests and so must be keyed per role and session. Its misses pass through this coalescer like any other request. Its own stampede guard (spec 05, "Stampede on expiry") can reuse the `Flights` type of `crates/coalesce` with its own key. That is phase 5's decision, and it is why the type is generic over key and value. **Both layers** together is therefore the long-run shape, but phase 1 builds only the connector layer.

## The key

```rust
// crates/coalesce/src/ndc.rs
pub struct NdcKey {
    epoch: u64,                             // the write epoch when the flight started (below)
    url: Box<str>,                          // the endpoint as sent, e.g. "http://pg:8080/query"
    headers: Box<[(HeaderName, HeaderValue)]>, // in the order sent, trace identity removed
    body: Bytes,                            // the request body, exactly as sent
}
```

- **Body.** `query_post` serializes the request once with `serde_json::to_vec` and sends those bytes with `content-type: application/json`. That is what `.json(req)` does today, so the bytes on the wire do not change and no serialization is added. The same `Bytes` (a reference count, not a copy) is the key's body.
- **Headers.** The headers start as the headers `construct_request` would send: the link's `headers`, the connector name, `project-id` when present, and the NDC version. The headers `tracing_util::get_trace_headers()` returns in the request's context are then added, except the trace-identity names: `traceparent`, `tracestate`, `b3`, `x-b3-traceid`, `x-b3-spanid`, `x-b3-parentspanid`, `x-b3-sampled` and `x-b3-flags`. They are listed in one `const` in `crates/coalesce`. Every other header is in the key, and that includes `baggage` and any header a later upstream sync adds. A header that should not be in the key costs only a miss.
- **URL.** The endpoint after `append_path`. Different connectors, and the v0.1 and v0.2 links of one database, never meet.
- **No hash.** The map hashes the key with std's `RandomState` and compares the full key on a match, as ADR 0015's caches do. A hash collision costs one comparison. Two requests that are equal in meaning but differ in bytes (for example, remote-join variable sets in another order) miss, and never get a wrong answer. The build reports how often requests join, so a source of misses like that shows up in the numbers.
- **Nothing about the incoming request** (role, session, client headers) is in the key on its own. It is all in the body or in `baggage` already. Adding the role as well would only stop joins across roles whose requests are identical, which are correct to join.

### The write epoch: no join across a write MokeQL has finished

Joining makes one thing possible that separate requests cannot do. Suppose a client finishes a mutation through MokeQL and then sends a read. That read could join a flight for the same read that started *before* the mutation committed, and so return data from before its own write. To prevent this, `Flights` holds one `AtomicU64` epoch. Every mutation's fetch increments it when it ends, by any outcome: success, error, or being dropped. A drop guard in the following functions does it:

- `fetch_from_data_connector_mutation` (`execute/src/ndc.rs` line 230),
- the three `fetch_from_data_connector_*_rel` functions (lines 446, 482 and 518).

The epoch read when a flight starts is part of its key. A request that arrives after the mutation finished reads the new epoch, so it cannot join a flight that started under the old one. One global epoch, rather than one per connector, is simpler and only costs joins while writes happen. MCP v1 is read-only anyway ([#39](https://github.com/pyowell/mokeql/issues/39)).

What stays: a follower's answer reflects the database as the connector saw it after the leader's request was sent, which is at most one connector round trip before the follower arrived. A write made *outside* this engine during that window (another replica, the database directly) can be missing from a follower's answer, but it is never older than one round trip. Spec 05's staleness column says "None: only joins queries already in flight", and this paragraph is the exact form of that "None".

## The edges

- **What is joined.** `query_post` (`/query`) only. `mutation_post`, the explain endpoints, `/query/relational` and its stream, and relational insert, update and delete are never joined: their `Configuration` carries no flights. Procedures plan as mutations (ADR 0015), so they are never joined either. Functions plan as queries and are joined; NDC functions are read-only by the NDC spec. `/query/relational` can join later with the same key if a benchmark shows that it pays.
- **Plugins.** The pre-NDC-request plugins run per request, before the key is built. A request they rewrite is keyed on the rewritten request. A request they answer never reaches a flight. The pre-NDC-response plugins run per request on the shared response, each with its own session, as today. Pre-parse, pre-route and pre-response plugins sit outside this layer.
- **Errors.** Every request waiting on a flight gets the flight's outcome. The leader does not retry for its followers, and followers do not retry by themselves. A retry would make every waiter of a failing connector wait twice and send a second burst into the failure. Each waiter gets its error as a typed value. The shared outcome is `Result<Bytes, Arc<client::Error>>`, and each waiter rebuilds its own error from it:
  - `Connector` and `InvalidConnector` (both `Clone`) and `ResponseTooLarge(String)` come back as themselves. So `From<ndc_client::Error> for FieldError` (`execute/src/error.rs` line 232) still forwards the connector's 200, 403, 409 and 422 errors with their details.
  - `Reqwest`, `IOError` and the rest are not `Clone`. They come back as a new variant, `Error::Joined(Arc<Error>)`, whose `Display` is the inner error's. Today these errors all take the same `NDCUnexpected` internal path, so the message a client sees does not change.
- **Cancellation.** A flight is a `Shared` future, so whichever waiter is polled drives it. If the leader's client disconnects, axum drops the leader's handler future, and the followers keep the flight going. The map holds only a `WeakShared`. When the last waiter is dropped, the flight's future is dropped, and that cancels the connector request, as upstream does today for a lone request. No task is spawned.
- **Only flights in flight are joined.** The flight's future removes its own map entry, through a guard, when it finishes or is dropped, before `Shared` hands its output to the waiters. A request that arrives after that point starts a new flight, so nothing is stored for later requests. The guard removes the entry only if it still holds that flight's id, because a new flight under the same key may already be in its place.
- **Response size and decoding.** The flight covers sending the request and reading the body. The size limit (`HttpContext::ndc_response_size_limit`) applies there, once for everyone. Each waiter decodes its own copy of the shared `Bytes`, so `deserialize_response` and everything after it stay per request. This also leaves [ADR 0014](0014-serialize-straight-from-rowset.md)'s raw-leaf decode free to change decoding, because it never sees a decoded value shared between requests.
- **The tier 1 caches.** They do not interact with coalescing. They sit before the NDC request is built, and a cached plan builds the same bytes as an uncached one, so a plan-cache hit and a miss can join the same flight. The key does not depend on ADR 0015's caches, and their switch does not affect it.
- **Spans and `Server-Timing`.** Every joined request opens a span of its own, `join_ndc_flight`, which is an internal span. It covers the wait and carries the attribute `mokeql.leader_trace_id`, so the connector's trace can be found. The leader keeps `send_request` and `read_response_body` as today. `join_ndc_flight` becomes a `Server-Timing` stage after `build_ndc_request` (`utils/tracing-util/src/server_timing.rs`, `STAGES`), and it appears only on requests that joined. A follower's header therefore still accounts for its connector wait. The latency harness counts `join_ndc_flight` as the connector round trip of a joined request (`crates/latency-harness/src/stages.rs`), so the stage figures are not biased toward leaders. The harness also reports the share of sampled requests that joined.

## The leak test: two requests whose connector requests differ never share a flight

The test sits beside ADR 0015's and is offline, in the style of its property test. There are two layers.

**1. `crates/coalesce` unit tests**, against a fake send function that counts calls and is held at a barrier until the test releases it:

- the same key joins: N waiters, one call, N equal outputs;
- a different key never joins, for each field of `NdcKey` in turn;
- the leader is dropped, and the followers still get the output;
- every waiter is dropped, the inner future is dropped (the call is cancelled), and the entry is gone;
- after completion, a request with the same key makes a new call;
- an epoch bump while the flight runs means a later request with the same bytes makes a new call;
- an error is seen by every waiter;
- the guard of a cancelled flight does not remove a newer flight under the same key.

**2. An end-to-end property test**, `crates/engine/tests/coalesce_leak.rs`. It uses the in-process harness of `engine/tests/in_process/mod.rs`, which serves the custom connector over loopback TCP from the test process. The connector is wrapped in a **recording gate**. The gate records every request it receives (URL, headers, body) and holds it until the test releases it, so that the requests of a pair really are in flight together.

1. **Inputs.** The metadata has permissions that read session variables three ways: a predicate (`user_id = x-mokeql-user-id`), an argument preset, and a connector link argument preset that forwards a client header. An auth config maps one session variable to baggage. A corpus of GraphQL requests covers those models with filters, relationships (a remote join among them) and a function.
2. **Pairs.** 2,000 cases from a fixed seed with `rand` (already a workspace dependency). Each case picks two requests from the corpus with sessions that differ in at least one of these: the role, a session variable's value or presence, the forwarded header, or the baggage-mapped variable. A quarter of the cases are identical but for their trace context. A sixth send the same query from two users of a role whose filter ignores the user.
3. **The reference.** Each request is first sent alone with coalescing off. The gate records the request the connector received, which is the request's *wire request*, and the engine's response.
4. **Property.** The two requests are sent together through the gate with coalescing on. Then:
   - **joined ⇒ same wire request.** When the connector got one call for the pair, the two reference wire requests must be equal once the trace-identity headers are removed.
   - **same wire request ⇒ joined.** When the two reference wire requests are equal that way, the connector must get one call, not two. This checks that the test overlaps requests at all.
   - Each response equals that request's reference response, so a joined request is answered as if it had run alone.
5. **The test can catch a leak.** Under `#[cfg(test)]`, the key builder can drop one part: the body, then `baggage`, then each other header, then the URL, then the epoch. The test runs the property against each weakened key and requires it to **fail** (`#[should_panic]` cases, or a wrapper that expects the property's error). That proves the corpus has requests that differ only in that part, so a narrower key could not pass unnoticed. The epoch case runs a mutation between the two requests of a pair.

## Mechanism and crate

**A map of shared futures**, in `crates/coalesce` (MokeQL's own crate, about 200 lines):

```rust
pub struct Flights<K, V> {
    map: Mutex<HashMap<Arc<K>, (u64, WeakShared<BoxFuture<'static, V>>)>>,
    next_id: AtomicU64,
    epoch: AtomicU64,
}
impl<K: Hash + Eq + Send + Sync + 'static, V: Clone + Send + Sync + 'static> Flights<K, V> {
    /// Joins the flight for `key`, or starts one with `start()`. Returns the output and
    /// whether this call led or joined.
    pub async fn run<F>(self: &Arc<Self>, key: K, start: impl FnOnce() -> F) -> (V, Joined)
    where F: Future<Output = V> + Send + 'static;
    pub fn epoch(&self) -> u64;
    pub fn bump_epoch(&self);
}
pub type NdcFlights = Flights<ndc::NdcKey, Result<Bytes, Arc<NdcFlightError>>>;
```

The lock is held only to look up, upgrade and insert. The future runs outside it. The flight's future owns a clone of the `reqwest::Client` (an `Arc`), the request and the body `Bytes`, so it is `'static` without copying the body.

- **futures** `0.3.32`, already in `Cargo.lock` and already a dependency of `execute`. `Shared`, `downgrade`, `WeakShared::upgrade` and `strong_count` were checked in the futures-util 0.3.34 source; 0.3.34 is the newest on crates.io (checked 2026-12-07, released 2026-11-02). The build compiles against the locked 0.3.32 and does not bump it. `Cargo.lock` gains only the new path crate.
- **Rust only**, no new third-party crate.

**Rejected:**

- **moka's async loader (`future::Cache::try_get_with`).** It is a cache, so a finished value stays in it until it is invalidated. Joining only what is in flight would mean invalidating right after the load, which is racy and pointless. It needs moka's `future` feature, which ADR 0015 kept out (`sync` only). Spec 05 marks its behavior under load as unverified. It also hides the cancellation rule: what happens to the waiters when the caller that runs the loader is dropped is moka's choice, not ours.
- **async_singleflight `0.6.2`** (crates.io, 2026-12-07; not read in depth). It would be a dependency for about 200 lines. Its rules for a dropped leader and for errors would need the same tests as our own, and our own key and epoch would still be needed.
- **A spawned task per flight** (`tokio::spawn`, waiters on a `broadcast` or `watch`). This also survives the leader's drop, but it costs a task spawn on every miss. Cancelling when the last waiter leaves would need a waiter count of its own, and the spans would leave the request's OpenTelemetry context unless it is carried over by hand. `Shared` gets all three right without that.

## Switching it off

Spec 05 says coalescing is on by default. The build follows that and builds `NdcFlights` in `build_state`. `HttpContext::ndc_flights` is an `Option`, and `None` turns coalescing off with no other change. The flag or variable that sets it to `None` is user-facing, so it is Paul's to name (below). Until he answers, #84 builds coalescing always on and stops at that point. The benchmark needs no switch, because it compares `main` with the branch.

## Upstream files

New code goes in `crates/coalesce`: `Flights`, `NdcKey` and its builder, the trace-identity list, and the unit tests. Two more new files need no notice because they are new files: `crates/engine/tests/coalesce_leak.rs` and the gate it uses. Each edited upstream file gets its notice ([ADR 0012](0012-patch-list-generated-from-notices-in-files.md)):

| File | Change | Lines (estimate) |
|---|---|---|
| `execute/src/ndc/client.rs` | `Configuration` gets `flights: Option<&'s NdcFlights>`. `query_post` serializes once to `Bytes`, builds the key, and runs `send_request` and `read_response_body` inside `Flights::run` (inside `join_ndc_flight` for a follower). `execute_request` is split into a send-and-read half and a decode half, so the other endpoints call both halves and are unchanged. Adds the `Error::Joined` variant and rebuilds each waiter's error. | 70 to 90 |
| `execute/src/ndc.rs` | `flights: http_context.ndc_flights.as_deref()` in `fetch_from_data_connector`'s `Configuration` and `None` in the other six. The epoch drop guard in the mutation fetch and the three relational-write fetches. | 20 |
| `execute/src/error.rs` | Only if `Error::Joined` needs an arm: the match at line 165 leaves it internal, as the variants it wraps are. | 0 to 3 |
| `engine-types/src/lib.rs`, `engine-types/Cargo.toml` | `HttpContext` gets `pub ndc_flights: Option<Arc<NdcFlights>>`, and the crate depends on `coalesce`. | 4 |
| `execute/Cargo.toml` | Depends on `coalesce`. | 1 |
| `engine/src/state.rs` | `ndc_flights: Some(Arc::new(NdcFlights::default()))` in `build_state` (line 62). | 2 |
| `engine/tests/common.rs` | `Some(..)`, so every engine test, and through it `just test`, runs with coalescing on. No golden file may change. | 1 |
| `engine/benches/execute.rs`, `graphql/graphql-ws/tests/common.rs`, `jsonapi/tests/jsonapi_golden_tests.rs` (two sites) | `ndc_flights: None`: the struct literal needs the field. | 4 |

`utils/tracing-util/src/server_timing.rs`, which is MokeQL's own file from #69, gets the `join_ndc_flight` stage. In `crates/latency-harness` (MokeQL's own), the build adds the stage mapping, the joined share in the report, and the `nonce_variable` described below.

That is about 8 upstream files and 110 to 150 lines. A field with `None` in the test and bench literals, rather than a constructor, keeps each of those edits to one line.

## The benchmark that judges the build

As the baseline did ([ADR 0013](0013-latency-harness-is-our-own-rust-load-generator.md), [ADR 0017](0017-revised-latency-budgets.md#how-each-number-is-set)), everything runs on one boat `large` sandbox: `main` at the merge base in a tree of its own, and the branch. Each run is `cargo xtask bench <workload> --repeat 5 -- --variant main=<main tree>/target/release --variant branch=target/release`, and runs with stages add `--stages branch --stages-one-in 10`. Each figure is the median of the per-round ratios of branch over main, judged against the run-to-run spread. Where an effect is inside the spread, there are 10 rounds instead of 5.

| Workload | Profiles | Expected | Judged by |
|---|---|---|---|
| `chinook.json` | `one-core-c8`, `all-cores-c8` | **p50 and p99 down**, beyond the spread; the joined share above 0; throughput up or level | All five queries together and each query; the joined share from the stage run |
| `chinook.json` | `one-core-c1`, `all-cores-c1` | **No change**: one worker never overlaps, so this is the miss path alone | No rise beyond the spread |
| `chinook-unique.json` (new) | All four | **No change**: no request ever joins, so this is the miss path under load | No rise beyond the spread; joined share 0 |

**`chinook-unique.json`** is chinook's five queries, each with one extra condition that never removes a row: a comparison with a variable `$nonce`, for example `AlbumId _neq $nonce` on `albums_artist_50`. The build picks the operator that the fixture's boolean expressions offer, and checks that the rows equal chinook's. The harness gets one workload field, `nonce_variable`, that sets that variable to a fresh negative integer on every request it sends. So every connector request differs in its body while the rows, and so the work, stay the same as chinook's.

**Instruction counts.** A new `iai_coalesce` bench target joins the gate (`cargo xtask bench-gate`). For the NDC request body of each of the five chinook queries, it measures the miss path: building the key, a failed lookup, the insert, and removing the entry on completion. It also measures the join path: building the key, then a lookup that finds a flight. The miss path must cost at most a quarter of the instructions of `build_ndc_request` for the same query, which the same target measures.

**It stays** only if all of this holds: the two c8 profiles improve, nothing else gets worse, the miss path meets its instruction bound, and the leak test passes. Otherwise it is removed with its upstream diff, as ADR 0015 does with a cache that does not pay.

## Considered options

- **Join whole responses, keyed as spec 05's result key.** Rejected for phase 1 (see Options): it is right only if every input is found, it joins only identical sessions, and its natural home is phase 5's result path.
- **Join at both layers now.** The response layer adds its key's risk for followers that are already joined below it. It can come with the result cache.
- **Key on the typed `NdcQueryRequest` instead of its bytes.** `ndc_models` types hold `serde_json::Value`, which is not `Hash`, and an upstream `ndc-models` bump could add a field that a typed key forgets. The bytes are already made for sending.
- **Key on the request's inputs (role, session, headers, query).** This is the response-layer key under another name. It is rejected for the same reason.
- **A blake3 digest of the key.** A collision would hand one user another's rows. The exact bytes cost only a comparison, as ADR 0015 argues.
- **Hash the headers only by name.** Rejected: header *values* (`baggage`, a static auth header that differs per connector link) decide the answer.
- **Followers retry on the leader's transport error.** Rejected (see Errors): it doubles the wait into a failing connector.
- **One write epoch per connector.** More joins while writes happen. It is not worth a map lookup while v1 is read-only. It can be revisited if mutations become common.
- **moka loader, async_singleflight, a spawned task per flight.** Rejected under Mechanism.

## Consequences

- **This departs from spec 05's tier table.** The key is "the connector request as sent, with the write epoch", not "Same key as results". The staleness is "at most one connector round trip for writes outside this engine; none for writes it finished". The spec is Paul's to edit, so this ADR does not change it.
- **CachePolicy's `coalesce: true`** (spec 05's example) named a per-model switch for a response-layer join. A connector-level join does not belong to one model. A request may read several models, and it is joined before any model's policy is looked at. What the field means now is in the questions below.
- **ADR 0008 and CONTEXT.md.** Coalescing stores nothing, so it is not result caching, and ADR 0008's opt-in rule does not apply to it. CONTEXT.md has no entry for request coalescing or for a flight. #84 adds them, along with "joined request" (a request that waited on another's flight).
- `Server-Timing` gains one stage token, `join_ndc_flight`. It is technical, as the other tokens are, and Paul can overrule its name.
- A follower's trace has no connector span of its own. `mokeql.leader_trace_id` points to the leader's trace.
- #84 can be built from this ADR alone, except the switch. It stops there until Paul answers.

## Questions for Paul

1. **Which switch turns coalescing off?**
   - (a) The result cache's kill switch `MOKEQL_CACHE=off`, which spec 05 says bypasses everything.
   - (b) A switch of its own, and if so, under what name.
   - (c) Both.
   Coalescing stores nothing, but it is the one on-by-default feature that hands one request's connector answer to another. That is why it needs a switch at all.
2. **What should CachePolicy's `coalesce` field mean now?**
   - (a) A per-model opt-out: requests whose NDC request reads that model's collection are never joined. That is buildable, because the collection is in the request.
   - (b) The phase 5 result cache's own stampede guard for that model.
   - (c) Remove the field.

## Notes as built

- [As built: request coalescing at the connector client (#84)](0018/as-built/84-request-coalescing.md)
