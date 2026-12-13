---
status: accepted
---

# The end-to-end latency harness is a small Rust load generator in the workspace, not oha

The client-side harness that measures end-to-end latency ([ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md)) is `crates/latency-harness`, a load generator of our own built on the workspace's `reqwest` and `tokio`, rather than a driver around the oha CLI. oha times requests the way we want, but a harness around it would still have to do most of the work itself, and would get some of it wrong:

- **GraphQL errors.** The engine answers a failed GraphQL request with status 200 and an `errors` array. oha counts only transport and HTTP failures, so a broken workload would report fast, "successful" requests. The harness checks every response body (after its clock stops) and counts those as errors.
- **A workload is several requests.** oha sends one request shape per run. The harness sends a set of named requests round robin and reports each one's percentiles beside the total, which the spec's slicing by operation needs ([02](../spec/02-north-star-and-latency-budget.md)).
- **Our percentile maths, tested.** p50, p95, p99 and p99.9 are nearest-rank percentiles over every sample, computed in integer arithmetic and covered by offline unit tests; with oha they would come from its code, which we neither test nor pin.
- **Warm-up, repeats, pinning and the stack** (containers, connectors, the engine on one core or all cores) would be scripted around oha anyway, in Rust ([ADR 0002](0002-rust-only.md)).
- **Nothing to install.** The harness builds with the workspace and adds no third-party crate to `Cargo.lock`; oha would be one more binary to fetch and pin on every sandbox and CI runner.

The cost: we own the load generator's correctness and overhead. Its time per request includes the `reqwest` client's own work, the same for MokeQL and for the upstream baseline, so comparisons between them hold; absolute numbers include those few microseconds of client work. It runs a closed loop at fixed concurrency, which does not correct for coordinated omission; that is right for the fixed-concurrency runs the spec asks for, and an open-loop (fixed-rate) mode can be added when a ticket needs one.

This departs from the tool column of [14 Benchmarking plan](../spec/14-benchmarking-plan.md), which names oha for the HTTP layer; the measurement (fixed concurrency, one core and all cores, `/mcp` against `/graphql`) is unchanged. oha stays fine for ad hoc checks, and goose is still the plan for mixed scenarios.

Decided Dec 6, 2026, on [#5](https://github.com/pyowell/mokeql/issues/5), as a technical decision Paul can overrule.

## Notes as built

- [As built: the latency-harness crate](0013/as-built/5-latency-harness-crate.md)
- [As built: variants and stages in the latency harness (#9)](0013/as-built/9-variants-and-stages.md)
- [As built: drawn variables, users and JWTs in the latency harness (#79)](0005/as-built/79-variables-workload.md#harness-changes-for-this-ticket)
- [As built: per-request endpoints, MCP requests and twins in the latency harness (#103)](0013/as-built/103-per-request-endpoint.md)
- [As built: the open loop and generated sessions in the latency harness (#134)](0013/as-built/134-open-loop-and-sessions.md)
- [As built: MCP stages, profiles that run each request alone, and the twin row check (#104)](0013/as-built/104-mcp-stages-alone-twin-check.md)
- [As built: shuffled request order in the latency harness (#143)](0013/as-built/143-shuffled-order.md)
- [As built: stages of MCP list methods, a user per request, and synthetic supergraphs (#105)](0013/as-built/105-list-methods-users-synthetic.md)
- [As built: replaying MCP agent sessions to assess result caching (#235)](0008/as-built/235-cache-justification.md)
