//! MokeQL's client-side end-to-end latency harness.
//!
//! The north star is client-observed end-to-end latency (ADR 0005): wall
//! clock from the first request byte sent to the last response byte
//! received. This crate measures it from the client:
//!
//! - `latency-harness run` sends a [workload](workload::Workload) to a
//!   running engine at a fixed concurrency, after a warm-up, and writes a
//!   JSON [report](report::Report): p50, p95, p99, p99.9, mean, throughput,
//!   error count, the settings, and the engine and upstream commits.
//! - `latency-harness bench` also starts what it measures (containers,
//!   connectors and the engine, from the workload's `stack`), runs each
//!   profile (engine on one pinned core, or on all cores) `--repeat` times,
//!   and records how far the repeated runs are apart. With `--variant`, it
//!   runs several engine builds side by side, alternating.
//! - `bench --agent-sessions` replays seeded, read-only MCP sessions
//!   ([`agent_sessions`]). It measures client latency and miss costs and
//!   estimates savings from within-session repeats at fixed TTLs.
//!   On demand, add `--probe replay --clients 8` to run whole sessions
//!   on ordered lists (session index modulo clients), pooling individual
//!   client samples without the serial cost model. Use 1 or 8 clients
//!   (default 8). After each pair of opposite orders, probe runs rotate
//!   the first variant left. Each arm starts a fresh one-core engine.
//!
//!   For example, on Boat with the release binaries built:
//!   ```sh
//!   target/release/latency-harness bench --agent-sessions --clients 8 \
//!     --workload crates/latency-harness/workloads/replay/mcp_agent_sessions.json \
//!     --probe mcp-hit --out target/hit.json
//!   ```
//!   Use `mcp-plain`, `mcp-hit`, `mcp-miss` or their `graphql-` equivalents
//!   for Invoice. Only hit and miss append the test fixture policy to the
//!   composed metadata in the run's log directory. After 16 warm-ups,
//!   1,600 sends reuse the keys or force distinct misses via
//!   `x-mokeql-sample`. Check the counters against that schedule and
//!   reject errors or role labels. A probe workload without `stack.compose`
//!   expects the same pinned database and connector already running.
//! - With stages (`--stages-one-in`), the client traces one request in N
//!   and breaks it into the stages of the latency budget from the
//!   engine's own spans, which it receives over OTLP ([`stages`], [`otlp`]).
//! - A request is GraphQL (`query`) or MCP (a JSON-RPC `body`), and may name
//!   its own `endpoint`, so a tool call and its GraphQL `twin` share one
//!   workload and its rounds; the report gives each pair's MCP p50 and p99
//!   as a share of the GraphQL twin's, run by run and across runs.
//! - A workload with users or drawn variables gives each sending a user (and
//!   that user's JWT) and variable values drawn from fixed sets in an order
//!   fixed by its seed ([`draw`]); `latency-harness hit-rates` replays the
//!   draws to tell how often a cache keyed on them would hit.
//! - `run --open-loop` (or `bench --open-loop`) runs a workload's
//!   `open_loop` instead ([`open_loop`]): many [generated
//!   sessions](sessions), each with its own JWT and its own connection,
//!   offering load in steps on a fixed schedule, each request timed from
//!   its scheduled start; `503`s counted as shed, and the engine's memory
//!   per session read from `/proc` ([`memory`]). The closed loop stays the
//!   default for every workload.
//!
//! - `latency-harness fleet` is spec 02's high-concurrency load test
//!   ([`fleet`]): it starts the stack, then runs rounds of a single-user
//!   pass and loaded open-loop runs back to back on engines pinned to cores
//!   of their own (one node, then two behind a per-request round robin),
//!   and judges targets H1 to H6 on the median of the per-round ratios to
//!   the same round's 10 % step, the single-user pass kept as a reference.
//!   `cargo xtask perf-full` runs it.
//! - `latency-harness compare` judges a `bench` report of two variants, a
//!   reference build and a candidate measured side by side, round by round:
//!   the nightly's regression verdict ([`compare`]).
//!
//! `cargo xtask bench` builds the release binaries and runs `bench` on the
//! smoke workload; on boat: `.github/boat/run cargo xtask bench`.

pub mod agent_sessions;
pub mod bench;
pub mod cache_stats;
pub mod compare;
pub mod draw;
pub mod fleet;
pub mod load;
pub mod memory;
pub mod metadata;
pub mod open_loop;
pub mod otlp;
pub mod overload_table;
pub mod report;
pub mod sessions;
pub mod stack;
pub mod stages;
pub mod stats;
#[cfg(test)]
mod stub;
pub mod time_wait;
pub mod workload;

/// The harness and its version, as written into every report.
pub const HARNESS: &str = concat!("latency-harness ", env!("CARGO_PKG_VERSION"));

/// Now, as RFC 3339 in UTC.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Progress, on stderr.
#[allow(
    clippy::print_stderr,
    reason = "a command-line tool reports progress on stderr"
)]
pub fn say(message: &str) {
    eprintln!("latency-harness: {message}");
}
