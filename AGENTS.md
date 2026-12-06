# MokeQL

MokeQL is an instant MCP server and GraphQL engine built on the Hasura v3 engine, all Rust, judged on end-to-end latency. The specification is in [`docs/spec/`](docs/spec/README.md); where anything else in this repository disagrees with it, the spec wins. Decisions are in [`docs/adr/`](docs/adr/), the glossary in [`CONTEXT.md`](CONTEXT.md).

How to build, test and run is in [`CLAUDE.md`](CLAUDE.md). Builds, tests and benchmarks run on boat, never on a developer's machine: the boat section of `CLAUDE.md` says how, and the one pre-push command is `.github/boat/run cargo xtask pr`. Run nothing heavy locally (no `cargo build`, `cargo test` or Docker); CI checks pull requests on boat runners. Parts of `CLAUDE.md` still describe upstream's private repository (`crates/cloud/...`, `postgres_promptql`, `ci.docker-compose.yaml`); trust `docs/spec/` over them.

## Standing rules (Paul)

- **Hasura v3 only.** No Hasura v2 code, console or CLI.
- **Rust only.** No Python anywhere: code, tests, tooling, scripts, benchmarks or shipped connectors ([ADR 0002](docs/adr/0002-rust-only.md)).
- **Speed is the measure.** The north star is client-observed end-to-end request-to-response latency. Measurement and benchmarks come first, and every change that claims a speedup shows numbers, p50 and p99 ([ADR 0005](docs/adr/0005-north-star-is-client-observed-end-to-end-latency.md)).
- **Caching is opt-in and guarded**, with leak tests and a kill switch ([ADR 0008](docs/adr/0008-caching-is-opt-in-and-guarded.md)).
- **Only `x-mokeql-*` headers**, session variables and claims; no `X-Hasura-*` compatibility ([ADR 0003](docs/adr/0003-x-mokeql-headers-only.md)).
- **No user-facing Hasura branding.** Keep the Apache-2.0 attribution (`LICENSE`, `NOTICE`). Internal renames wait for phase B while upstream is tracked ([ADR 0004](docs/adr/0004-rebrand-in-two-phases-keeping-apache-attribution.md)).
- **Commits** are authored by Paul Yowell <pyowell@gmail.com>, signed off for the DCO (`git commit -s`), never with any other email address, and carry no co-author or tool attribution trailers.
- **Upstream is read-only.** The `upstream` remote (hasura/graphql-engine) is for fetching syncs only. Never push, open issues or pull requests, label or comment there. Pass `-R pyowell/mokeql` to every `gh` call.
- **One file per ticket.** A ticket's As-built note is a file of its own, never a section of a shared doc ([`docs/agents/domain.md`](docs/agents/domain.md)).

## Agent skills

### Issue tracker

Issues, the wayfinder map and its tickets live as GitHub issues on pyowell/mokeql, driven with the `gh` CLI. See [`docs/agents/issue-tracker.md`](docs/agents/issue-tracker.md).

### Domain docs

Single-context: one `CONTEXT.md` at the repo root, ADRs in `docs/adr/` with As-built notes as their own files, and the spec in `docs/spec/`. See [`docs/agents/domain.md`](docs/agents/domain.md).
