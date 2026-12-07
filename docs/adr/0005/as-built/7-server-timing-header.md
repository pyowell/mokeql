# As built: the Server-Timing header

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket [#7](https://github.com/pyowell/mokeql/issues/7). Spec: [02 North-star metric and latency budget](../../../spec/02-north-star-and-latency-budget.md), "Measure at the client"; [05 Caching](../../../spec/05-caching.md), "Headers".

## What a response carries

Every HTTP response of `/graphql` and of JSON:API (`/v1/rest`, `/v1/jsonapi`) carries one `Server-Timing` header: each stage that ran, in pipeline order, then `total`. Two queries of the smoke workload, `custom_movies` and `remote_join`, sent with `curl` to the release engine on the benchmark sandbox while the harness was loading it at concurrency 8 (so slower than on an idle engine; `authentication_middleware` is under a microsecond with no authentication):

```text
server-timing: authentication_middleware;dur=0.000, parse;dur=0.001, normalize;dur=0.004, generate_ir;dur=0.002, plan;dur=0.011, build_ndc_request;dur=0.001, send_request;dur=0.591, read_response_body;dur=0.010, deserialize_response;dur=0.002, process_response;dur=0.004, assemble_response;dur=0.000, serialize_response;dur=0.003, total;dur=0.680
server-timing: authentication_middleware;dur=0.000, parse;dur=0.002, normalize;dur=0.007, generate_ir;dur=0.003, plan;dur=0.022, build_ndc_request;dur=0.005, send_request;dur=1.459, read_response_body;dur=0.008, deserialize_response;dur=0.009, process_response;dur=0.015, assemble_response;dur=0.000, serialize_response;dur=0.005, total;dur=1.636
```

The second has a remote join (movies and actors from the custom connector, each actor's favourite author from Postgres), so its connector stages cover both round trips.

- **Names** are the span names of the stages, from the list `STAGES` in `crates/utils/tracing-util/src/server_timing.rs`: `authentication_middleware`, `create_query_ir` (JSON:API's parse and IR), `parse`, `normalize`, `generate_ir`, `plan`, `build_ndc_request`, `send_request`, `read_response_body`, `deserialize_response`, `process_response`, `assemble_response`, `serialize_response`. They are static strings. None of them is nested inside another of the list, so in a sequential request they never overlap.
- **`total`** runs from the root middleware to the moment the header is written. It is not named after the root span because `/graphql` and `/v1/rest` are not tokens, which a metric name must be.
- **Durations** are milliseconds with three decimals, rounded down to the microsecond, so the stages written never add up to more than the `total` written.
- **Left out**: the body write (`write_response`), which comes after the header; a stage that did not run (an auth rejection reports `authentication_middleware` and `total` only); the WebSocket upgrade on `GET /graphql` (its connection would otherwise hold the recorder for its lifetime); `/v1/explain`, `/health`, the plugin routes, and CORS preflight replies, which the CORS layer answers before the root middleware runs. `/mcp` gets it when it exists, by running its handler inside the same `with_server_timing`.

## How the durations come from the spans

`tracing_util::with_server_timing` wraps the rest of the request in the root middleware (`graphql_request_tracing_middleware`, `jsonapi_request_tracing_middleware`). It puts a `ServerTiming` recorder into the request's OpenTelemetry context, which every span of the request inherits. `Tracer::in_span` and `Tracer::in_span_async`, which open every stage span, look up the span's name in `STAGES` (a `match` on the string) and, for a stage, find the recorder in the span's context and time the span's closure into it. The timer starts after the span starts and stops before it ends, so a stage's duration is never longer than its span. It does not depend on sampling: an unsampled span, or no tracer at all, is timed the same way.

A stage's duration is the wall-clock time during which at least one of its spans was open. A span nested in one of its own stage (a mutation's `generate_ir` is opened inside another `generate_ir`) or running at the same time as another of its stage (two root fields' `send_request`) is not counted twice, so no stage is longer than `total`. The sum over stages can exceed `total` only when different stages run at the same time, as root fields or remote joins can; none of the tests does.

Cost per request: one `Arc`, one context with the recorder, an uncontended `Mutex` lock and an `Instant::now()` at each end of each stage span (13 for the reference query), and one `String` for the header, which `HeaderValue` takes without copying. Spans of requests without a recorder pay the `match` on their name and, for a stage, one context lookup.

## The tests

`crates/engine/tests/server_timing.rs`, in `cargo xtask pr` (no Docker services). Like the stage-span test it serves the custom connector's `/query` from the test process and the engine's own routes over TCP, on the metadata of the engine test that joins the custom connector, with every span sampled and collected in memory. The helpers both tests use (connector, engine, metadata, span collector) moved from `stage_spans.rs` into `crates/engine/tests/in_process/mod.rs`. Five requests:

| Test | Request | Header asserted |
|---|---|---|
| a successful query | `MovieMany { title rating Actors { name } }`, status 200 | exactly the 12 stages of the reference query, then `total` |
| a query that fails validation | `query { NoSuchField }`, status 200 with `errors` | `authentication_middleware`, `parse`, `normalize`, `serialize_response`; no `send_request` |
| a request rejected by auth | the same query, against an auth webhook (served by the test) that answers 401; status 401 | exactly `authentication_middleware`, `total` |
| a request that is not JSON | `{ not json` with `content-type: application/json`; status 4xx | exactly `authentication_middleware`, `total` |
| a JSON:API request | `GET /v1/rest/default/Movies`, status 200 | `authentication_middleware`, `create_query_ir`, `build_ndc_request`, `send_request`, `read_response_body`, `deserialize_response`, `process_response` |

Each test checks that the response has exactly one `Server-Timing` header, that it parses by the grammar of W3C Server Timing (metrics are tokens, parameters `token "=" (token / quoted-string)`, RFC 9110 lists and OWS) with exactly one decimal `dur` per metric, and then that: the stages come in pipeline order, each once; each names a span of the request and is no longer than that stage's spans together; `total` comes last; the stages add up to no more than `total`; and `total` is no longer than the request's root span (`/graphql` or `/v1/rest`). A sixth test checks the parser itself, accepting a quoted `desc` with a comma and rejecting nine malformed values. The two clock comparisons allow 2 µs, as the header uses the monotonic clock and spans the system clock.

`tracing-util` has 7 unit tests of its own in `server_timing.rs`, with no tracer installed: stage names map to their place and nothing else does; a stage span is timed and other spans are not; stages come in pipeline order and add up to at most `total`; a nested span of a stage is not counted twice; overlapping spans of a stage count their wall time once; a request without a recorder records nothing; durations are written in milliseconds rounded down.

Red on main: main sends no `Server-Timing`, so each engine test fails at its first check ("one Server-Timing header expected, got []").

## What the header costs

### The header path alone

A throwaway release-mode loop (not committed) ran one request's worth of spans, the 13 stage spans and 4 others, with no tracer installed, 200,000 times without a recorder and 200,000 times inside `with_server_timing`, which also builds the header. Three rounds on the benchmark sandbox: **1.86, 1.90 and 1.98 µs added per request** (1.27 to 1.30 µs without). That is about 0.2 % of the smoke workload's p50 of about 1 ms, and about 1 % of the proposed engine-overhead budget (200 µs p50). Most of it is two `Instant::now()` calls, two lock operations and one `Arc` clone per stage span; replacing the lock with atomics, or reading the span's own timestamps when it is sampled, could shrink it if a later budget needs the room.

The instruction-count gate (`cargo xtask bench-gate`, in Checks) covers only part of this: `iai_execute` times parse, normalize, IR and plan directly, without the route middleware, so it sees the name `match` and context lookup each span now does, not the recorder or the header.

### End to end

The smoke workload of the latency harness, with `OTEL_TRACES_SAMPLER=always_off` for the engine as in the [stage-span note](6-stage-spans.md), on one hand-made `large` boat sandbox (8 cores, Linux x86_64), Dec 7, 2026 (UTC). Base is main at `726c7b8`; head is this branch before the review fixes (making `ServerTiming` crate-private, moving its lock methods, the CORS exposed header, and test changes, none of which touches the request path). Both were release builds in separate trees of equal path length. `latency-harness bench --repeat 2` ran alternately, base, head, base, head, base, head, so each side has 6 runs per profile, each 5 s of warm-up and 20 s measured at concurrency 8. Every run had **0 errors**. Medians and ranges of the 6 runs' p50 and p99, in µs:

| Profile | Side | Requests | p50 median (range) | p99 median (range) | Spread of p50 / p99 |
|---|---|---|---|---|---|
| one core | base | 737,573 | 1,298.6 (887.1 to 1,426.7) | 3,400.8 (2,399.1 to 5,541.6) | 60.8 % / 131.0 % |
| one core | head | 881,723 | 986.7 (834.3 to 1,110.3) | 2,543.0 (2,160.3 to 2,792.4) | 33.1 % / 29.3 % |
| all cores | base | 780,434 | 1,279.2 (813.6 to 1,436.7) | 3,581.7 (1,988.5 to 5,068.7) | 76.6 % / 154.9 % |
| all cores | head | 835,688 | 1,086.6 (890.3 to 1,101.1) | 2,699.5 (2,268.9 to 2,939.0) | 23.7 % / 29.5 % |

Spread is (largest − smallest) / smallest over a side's 6 runs. This sandbox was far noisier than the one in the stage-span note (spread 10 to 14 % there): base's rounds 1 and 2 ran at p50 1.26 to 1.44 ms and its round 3 at 0.81 to 0.93 ms, on the same binary. Head's medians come out 24 % (one core) and 15 % (all cores) below base's, which the header cannot cause; it is the machine. Every head run's p50 and p99 lies inside base's range except one core's fastest head run (p50 834.3 µs and p99 2,160.3 µs, against base's fastest 887.1 and 2,399.1 µs), which is faster, not slower. So there is no change beyond the run-to-run spread, as the ticket asks, but on this machine that spread could hide a few percent either way. The isolated 1.9 µs above is the better estimate of the cost.


## Open for Paul

- The name `total` for the whole request. Spec 05's example uses `engine;dur=` for what looks like the same thing, but CONTEXT.md defines engine overhead as end-to-end minus connector time, which `total` is not. Renaming is one constant.
- The header is on every response, unconditionally, as spec 02 says. It tells any client how long auth and each stage took; if that should be switchable (by role, or off by default in production), that is a product decision.
- With `--enable-cors`, the CORS layer now lists `Server-Timing` among its exposed headers, so a cross-origin `fetch` can read it. The Resource Timing API (`PerformanceResourceTiming.serverTiming`) also needs `Timing-Allow-Origin`, which the engine does not send; whether to send it, and for which origins, is open.
