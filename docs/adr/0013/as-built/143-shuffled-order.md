# As built: shuffled request order in the latency harness

Under [ADR 0013: the end-to-end latency harness is a small Rust load generator in the workspace, not oha](../../0013-latency-harness-is-our-own-rust-load-generator.md). Ticket [#143](https://github.com/pyowell/mokeql/issues/143); its measurements are in [As built: tools/call against /graphql at one-core-c8, with the twins in shuffled order](../../0017/as-built/143-mcp-twins-order.md).

## The workload's order

A workload may carry `"order"`: `rotation` (the default, as before) or `shuffled`.

- **`rotation`**: each worker sends the requests round robin in workload order, starting at its own (worker `w` starts at request `w mod n`). Every request always follows the same one.
- **`shuffled`**: each worker sends every request once per cycle, in an order drawn for that worker and cycle (Fisher–Yates over `draw::mix` of the workload's `seed`, the run, the worker and the cycle). A request follows every other request about equally often, and every request is still sent equally often. The last request of one cycle may be the first of the next, so a request sometimes follows itself. The order is the same from one run of a build to the next.

Why: under `rotation`, a request pays for some of what the request before it on its worker leaves behind. For twins listed GraphQL first, the MCP twin always followed its GraphQL twin. Swapping the pairs moved the within-round ratios by 1 to 2 points at `one-core-c8`, more than the gap #104 had found. `mcp_twins.json` now uses `shuffled`; `chinook.json` and the other workloads keep `rotation`, so their reports stay comparable with earlier ones.

A profile with `alone` is unchanged: each worker sends only the one request.

| Module | What changed |
|---|---|
| `workload` | `Workload.order` (`Order`: `Rotation`, `Shuffled`); the twins test checks that `mcp_twins.json` is shuffled |
| `load` | `Sequence` (a worker's next request: `only`, or the workload's order) and `deck` (one cycle's permutation), used by `phase` |
| `stages` | `MCP_STAGES`' `write` stage also counts `write_response`, which the `/mcp` root now holds as `/graphql`'s does (the engine change of #143), so `write` matches GraphQL's `assemble_and_serialize` |

## Tests

Offline, in the crate (110 tests, all passing on boat). Without `order` a workload is `rotation`, round robin from each worker's own request. A worker given one request sends only that one, in either order. Shuffled, every cycle of 8 is a permutation, fixed by the workload, run and worker, and different for another worker, another run and another cycle. Under rotation request 1 follows request 0 every time; shuffled, about one time in seven. An MCP trace's `write` stage is `write` plus `write_response`, and a trace without `write_response` is incomplete.

In the engine, `mcp_call_spans` checks that a `tools/call`'s root span has a `write_response` child that starts after the `mcp` span ends and ends before the root does.
