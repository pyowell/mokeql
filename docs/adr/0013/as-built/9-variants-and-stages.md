# As built: variants and stages in the latency harness

Under [ADR 0013: the end-to-end latency harness is a small Rust load generator in the workspace, not oha](../../0013-latency-harness-is-our-own-rust-load-generator.md). Ticket [#9](https://github.com/pyowell/mokeql/issues/9). The measurement it was built for, and its numbers, are in [As built: the upstream baseline on the benchmark workload, end to end and per stage](../../0005/as-built/9-upstream-baseline.md).

Two additions to `crates/latency-harness`: `bench` measures several engine builds side by side, and a run can break each request's latency into the stages of the budget table from the engine's own spans.

| Module | What changed |
| --- | --- |
| `stages` (new) | The stage table (each stage names the spans of [As built: stage spans](../../0005/as-built/6-stage-spans.md) it sums), the breakdown of one trace into stages (incomplete when the `/graphql` root or a required span is missing), the per-request summary with engine overhead and its share, and the W3C `traceparent` value; offline unit tests |
| `otlp` (new) | An OTLP/gRPC trace receiver on `tonic`: keeps the spans whose trace id carries this run's 64-bit prefix, counts the rest as dropped, waits until the expected roots arrived or a quiet or maximum time passed; a test exports through a real gRPC client |
| `load` | `Sampling`: 1 in N sendings of each request (counted per request) carries a `traceparent` with the sampled flag and a trace id that holds the run prefix, the request index and the sending number; only the measured phase is sampled |
| `report` | A profile's `variant` and `across_runs` (each figure's median across runs, its min, max and spread, per query and per stage); a run's `stages` |
| `stats` | `median` |
| `bench` | `--variant NAME=DIR` (repeatable): one engine per run, the variants' order rotating each round, so each round measures every variant in the same minute; `--stages NAME` and `--stages-one-in N` mark the variant whose client samples and receives spans. Run files are named after profile, variant and run |
| `stack`, `workload` | Every engine `bench` starts gets `--otlp-endpoint http://127.0.0.1:4317`, and is `mokeql` in its directory or, failing that, `engine` (a build from before the rename of #73, such as the upstream base); a workload's engine takes `env` (here the sampler and batch exporter settings) |

`latency-harness run --stages-one-in N [--otlp-listen ADDR]` measures stages against an engine that is already running and exports there with `OTEL_TRACES_SAMPLER=parentbased_always_off`. `cargo xtask bench <workload> -- <args>` passes the arguments after `--` to `latency-harness bench`.

Why the engine samples on the client's say-so: the engine traces only the requests that arrive with a sampled `traceparent`, so the other requests in the same run pay for no span recording or export, and each trace is matched to the latency the client saw for that request by the trace id the client chose.

Dependencies: `tonic` 0.14 (features `server` and `codegen` only, which keeps `axum` out) and `opentelemetry-proto` 0.31 (`gen-tonic`, `trace`), the versions the engine's OTLP exporter already brings. `Cargo.lock` gains no crate, only dependency edges. They are declared in this crate's `Cargo.toml` rather than as workspace dependencies, so the upstream root `Cargo.toml` stays unedited.

Limits, each for a later ticket when one needs it:

- The receiver listens on the OTLP default port, so one stages run per machine at a time.
- Sampled requests are slower than unsampled ones (0 to 15 % at concurrency 1 on the baseline workload): stage figures describe traced requests, and the end-to-end figures come from a variant without sampling.
- Remote joins count as one optional stage; there is no per-join breakdown.
