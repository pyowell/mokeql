---
status: accepted
---

# The north star is client-observed end-to-end latency; measure first, and every change shows numbers

MokeQL's success is judged on speed, measured as the client sees it: wall-clock time from sending the first request byte to receiving the last response byte, at p50, p95 and p99 (p99.9 tracked), sliced by endpoint, operation, role and cache hit or miss. It includes network, TLS, auth, every engine stage, connector and database time, serialization and transfer; it excludes an agent's own thinking time, tracked separately as tool-description tokens. Because a server-side number can look good while clients wait, the first work is measurement: a client-side harness, the missing server spans, a `Server-Timing` header on every response, and a baseline of stock upstream v3 GraphQL on the same machine, metadata and connector. The per-stage budgets and system targets in the spec are proposals until revised against that baseline. From then on every change that claims a speedup lands with a measured p50 and p99 drop, and features that add request-path cost need a benchmark showing they fit the budget. Engine overhead (end-to-end minus connector and database time) is the part MokeQL owns outright.

The benchmark workload is Postgres with a small sample schema (Paul, Dec 5, 2026, [#37](https://github.com/pyowell/mokeql/issues/37)), run on boat like every build and test.

Decided Nov 9, 2026 (spec v0.3). Spec: [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md), [14 Benchmarking plan](../spec/14-benchmarking-plan.md), [15 Roadmap](../spec/15-roadmap.md).

## Notes as built

- [As built: the instruction-count gate on pull requests](0005/as-built/11-instruction-count-gate.md)
- [As built: the client-side end-to-end latency harness](0005/as-built/5-client-side-latency-harness.md)
- [As built: a generator of synthetic supergraphs (#8)](0005/as-built/8-synthetic-supergraph-generator.md)
- [As built: the stage spans of the latency budget](0005/as-built/6-stage-spans.md)
- [As built: a light permission shape for the synthetic supergraphs (#62)](0005/as-built/62-light-permission-shape.md)
- [As built: the upstream baseline on the benchmark workload, end to end and per stage (#9)](0005/as-built/9-upstream-baseline.md)
- [As built: the Server-Timing header](0005/as-built/7-server-timing-header.md)
- [As built: the variables workload, with drawn variable values and two JWT roles (#79)](0005/as-built/79-variables-workload.md)
- [As built: sibling remote joins run concurrently, measured on a new remote-join workload (#80)](0005/as-built/80-parallel-sibling-remote-joins.md)
- [As built: the expensive performance work runs on demand (#131)](0005/as-built/131-perf-full-on-demand.md)
- [As built: binary size, peak memory and build time, measured and ranked (#132)](0005/as-built/132-size-memory-and-build-cuts.md)
- [As built: `.github/boat/run` reports boat's own failures as infrastructure (#121, #71)](0005/as-built/121-boat-run-reports-infrastructure-failures.md)
- [As built: the nightly end-to-end benchmark on main and its regression issue (#12)](0005/as-built/12-nightly-bench.md)
- [As built: the v3 destination check (#194)](0005/as-built/194-destination-check.md)
- [As built: reliable Callgrind symbol loading in the instruction-count gate (#246)](0005/as-built/246-callgrind-symbols.md)
