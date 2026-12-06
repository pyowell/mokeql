# As built: the latency-harness crate

Under [ADR 0012: the end-to-end latency harness is a small Rust load generator in the workspace, not oha](../../0012-latency-harness-is-our-own-rust-load-generator.md). Ticket [#5](https://github.com/pyowell/mokeql/issues/5). What it measures, the command and the first numbers are in [As built: the client-side end-to-end latency harness](../../0005/as-built/5-client-side-latency-harness.md).

`crates/latency-harness`, a library and a binary, built on the workspace's `reqwest`, `tokio`, `serde_json`, `clap` and `chrono`; `Cargo.lock` gains only the crate itself.

| Module | What it holds |
| --- | --- |
| `stats` | Nearest-rank percentiles in hundred-thousandths (integer maths), the latency summary, the spread between runs; offline unit tests |
| `load` | The closed-loop client: warm-up, measured phase by time or by count, per-request samples, the response check |
| `workload` | The JSON workload file: requests, phases, profiles, the optional stack; unknown fields refused; a test that every checked-in workload reads and its files exist |
| `metadata` | Composing the engine's metadata from several OpenDD files (subgraphs concatenated, as the engine's tests do) |
| `stack` | `docker compose` services, release-build processes and the engine, each pinned with `taskset`, stopped on drop |
| `bench` | The `bench` flow: stack up, each profile's engine, `--repeat` client runs as pinned child processes, stack down |
| `report` | The JSON report and the commit and machine stamps |

`latency-harness run --workload W [--url U] [--profile P] [--out F]` measures an engine that is already running; `latency-harness bench --workload W --out F [--repeat N]` starts the stack first. `cargo xtask bench [W] [--repeat N]` builds the release binaries and runs `bench` (N = 2 by default).

Limits, each for a later ticket when one needs it:

- Requests are GraphQL (`query`, `variables`, `operationName`). `/mcp` needs a JSON-RPC body and a check of its `error` member; the endpoint field is ready for it, the request type is not.
- Closed loop only; no open-loop (fixed-rate) mode.
- HTTP/1.1 without TLS or compression; a workload can send `accept-encoding`, but compressed bodies then fail the JSON check.
- `bench` assumes Linux, Docker and `taskset`, and cores numbered from 0.
