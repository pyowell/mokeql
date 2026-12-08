# As built: the open loop and generated sessions in the latency harness (#134)

Under [ADR 0013: the end-to-end latency harness is a small Rust load generator in the workspace, not oha](../../0013-latency-harness-is-our-own-rust-load-generator.md). Ticket [#134](https://github.com/pyowell/mokeql/issues/134). The full note is [As built: the open loop, generated sessions and the fleet workload in the latency harness (#134)](../../0020/as-built/134-harness-open-loop-and-sessions.md), under ADR 0020, which the work serves.

What changes for ADR 0013's harness:

- **The open loop now exists.** It lifts the limit "Closed loop only; no open-loop (fixed-rate) mode" of [As built: the latency-harness crate](5-latency-harness-crate.md). `run --open-loop` and `bench --open-loop` run a workload's `open_loop` block. Requests start on a fixed schedule and are timed from their scheduled start, in steps of offered load. The closed loop stays the default for every workload, and its report keeps the same fields (`report::…a_closed_loop_report_has_the_same_fields_as_before`).
- **New modules:**
  - `open_loop`: the run, the step schedule and shed counting;
  - `sessions`: sessions generated from the seed, each with its own JWT;
  - `memory`: RSS, sockstat and limits from `/proc`, and spec 02 H3's arithmetic;
  - `stub`: a test-only stub engine.
- **Connections.** The open loop opens its own connections with `hyper::client::conn`, one per session, from a chosen source address, on HTTP/1.1 or HTTP/2 with prior knowledge. The closed loop keeps `reqwest`. This lifts "HTTP/1.1 only" for the open loop alone.
- **`bench`** gains `--open-loop`. It starts the engine on the block's `engine_cores` and passes the engine's pid to the run.
