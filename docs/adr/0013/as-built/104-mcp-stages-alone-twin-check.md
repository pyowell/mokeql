# As built: MCP stages, profiles that run each request alone, and the twin row check

Under [ADR 0013: the end-to-end latency harness is a small Rust load generator in the workspace, not oha](../../0013-latency-harness-is-our-own-rust-load-generator.md). Ticket [#104](https://github.com/pyowell/mokeql/issues/104), the MCP twins workload; its measurements are in [As built: tools/call against its GraphQL twins](../../0017/as-built/104-mcp-twins.md). It closes the first limit of [#103's note](103-per-request-endpoint.md) ("MCP stages wait on the `/mcp` root span and a stage table for it") and adds what the twins needed besides.

No engine change.

## Stages of an MCP request

`stages.rs` now has two tables. A trace whose root is `/graphql` breaks into `STAGES`, as before; one whose root is `/mcp` breaks into `MCP_STAGES`, the spans `crates/mcp` opens for a `tools/call` ([As built: tools/call for the row tools](../../0016/as-built/98-tools-call-rows.md), "Spans"):

| Stage | Spans | Required |
|---|---|---|
| `auth` | `authentication_middleware` | yes |
| `mcp_decode` | `decode` (the whole body read: header and `_meta` checks, the argument decode) | yes |
| `ir_and_plan` | `plan` | yes |
| `ndc_request_build` | `build_ndc_request` | yes |
| `connector_round_trip` | `send_request`, `read_response_body` | yes |
| `decode` | `deserialize_response` (the connector response, as for GraphQL) | yes |
| `remote_joins` | `execute_remote_join_query` | no |
| `write` | `write` | yes |

Then `mcp_layer`, ADR 0017's "MCP layer, its own time": the `mcp` span minus its `plan`, `execute` and `write` children, so it holds `mcp_decode`. A trace without `mcp`, `execute` or a required span is incomplete. `server_total`, `end_to_end`, the engine overheads and `outside_server` follow as for GraphQL. The stage is called `mcp_decode` rather than `decode` because `decode` already names the connector response's stage in both tables.

The OTLP receiver counts `/mcp` roots as well as `/graphql` ones (`ROOT_SPANS`), so a run waits for the traces of MCP requests too.

## Profiles that run each request alone

A profile may carry `"alone": {"warmup": …, "measure": …}`. A run of it sends each request by itself, in workload order: `concurrency` workers send only that request for `alone.warmup`, then for `alone.measure`, measured; then the next request. Each request's `throughput_rps` in the report is its successful requests over its own measured time, and each twin's `throughput_pct` is the MCP request's over the GraphQL request's. Across runs: each request's `throughput_rps` and each twin's `throughput_pct` as a median with range, and `runs_no_lower_throughput`. In a mix every request is sent as often as the others, so a request's own throughput can only be read this way. The run's `elapsed_s` is the sum of the measured times, and a profile without `alone` reports exactly as before (none of these fields).

## The twin row check

Before its warm-up, every run sends each twin's GraphQL request and MCP request once (unsampled, as the first user if the workload has users, with its text if sent by id) and fails unless both return the same value: the one member of the GraphQL reply's `data` against the one member of the MCP reply's `result.structuredContent` (`rows`, `row`, `aggregates` or `groups`). Rows are compared in order, each object by its fields and values (not their order). The run prints what matched (`twin tracks_50: tracks_50 and tracks_50_mcp return the same 50 rows`). A twin whose requests draw values is not checked, since its two sendings draw different ones, and the run says so. An aggregate twin must name its GraphQL fields as the tool names its own (aliases), since values are compared by name.

| Module | What changed |
|---|---|
| `workload` | `Profile.alone` (`Alone`), checked like `measure`; a test that `mcp_twins.json` holds chinook's queries on chinook's stack |
| `load` | `run` takes `alone`; `phase` can send one request only; `check_twins`, `send_once`, `returned`, `same_rows`; `Recorded.alone_elapsed`, `Recorded::empty` and `absorb` |
| `report` | `RequestReport.throughput_rps`, `TwinRatio.throughput_pct`, `RequestAcrossRuns.throughput_rps`, `TwinAcrossRuns.throughput_pct`, `runs_with_throughput` and `runs_no_lower_throughput` |
| `stages` | `MCP_ROOT_SPAN`, `ROOT_SPANS`, `MCP_STAGES`, `MCP_LAYER`; `TraceStages.table` and `.mcp_layer` |
| `otlp` | `/mcp` roots counted |
| `main` | the throughput ratios in the summary |

## Tests

Offline, in the crate (106 tests, all passing on boat): an MCP trace breaks into the MCP stages with the layer's own time, in report order; an MCP trace without `mcp`, `execute`, `write` or `decode` is incomplete, and a GraphQL trace has no layer time; twins return the same rows whatever their roots are called (rows, a `get_*` object, `null`, fields in another order); other values, a missing field, an extra row, another row order and replies without one root value are told apart; an `alone` run against the stub engine gives each request the whole of `alone.measure` and sums the elapsed times; a run with `alone` gives each request its throughput and each twin its ratio, across runs too; a profile with an empty `alone.measure` is refused.

## Limits

- A stage run's `alone` profile traces each request in its own phase, so its stage figures are per request alone, not in a mix.
- In an `alone` profile the twins run one after the other, not interleaved, so drift between them is not cancelled within a run; the across-run median and the count of runs no lower are the figures to read.
