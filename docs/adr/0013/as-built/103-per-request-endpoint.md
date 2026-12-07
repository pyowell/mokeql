# As built: per-request endpoints, MCP requests and twins in the latency harness (#103)

Under [ADR 0013: the end-to-end latency harness is a small Rust load generator in the workspace, not oha](../../0013-latency-harness-is-our-own-rust-load-generator.md). Ticket [#103](https://github.com/pyowell/mokeql/issues/103). It is the harness change [ADR 0017](../../0017-revised-latency-budgets.md) names for phase 2 ("this needs a per-request endpoint"): a tool call shares rounds with its GraphQL twin (CONTEXT.md) only if both are requests of one workload. The twins workload itself is [#104](https://github.com/pyowell/mokeql/issues/104).

No engine change.

## The request format

A request is GraphQL or MCP, by its fields:

| Field | GraphQL | MCP |
| --- | --- | --- |
| `endpoint` | optional; the workload's `endpoint` by default | the same, normally `"/mcp"` |
| `query`, `variables`, `operation_name`, `draw` | as before | refused |
| `body` | refused | the JSON-RPC 2.0 request object, sent as it is |
| `headers` | as before | `MCP-Protocol-Version`, equal to `params._meta["io.modelcontextprotocol/protocolVersion"]`; `Mcp-Method`, equal to the body's `method`; for `tools/call` and `resources/read`, `Mcp-Name`, equal to `params.name` or `params.uri` (any case; no header twice) |
| `twin` | optional | optional |

The workload check refuses an MCP body that is not an object, has no `jsonrpc: "2.0"`, no `method`, no `id` (a notification gets `202` and no body, nothing to check) or no `params._meta` with `clientCapabilities`, and headers that disagree with the body. These are the agreements `crates/mcp`'s `handle.rs` answers with `400`; the harness refuses them before it starts, as it does other workload typos. What only the server can judge is left to it, and counts as an error at run time: whether it supports the version, and an `Mcp-Name` in its base64 form (`=?base64?…?=`). Users and their JWTs apply to MCP requests as to GraphQL ones. Each request's URL (the engine's base URL plus its endpoint) and body are built once, before the run.

A tool call paired with `albums_artist_50`, its GraphQL twin, looks like this (the tool name is #104's to pick):

```json
{
  "name": "albums_artist_50_mcp",
  "endpoint": "/mcp",
  "twin": "albums_artist_50",
  "body": {
    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
    "params": {
      "name": "query_albums",
      "arguments": {"limit": 50},
      "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
      }
    }
  },
  "headers": {
    "MCP-Protocol-Version": "2026-07-28",
    "Mcp-Method": "tools/call",
    "Mcp-Name": "query_albums"
  }
}
```

The GraphQL request gets `"twin": "albums_artist_50"` too.

## Error counting, per kind

Both kinds count any status other than 2xx and any body that is not JSON. Then:

- **GraphQL:** a non-empty `errors` array, as before.
- **MCP:** a JSON-RPC `error` member, a reply with no `result`, or a result with `isError: true` (a `tools/call` whose tool failed, which MCP sends with status 200). An `errors` field inside an MCP result is not read.

Unit tests in `load.rs` cover each case on replies of `crates/mcp`'s shape: `tools/list` and `tools/call` results, a `-32602` error with status 200, `isError: true`, a reply without `result`, `202` with no body, `400` and `404`, and an SSE frame.

## Twins in the report

- Each request's entry in `per_request` names its `endpoint` (resolved), its `kind` (`graphql` or `mcp`) and its `twin`.
- Exactly two requests share a twin name, a tool call (or any MCP request) and its GraphQL twin; the workload check refuses anything else.
- Each run gets `twins`: per twin, the MCP request's p50 and p99 as a percentage of the GraphQL request's in that run (`p50_pct`, `p99_pct`; under 100 means MCP is faster). Both come from the same run, so the ratio is free of the drift between rounds. With `bench --variant`, each variant's run of a round is its own run.
- `across_runs.twins`: the median of the per-run ratios with their range and spread (ADR 0017 takes the median of per-round ratios), how many runs had a ratio (`runs`: both requests succeeded at least once), and in how many of those MCP was no slower, at most 100 % (`runs_no_slower_p50`, `runs_no_slower_p99`), for ADR 0017's "no slower, per query, paired within rounds".
- The summary on stderr prints each run's ratios and, for `bench`, the medians.

A workload without twins writes neither `twins` nor `twin`. Its report differs from before only in the `endpoint` and `kind` of each request.

| Module | What changed |
| --- | --- |
| `workload` | `Request` gains `endpoint`, `body` and `twin`; `query` becomes optional; `Kind`; `Twin`; `Workload::endpoint_of` and `Workload::twins`; the checks above |
| `load` | A URL and kind per prepared request; `load::run` takes the engine's base URL; `response_error` takes the kind |
| `report` | `RequestReport.endpoint`, `.kind`, `.twin`; `RunReport.twins` (`TwinRatio`); `AcrossRuns.twins` (`TwinAcrossRuns`); `RunReport::new` takes the workload |
| `main` | `run` passes the base URL; twin lines in the summary |

## Same requests, same numbers

To check that existing workloads are unchanged, the chinook workload ran with `main`'s harness (`base`) and this branch's (`head`) against one engine build on one boat `large` sandbox. Only `crates/latency-harness/src` differs between the two harness binaries; the engine, connector and database are the same processes' builds. Three sandboxes, one each:

1. `cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 2` with `base`, then the same with `head` (the branch before review, whose request path is the final one's).
2. The same two binaries interleaved: `base`, `head`, `base`, `head`, each `latency-harness bench --repeat 2` (the final branch).
3. The two `c1` profiles only (the profiles of 1 and 2 that disagreed most), `--repeat 1` per block, in ABBA order: base, head, head, base, three times over, 6 blocks each (the final branch). ABBA cancels a linear drift.

**Same requests, 0 errors.** Every report of all three carries the same five requests (equal as JSON), and each request's `endpoint` is `/graphql` and its `kind` `graphql`. Every run had 0 errors: 32 runs in sandbox 1, 32 in 2, 24 blocks in 3.

**p50 and p99: within the run-to-run spread.** The sandboxes drifted more than any harness difference could explain. In sandbox 2, the latency rose through the session in every profile, so that `base`'s second round ran up to 16 % slower than its first (all-cores-c1 p50: 692 then 802 µs), and each later block looked slower than the one before, whichever harness it ran. In sandbox 3, one block to the next moved by up to 70 % at p50 (all-cores-c1, 892.3 then 526.1 µs). The per-request path differs by one index into the prepared requests (its URL and kind) and one `match` on the kind after the clock stops, which costs nanoseconds.

The ABBA run, median of the 6 blocks of each side (µs):

| Profile | base p50 | head p50 | head ÷ base | base p99 | head p99 | head ÷ base | base's own range between blocks, p50 |
|---|---|---|---|---|---|---|---|
| one-core-c1 | 593.8 | 616.3 | 103.8 % | 1,262.6 | 1,246.4 | 98.7 % | 491.3 to 826.3 (68 %) |
| all-cores-c1 | 699.2 | 653.6 | 93.5 % | 1,386.1 | 1,154.3 | 83.3 % | 559.4 to 1,030.3 (84 %) |

No `head` block is slower than the slowest `base` block, at p50 or p99; three are a little faster than the fastest (one-core-c1: p50 477.7 against 491.3 µs, p99 858.0 against 863.9; all-cores-c1: p50 526.1 against 559.4). Sandboxes 1 and 2 (`--repeat 2`, each profile's two runs):

| Profile | Sandbox 1: base p50 / p99 | head p50 / p99 | Sandbox 2: head round 1 ÷ the mean of base rounds 1 and 2, p50 / p99 |
|---|---|---|---|
| one-core-c1 | 421.8–540.3 / 725.9–1,833.9 | 470.6–526.6 / 888.0–1,018.8 | 97.2 % / 93.7 % |
| one-core-c8 | 1,065.4–1,097.7 / 2,060.2–2,126.1 | 1,097.3–1,100.3 / 2,220.1–2,355.2 | 100.9 % / 100.4 % |
| all-cores-c1 | 589.8–626.6 / 1,150.6–1,296.5 | 710.7–721.1 / 1,453.0–1,520.5 | 112.8 % / 113.2 % |
| all-cores-c8 | 1,292.7–1,366.9 / 2,486.0–2,857.2 | 1,261.5–1,301.4 / 2,444.5–2,532.9 | 100.7 % / 98.0 % |

all-cores-c1 was slower under `head` in sandboxes 1 and 2. That is why sandbox 3 ran it in ABBA order, where `head` came out at 93.5 % at p50: the earlier gap was drift between back-to-back blocks, not the harness. The sandboxes' own noise is the limit of this check: on them, a harness change smaller than about 10 % at p50 could not be seen by any of these designs.

## Limits

- A stages run (`--stages-one-in`) of an MCP request finds no `/graphql` root span, so its traces count as incomplete. MCP stages wait on the `/mcp` root span and a stage table for it (ADR 0017's "MCP layer, its own time" row).
- Replies are read as JSON only; an SSE (`text/event-stream`) reply counts as an error. `crates/mcp` answers with `application/json`.
- A JSON-RPC batch (an array) is refused; MCP 2026-07-28 has none.
