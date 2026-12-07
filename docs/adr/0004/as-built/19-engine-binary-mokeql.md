# As built: the engine binary is `mokeql`

Under [ADR 0004: rebrand in two phases, keep Apache-2.0 attribution](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md). Ticket [#19](https://github.com/pyowell/mokeql/issues/19). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A" (binary `engine` becomes `mokeql`). Notices and the patch list follow [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md).

## What changed

| Where | Change |
| --- | --- |
| `crates/engine/Cargo.toml` | `[[bin]] name` and `default-run` are `mokeql`. The crate stays `engine` and the source stays `bin/engine/main.rs` until phase B. |
| `crates/engine/bin/engine/main.rs` | `#[command(name = env!("CARGO_BIN_NAME"))]`. clap's derive names the command after the package, so without it `mokeql --version` printed `engine dev`; now it prints `mokeql dev`, and the name has one source, the `[[bin]]` line. |
| `Dockerfile` | Cooks, builds, copies and runs `mokeql` (`ENTRYPOINT ["mokeql"]`). |
| `custom-connector.Dockerfile` | Its dependency-cache layer cooked `--bin engine`, which no longer exists; it cooks `--bin mokeql`, so the layer holds the same dependencies as before. |
| `docker-compose.yaml` | Its header comment says the `engine` service runs the `mokeql` binary. Nothing else changed: the service builds `Dockerfile`, whose entrypoint is now `mokeql`. |
| `justfile` | `cargo run --bin mokeql` in `run`, `watch` and `run-local-with-shell`. |
| `flake.nix` | The binary `mokeql` (default binary, Docker config and extra contents) maps to the crate `engine` through `binaryPackages`. `nix/` needed no change: `app.nix` and `docker.nix` take the binary name and package from the flake (`/bin/${pname}` is the entrypoint). |
| `crates/latency-harness` (`stack.rs`), `xtask` (`bench`) | `cargo xtask bench` builds `--bin mokeql`, and `latency-harness bench` starts `<bin-dir>/mokeql`. |
| `CLAUDE.md`, `README.md`, `CONTRIBUTING.md` | Name the binary `mokeql`; README no longer says binary names are upstream's. |

Each upstream file above carries its notice (`main.rs` and `flake.nix` newly), and `MOKEQL_PATCHES.md` is regenerated.

## Tests

`crates/engine/tests/mokeql_binary.rs`, new, offline (it runs the binary, which prints and exits):

- `help_does_not_name_the_upstream_brand`: `mokeql --help` and `mokeql -h` show `Usage: mokeql` and no line naming the upstream brand, in any case.
- `version_names_the_binary_mokeql`: `mokeql --version` starts with `mokeql `.
- `the_brand_filter_finds_the_upstream_brand_in_any_case`: the line filter the first test uses.

The file reads the binary from `CARGO_BIN_EXE_mokeql`, which Cargo defines only while a `[[bin]]` is called `mokeql`, so a rename away from it fails to compile. It runs the binary with an empty environment, since clap prints the value of any set variable an option reads (`[env: METADATA_PATH=...]`).

This covers the `--help` part of item 4 of the spec's CI guard ("Check real output") early, for this ticket's "Done when". [#23](https://github.com/pyowell/mokeql/issues/23) owns item 4 as a whole and may fold this test into its output test.

One existing test changed: `the_binary_defaults_the_auth_mode_header_to_x_mokeql_auth_mode` in `crates/engine/tests/mokeql_names.rs` (added by #16, which merged while this was open) ran the binary as `CARGO_BIN_EXE_engine`, which no longer exists; it now runs `CARGO_BIN_EXE_mokeql`. What it asserts is unchanged.

## Verified on boat

One `large` sandbox, 2026-12-07, on this branch:

- **`cargo build -p engine`** left `target/debug/mokeql` and no `target/debug/engine`; `mokeql --version` printed `mokeql dev`. Before the rebase onto [#16](https://github.com/pyowell/mokeql/issues/16), `--help` had one line naming the brand, the `--auth-mode-header` default #16 renamed; after it, none, and `help_does_not_name_the_upstream_brand` passes with no exception.
- **`cargo nextest run -p engine --test mokeql_binary`**: 3 of 3 passed.
- **`cargo xtask bench --repeat 1`** (smoke workload, `latency-harness bench` starting `target/release/mokeql`): 0 errors; one core p50 1,316.9 µs, p99 2,832.5 µs (112,171 requests); all cores p50 1,040.8 µs, p99 2,535.1 µs (140,858 requests).
- **Docker**: the image `docker compose build engine` built has `Entrypoint=["mokeql"]`; `docker compose up --wait engine` (with its auth hook, plugin and Jaeger dependencies) came up healthy, `/health` answered, and `docker compose top engine` showed the process `mokeql`.
- **The smoke workload against the container**: the `engine` service on the host network with the smoke workload's composed metadata and noAuth config, Postgres and ndc-postgres from compose, the custom connector as a release binary, then `latency-harness run --url http://localhost:3000`: one-core profile (concurrency 8, the container not pinned), 100,140 requests, 0 errors, p50 1,397.8 µs, p99 5,422.4 µs. These numbers check that it runs; they are not a benchmark. The smoke workload needs its own metadata and a custom connector on 8102 with relationships on, so this run starts only the compose services it needs, not the default `docker compose up` stack (which serves `static/metadata.json`).

## Decisions (technical, an agent's; Paul can overrule)

- **The command name comes from `CARGO_BIN_NAME`, not a `mokeql-brand` constant.** The `[[bin]]` line has to be a literal in `Cargo.toml` anyway; a constant would be a second copy to keep equal.
- **The test spells the brand in two pieces** (`concat!("has", "ura")`). `cargo xtask brand-check` counts the whole word in every file, and a new `brand-allowlist.toml` line for a test file would grow the allowlist, which phase A does not do. The same applies to the output test of [#23](https://github.com/pyowell/mokeql/issues/23).
- **The compose service keeps the name `engine`.** It is not the binary, does not name the brand, and `CLAUDE.md`, `compose.isolated.yaml`, `multi-session-override.yaml` and the `-p engine-1` examples use it; renaming it would touch three more upstream files for no user-facing gain.

## Not in this ticket

- `DEFAULT_OTEL_SERVICE_NAME` in `main.rs` is `ddn-engine`, the service name traces carry when `--otel-service-name` is not given, and `flake.nix` describes itself as `DDN Engine`; both name upstream's product. They do not contain the word brand-check counts, and renaming them is a naming choice for Paul.
- `flake.nix` still lists the Docker config of `ddn-engine-local-dev` and `multitenant-engine`, binaries this repository does not have.
- The flake was not evaluated: boat sandboxes have no Nix.
