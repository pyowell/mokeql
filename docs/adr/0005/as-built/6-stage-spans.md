# As built: the stage spans of the latency budget

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket [#6](https://github.com/pyowell/mokeql/issues/6). Spec: [02 North-star metric and latency budget](../../../spec/02-north-star-and-latency-budget.md), "Latency budget per stage"; [13 Observability](../../../spec/13-observability.md).

## Stage to span

Every stage of the budget table up to "Assemble and serialize" now has a span of its own on `/graphql`. New spans are in bold; their names, display names and attributes are static strings.

| Stage | Span(s), under the root `/graphql` |
|---|---|
| Auth (JWT) | `authentication_middleware` |
| Parse | `parse` (upstream already had it) |
| Normalize and validate | **`normalize`** (upstream's `validate`, renamed after its stage) |
| IR and plan | `generate_ir`, `plan` |
| NDC request build | **`build_ndc_request`**, around `make_ndc_query_request` and `make_ndc_mutation_request`, so remote joins, explain and subscriptions get it too |
| Connector round trip | `send_request` (until the response head) and **`read_response_body`** (the body off the connection, decompressed), both under `query_post` |
| Decode connector response | `deserialize_response`, which now decodes bytes already read and nothing else |
| Remote joins | `execute_remote_join_query` (upstream; not in the reference query, see below) |
| Assemble and serialize | `process_response` per root field (upstream), **`assemble_response`** (the root fields into one GraphQL response, in `GraphQLResponse::from_result`), **`serialize_response`** (the response to JSON bytes) and **`write_response`** (the body handed to the server) |

### The root span

`/graphql` opens in `graphql_request_tracing_middleware`, as upstream's did, and now stays open until the server has written the body. The middleware wraps the response body so that the body holds the root span and a `write_response` child (`tracing_util::SpanGuard`). The server drops the body after its last frame, or when the client goes away, and both spans end then, `write_response` first. The wrapper is `BodyExt::map_frame`, so `Content-Length` and the size hint are kept. Two limits on "from the first request byte read to the last response byte written": the span starts once hyper has parsed the request head, before any of the body is read; and it ends when the last frame is in hyper's write buffer, which can be just before the socket flush. The WebSocket upgrade route shares the middleware, so its 101 response gets a `write_response` span too.

### Nothing formatted for unsampled spans

`tracing-util` set `internal.visibility` and the error attributes on every span, sampled or not: `format!("internal.{key}")` and `visibility.to_string()` allocated each time. `set_attribute_on_span` and `set_span_attributes` now return early on a span that is not recording, which drops those attributes anyway; this applies to every span, upstream's included. `SpanVisibility::as_str` replaces the `to_string()`. Upstream spans whose display name is built with `format!` before the span starts still pay for it: `execute_query_field_plan` (`"{alias} field planning"`), `execute_ndc_query` and `execute` with an operation name. They are left as upstream has them.

### A changed error message

Before, without a size limit or with a `Content-Length` under it, a connector response that was not valid JSON failed in reqwest's `json()` as `Error::Reqwest` ("request to connector failed with status code N/A: error decoding response body"). Decoding is now `serde_json::from_slice` in its own span, so the error is `Error::Serde` ("unable to decode JSON response from connector: …"), the message the chunked, size-limited path already gave. No test asserted the old text. The engine binary always sets a size limit (30 MB by default).

## The test

`crates/engine/tests/stage_spans.rs`, in `cargo xtask pr` (no Docker services). It installs a tracer provider whose span processor keeps every ended span in memory, serves the custom connector's `/query` from the test process, and serves `engine::get_base_routes` over TCP on the metadata of the engine test that joins the custom connector, with no authentication (role admin). One request, `query StageSpans { MovieMany { title rating Actors { name } } }`: one model and one relationship on the same connector, the spec's reference shape (the custom connector has 5 movies, not 50 rows). The test asserts that each of the 13 spans in the table above (all but the remote join) appears exactly once, under the expected parent, in the root's trace and inside the root's start and end. A failure prints the whole span tree.

The reference query has no remote join, so `execute_remote_join_query` is not asserted: a query with one would call the connector twice and repeat the connector spans.

Red on main: the same test, with only it and its dev-dependencies copied onto main, failed with `normalize`, `build_ndc_request`, `read_response_body`, `assemble_response`, `serialize_response` and `write_response` missing (upstream's normalize span was `validate`). Green on this branch.

## Jaeger on boat

[`6-stage-spans-trace.json`](6-stage-spans-trace.json) is the trace of the same query, exported from Jaeger's API (`/api/traces`) in the format Jaeger's "JSON File" upload reads. The run used release builds of the engine and custom connector on a `large` boat sandbox, with Jaeger 1.55 from `docker-compose.yaml` and `--otlp-endpoint http://localhost:4317`. It was the third of three requests. Its tree, with start offsets from the root and durations, in µs:

```text
/graphql                                +0     1561
  authentication_middleware             +20      12
  handle_request                        +98    1397
    execute_query                       +100   1388
      parse                             +107     17
      normalize                         +126     68
      generate_ir                       +196     20
      plan                              +218    100
      execute                           +320   1157
        analyze_query_usage             +327     22
        execute_query_field_plan        +356   1108
          build_ndc_request             +378     20
          execute_ndc_query             +401   1008
            fetch_from_data_connector   +404   1002
              query_post                +410    993
                construct_request       +416     19
                send_request            +437    822
                read_response_body      +1265   105
                deserialize_response    +1372    28
          collect_arguments             +1417     1
          process_response              +1424    35
        assemble_response               +1471     4
  serialize_response                    +1497    15
  write_response                        +1538    22
```

One request is no budget measurement. Still, `read_response_body` at 105 µs against `deserialize_response` at 28 µs shows why they were worth separating: the custom connector compresses its responses, and reqwest decompresses while reading.

## No latency change with sampling off

The smoke workload of the latency harness ([#5](https://github.com/pyowell/mokeql/issues/5)), with `OTEL_TRACES_SAMPLER=always_off` set for the engine, on one `large` boat sandbox (8 cores, Linux x86_64), Dec 7, 2026 (UTC). Base is main at `1cd7a2c`; head is this branch before the review fixes (`SpanVisibility::as_str` and a test rename, which do not touch the unsampled path). Both were release builds in separate trees. `latency-harness bench --repeat 2` ran alternately, base, head, base, head, base, head, so each side has 6 runs per profile, each 5 s of warm-up and 20 s measured at concurrency 8. Every run had **0 errors**. Medians and ranges of the 6 runs' p50 and p99, in µs:

| Profile | Side | Requests | p50 median (range) | p99 median (range) | Spread of p50 / p99 |
|---|---|---|---|---|---|
| one core | base | 363,490 | 2,396.0 (2,278.1 to 2,513.7) | 5,382.6 (5,019.9 to 5,630.8) | 10.3 % / 12.2 % |
| one core | head | 369,394 | 2,342.5 (2,290.6 to 2,436.2) | 5,246.5 (4,966.9 to 5,419.3) | 6.4 % / 9.1 % |
| all cores | base | 518,425 | 1,691.5 (1,640.2 to 1,865.7) | 3,864.9 (3,691.2 to 4,211.9) | 13.7 % / 14.1 % |
| all cores | head | 508,988 | 1,738.8 (1,679.9 to 1,803.8) | 3,989.3 (3,862.5 to 4,095.2) | 7.4 % / 6.0 % |

Spread is (largest − smallest) / smallest over a side's 6 runs. On one core the head's medians are 2.2 % (p50) and 2.5 % (p99) below base; on all cores they are 2.8 % and 3.2 % above. Every head run falls inside base's range, and base's own spread is 10 to 14 %, so neither direction is a change beyond the run-to-run spread.

This sandbox ran the workload about twice as slow as the one in the [harness note](5-client-side-latency-harness.md) (p50 1,168 µs on one core there), on the same workload and sandbox type. Base and head shared this one machine, alternating, so the comparison holds. The absolute numbers are not a baseline.
