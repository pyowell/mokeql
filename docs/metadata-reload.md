# Metadata reload

On Unix, the HTTP server accepts `SIGHUP` after it starts listening. Write the complete replacement alongside the file passed to `--metadata-path` (or `METADATA_PATH`), then rename it over that file in the same filesystem. Put `McpConfig` in the same supergraph. Avoid editing a live file in place. One open of the startup path then gives the [metadata loader](../crates/mokeql-metadata/src/lib.rs) one consistent input, even if another rename happens during the read.

```sh
mv metadata.next.json metadata.json
kill -HUP "$pid"
```

Signal each process separately. There is no watcher, management endpoint or MCP reload tool. The stdio transport and non-Unix servers require a restart. Restart to change CLI flags, environment variables, the metadata path itself, the optional introspection file served at `/metadata`, listener or TLS settings, OAuth or authentication providers, or an audit sink. Metadata permissions, validation and authentication flags, plugins and MCP settings belong to the generation.

For a JWT policy change, the worker prepares keys and validates the frozen provider before publication. Unchanged policies share their existing verified-token cache. Old and new policies can overlap during the drain. For a provider with only fixed keys, two flags give at most four live policy variants. Returning to the same policy can reuse its cache only while another request or socket still owns it. With remote signing keys, changing policy always creates a fresh key set and cache to avoid restoring retired keys after rotation. The configured byte cap applies to each live JWT mode instance. Total capacity can exceed one cap while old policies are in use.

Two provider combinations need care. The startup validator can include invalid webhook header values in warnings. Reload treats these as errors when preparing an alternative JWT mode alongside a webhook. Fix invalid headers and restart before that change. For deprecated v1 and v2 providers with JWT, a change to JWT policy can still emit a synchronous deprecation warning from the startup validator. Keep standard error draining or upgrade the provider to v4 before changing policy.

## When a change takes effect

A **generation** is the validated metadata and MCP configuration, compiled schema, catalogs, caches and routes published together. Startup publishes generation 1. One worker builds a replacement while the listener continues serving. [Tokio coalesces pending signals](https://docs.rs/tokio/1.53.3/tokio/signal/unix/struct.Signal.html#method.recv). A burst during a build schedules at most one more read of the path. Only the single receiver publishes, in increasing generation order.

- Check `GET /metrics` for `mokeql_metadata_generation` and `mokeql_metadata_reload_failures_total`. Both reset on process start. A dedicated writer logs the accepted generation and build time in microseconds, or just the failed stage, to standard error. When the diagnostic pipe is closed or its eight-message queue is full, log entries can be lost. The metrics remain available. On read, parse, validation or build failure, the previous generation keeps serving. Correct the file and signal again. An invalid initial configuration still exits nonzero.
- A request is **in flight** once the dispatcher selects its routes, including time waiting for admission. It uses the permissions it started with. If its entitlement lookup has not started when its generation's cache retires, it fails closed with HTTP 403. A lookup already reading the source can finish but cannot populate the new generation. The very next request after publication uses the new permissions on GraphQL, JSON:API, explain and MCP, even on an existing HTTP connection. Each generation starts with empty normalized operation and persisted query caches and a fresh catalog of decoded calls. A read cannot join a connector request from an earlier generation. The node keeps its admission and connection bounds, connector limits and HTTP pool. The opt-in [result cache](learn.md#result-cache) starts empty.
- MCP discovery keeps its existing role-specific freshness rules. Modern clients use `ttlMs` (60,000 by default) and the ETag of the visible result. Different bytes produce a different ETag. Identical results can keep it. No invalidation is pushed. A stale tool name that disappeared is rejected as unknown. Rediscover the tools. A [persisted GraphQL query](adr/0019-persisted-queries-by-hash.md) sent by ID alone misses with `PersistedQueryNotFound` until the client sends the text and hash again.
- An in-flight upgrade and an open WebSocket keep the old schema **and old permissions**. New upgrades use the new generation. By default the server requests a normal close (1000) for retired sockets, including late registrations, 60 seconds after publication. If either generation declares an [entitlement provider](metadata/entitlement-provider.md), every successful reload starts closing all retired sockets immediately, including older generations still draining. This applies even if the declaration is unchanged. A poll that detects retirement first can close with 4403. If the outgoing channel stalls, the server stops subscription pollers and blocks new operations while the close is pending. Reconnect to pick up current permissions. A slow peer can delay delivery of a close frame and release of the underlying transport. For an urgent revocation, terminate the old connections without waiting for the drain. Shutdown asks active and retired sockets to reconnect (1012).

## Ownership and routing

[Build each generation on a blocking worker](spec/10-mcp-frontend.md#design-for-speed) with its schema, catalogs, [fresh caches](spec/05-caching.md#caching-strategy) and routes. In [axum 0.7.9](../Cargo.lock), [`with_state`](https://github.com/tokio-rs/axum/blob/axum-v0.7.9/axum/src/routing/mod.rs#L370-L377) binds state to routes and [`from_fn_with_state`](https://github.com/tokio-rs/axum/blob/axum-v0.7.9/axum/src/middleware/from_fn.rs#L158-L205) captures a copy for middleware. Replacing `EngineState` alone would leave those copies stale. Publish the complete generation in [one atomic swap](https://github.com/vorner/arc-swap/blob/v1.9.5/src/lib.rs#L479-L500).

[Axum distinguishes connection and request services](https://github.com/tokio-rs/axum/blob/axum-v0.7.9/axum/src/routing/mod.rs#L508-L544). [MokeQL’s serving loop](../crates/engine/src/serve.rs#L228-L304) clones the outer router per connection and calls it per request. Share one [`Arc<ArcSwapOption<Generation>>`](https://docs.rs/arc-swap/1.9.5/arc_swap/type.ArcSwapOption.html) across those clones. Only shutdown publishes `None`, so new requests receive HTTP 503 while old sockets close. [Select the generation once per request](https://github.com/vorner/arc-swap/blob/v1.9.5/src/lib.rs#L438-L445) before authentication and plugins, even on keep-alive connections and concurrent HTTP/2 streams. Idle connections then retain no generation.

Use [`load()`](https://github.com/vorner/arc-swap/blob/v1.9.5/src/docs/limitations.rs#L25-L32) to [clone the selected router](https://github.com/tokio-rs/axum/blob/axum-v0.7.9/axum/src/routing/mod.rs#L60-L72) and drop the guard before awaiting dispatch. If the future needs the generation itself, [`load_full()`](https://github.com/vorner/arc-swap/blob/v1.9.5/src/docs/performance.rs#L55-L71) gives it an owned `Arc`. In-flight work keeps its original state alive [until the last owner releases it](https://doc.rust-lang.org/std/sync/struct.Arc.html).

[Connector coalescing](adr/0018-request-coalescing-at-the-connector-client.md) shares the node’s write epoch and counters. A write that completes on a retired generation must still invalidate reads started before it completed. With coalescing enabled, the builder adds a generation prefix to each read URL fragment, choosing a namespace absent from the startup URLs. The [flight key](../crates/execute/src/ndc/client.rs#L427-L434) includes that fragment. The [connector limit](../crates/execute/src/ndc/limits.rs#L19-L36) ignores it, and HTTP omits it from the request target. The connector receives the same path, query and headers.

The dispatcher forwards the original upgrade with its `ConnectInfo` and [`OnUpgrade` extension](https://github.com/tokio-rs/axum/blob/axum-v0.7.9/axum/src/extract/ws.rs#L392-L418). [Axum spawns a separate task](https://github.com/tokio-rs/axum/blob/axum-v0.7.9/axum/src/extract/ws.rs#L301-L340) with [GraphQL’s handshake context](../crates/engine/src/routes/graphql.rs#L118-L141). [Later operations](../crates/graphql/graphql-ws/src/protocol/subscribe.rs#L295-L315) keep that schema and metadata. Tracking the registry weakly allows [late registration](../crates/graphql/graphql-ws/src/websocket/mod.rs#L174-L189) without retaining a retired schema. [Normal connection removal](../crates/graphql/graphql-ws/src/websocket/types.rs#L86-L100) stops subscription pollers.

## Reproducing the measurements

Run the following on demand in an isolated Linux build sandbox on boat. Use release binaries built with the same toolchain and flags. Set `MOKEQL_HEAD_BIN` and `MOKEQL_MAIN_BIN` to the absolute paths of the candidate and main binaries, and `MOKEQL_STOCK_BIN` to the stock v3 binary built at [the pinned upstream revision](../xtask/upstream-base). If omitted, the candidate defaults to Cargo's test build of the server. Set `MOKEQL_BOAT_TYPE` to the sandbox type for the report. Run one scenario at a time without competing builds. The comparison needs Docker Compose and the [Chinook workload’s services](../crates/latency-harness/workloads/mcp_twins.json).

To measure the stock build interval, set `MOKEQL_STOCK_ROOT` to the clean source directory used for the pinned release build and compile the [private Rust timer](../crates/engine/tests/metadata_reload/stock_build.rs) against its libraries. The commands assume one build of each library in the release directory. Run from the candidate repository root.

```sh
export MOKEQL_STOCK_BUILD_BIN="$MOKEQL_STOCK_ROOT/target/release/stock-build-time"
fixture="$PWD/crates/engine/tests/metadata_reload/stock_build.rs"
(
    cd "$MOKEQL_STOCK_ROOT" || exit 1
    deps=target/release/deps
    rustc --edition 2024 -O -C codegen-units=1 "$fixture" -L dependency="$deps" \
        --extern engine="$(echo "$deps"/libengine-*.rlib)" \
        --extern engine_types="$(echo "$deps"/libengine_types-*.rlib)" \
        --extern metadata_resolve="$(echo "$deps"/libmetadata_resolve-*.rlib)" \
        --extern mimalloc="$(echo "$deps"/libmimalloc-*.rlib)" \
        -o "$MOKEQL_STOCK_BUILD_BIN"
)
```

Run the individual scenarios from the same directory.

```sh
cargo test --locked --release -p engine --test metadata_reload mixed_http_reload -- --ignored --nocapture
taskset -c 6-7 cargo test --locked --release -p engine --test metadata_reload reload_under_load_500_models_10_roles -- --ignored --nocapture
cargo test --locked --release -p engine --test metadata_reload websocket_drain -- --ignored --nocapture
taskset -c 1 cargo test --locked --release -p engine --test metadata_reload compare_request_paths -- --ignored --nocapture
```

The mixed scenario keeps one socket open, probes the listener on fresh connections and measures memory after an eviction burst and a long-lived reader. The [500-model, 10-role scenarios](spec/02-north-star-and-latency-budget.md) use the latency harness and the role-filtered first and last actor query. On the eight-CPU benchmark machine, the stock builds, stock server and candidate use CPUs 0–5. The client and test connector use CPUs 6–7. The scenarios check that all three reloads fall inside the measured interval. The test checks each observed interval from sending SIGHUP through the publication message against one second for light permissions and 110% of the median of three cold stock builds for heavy permissions. This includes pending time, log delivery and polling. The build times in the server log start when the signal is consumed. The stock interval covers `resolve_metadata` (including parsing) and `build_state`, as specified in [ADR 0017](adr/0017-revised-latency-budgets.md). The test reports startup to a listening socket separately.

The comparison uses eight logical CPUs with the engine on CPU 0, the client on CPU 1 and the database and connector on CPUs 2–7. It alternates main and candidate for 20 rounds, including the identical main binary twice each round as a control. The latency harness warms up for two seconds and measures eight seconds of shuffled POST requests against the PostgreSQL stack per arm. They include a GraphQL query and its MCP twin, a persisted query, explain and discovery. A Rust client measures JSON:API GET and the WebSocket upgrade through the 101 response separately, with 100 warmups and 1,000 samples of each per arm. Timing excludes TCP setup and JSON decoding. These single-node checks do not measure the 500,000-session fleet targets. The dispatcher stores a shared pointer per outer router and no generation, cache or reload queue per idle HTTP session.
