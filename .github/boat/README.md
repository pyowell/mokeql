# Builds, tests and CI on boat

Heavy work for MokeQL runs on throwaway [boat](https://docs.boat.dev/llms.txt) sandboxes and on boat's GitHub Actions runners, not on a developer's machine: a local worktree holds source code only, no `target/`, no Docker. Security rules: [`SECURITY-BOAT.md`](SECURITY-BOAT.md).

| File | What it does |
| --- | --- |
| `run` | Runs one command on a new sandbox (`large` unless `BOAT_TYPE` says otherwise), on a copy of this worktree as it is, committed or not, with `CI=true` and, for reports that record them (the latency harness), the worktree's commit, whether it has changes, the newest upstream commit and the sandbox type (`MOKEQL_GIT_COMMIT`, `MOKEQL_GIT_DIRTY`, `MOKEQL_UPSTREAM_COMMIT`, `MOKEQL_UPSTREAM_ORIGIN_REV_ID`, `MOKEQL_BOAT_TYPE`), since the sandbox gets the files without their history. It deletes the sandbox afterwards and exits with the command's status. Before starting, it refuses a worktree holding anything secret-looking, and waits while fewer than `BOAT_MIN_STARTS` sandbox starts remain (default set in the script), giving up after `BOAT_STARTS_WAIT`. On the sandbox it waits for a snapshot restore, checks for `BOAT_MIN_FREE_GB` free disk, and runs `setup` unless `BOAT_SETUP=0`. It uses `--no-env` and `--no-snapshots`, with `BOAT_TTL` as a backstop. The script header lists every setting. |
| `setup` | Makes a fresh Ubuntu sandbox or runner able to build: `protobuf-compiler`, `libssl-dev`, `pkg-config`, the toolchain of `rust-toolchain.toml` (1.94.1), cargo-nextest 0.9.151 and just 1.59.0. `--audit` adds cargo-audit 0.23.0; `--audit-only` installs that alone. `--bench` adds valgrind and the prebuilt iai-callgrind-runner 0.16.1 (SHA-256 checked) for the instruction-count gate. It skips whatever is already installed. |
| `starts-left` | Prints the sandbox starts left (`boat limits --json`). `--min N --wait S` waits for at least N, then gives up (exit 8). It needs a boat login, so it runs on a developer's machine, not in CI. |
| `wait-for-restore` | Waits until boat has restored the disk of a machine started from a snapshot, so nothing heavy runs before that. On a fresh machine it does nothing. |

### What `run`'s exit status means

| Exit | Meaning |
| --- | --- |
| the command's | The command ran and ended: boat's `exit` frame brought its exit code (0 when it passed). A boat error frame before it does not change that. |
| 2 | Usage, a bad setting, or `jq` missing. |
| 3 | The worktree holds a file that looks secret or real; nothing was sent. |
| 4 | **Infrastructure, not a product failure:** boat started no sandbox. `run` prints what `boat new` printed (boat's reason) and deletes any sandbox it names. Retry in a few minutes. |
| 6 | The sandbox has less than `BOAT_MIN_FREE_GB` free on `/home/user`; the command did not run. |
| 8 | Too few sandbox starts left after `BOAT_STARTS_WAIT` (`starts-left`). |
| 75 | **Infrastructure, not a product failure:** boat failed after the sandbox started: `boat push` failed, or instead of the command's exit code boat sent an `error` frame (`box_direct_failed`, `box_unresponsive`, ...) or an `exit` frame without one (status `lost`). Rerun on the same commit; record it on its `flaky:` issue. A command that itself exits 75 keeps 75, without the message. |
| 130 | Interrupted. |

After every run, `run` deletes the sandbox and checks with `boat list` that it is gone, three tries at most. When it is still listed, or the list cannot be read (during a boat outage), it prints two lines starting `!!!` with the command to delete it by hand; the exit status stays the command's.

## The one command

`cargo xtask pr` (`xtask/src/main.rs`) is what to run before pushing, and what the Checks and Main workflows run:

```sh
.github/boat/run cargo xtask pr
```

It runs:

0. `cargo xtask patches --check`, in seconds: `MOKEQL_PATCHES.md` is current, and every upstream file that differs from upstream carries the MokeQL notice. A sandbox gets no git history, so there it checks the notices and the list only; CI, with the whole history, runs all of it. Then `cargo xtask brand-check`, in about a second: no file has the upstream brand name more often than `brand-allowlist.toml` allows (`xtask/src/brand.rs`).
1. `cargo fmt --all -- --check`
2. `cargo check --workspace --all-targets --locked`
3. `cargo clippy --workspace --all-targets --locked`. Warnings are printed and do not fail the run, as in the GitHub-hosted CI this replaces; making them fail is a separate ticket.
4. The offline tests: `cargo nextest run --workspace`, then `cargo test --doc --workspace`.

Left out: the tests that need the Docker services of `just start-docker-test-deps` (`docker-compose.yaml`; `.github/boat/run just test` runs every test with them). They are listed as nextest filtersets in `NEEDS_SERVICES` in `xtask/src/main.rs`:

- the engine's integration-test binaries `execution`, `explain`, `plugins` and `relationship`, which call connectors and plugins over HTTP
- seven `graphql-ws` tests whose `connection_init` goes to the auth webhook at `127.0.0.1:3060`
- `jsonapi`'s `test_get_succeeding_requests`, which calls the Postgres connector at `localhost:8080`

The last eight were found by running the whole workspace on a sandbox with no services: they, and nothing else, failed with "connection refused".

`cargo xtask offline [nextest args]` runs only the tests.

The Checks job adds diff-scoped steps: actionlint when a pull request changes `.github/workflows/` or `.github/actionlint.yaml`, and `cargo-audit` when it changes `Cargo.lock`, both a few seconds long; and, after `cargo xtask pr`, the instruction-count gate `cargo xtask bench-gate` when it changes anything that can move an instruction count (`crates/`, `xtask/`, the Cargo files, the toolchain, the gate itself). The gate builds and runs every `iai_*` bench target on the merge base and on the head and fails on a regression over 3% (`xtask/src/main.rs`). The audit fails only on a vulnerability that the pull request's `Cargo.lock` has and the base's has not; the nightly audits the whole lockfile.

## CI

Each workflow run uses at most one boat job. GitHub hosts `Changes` in Checks, `Gate` in Main, and `plan` and `report` in Nightly bench. These jobs spend no sandbox starts.

| Workflow | When | Runner | What |
| --- | --- | --- | --- |
| `checks.yml` (Checks) | each push to a pull request, with `cancel-in-progress` | `boat-large` | actionlint and cargo-audit when their files change, then `cargo xtask pr`, then the instruction-count gate when Rust code changes. A pull request that changes only Markdown, `docs/` or `rfcs/` skips this job (a skipped job counts as passed) and runs `Checks (docs only)` on `boat-small`: `cargo xtask patches --check` and `brand-check`. |
| `main.yml` (Main) | each push to `main`, with `cancel-in-progress` | `boat-large` | `cargo xtask pr`. Skipped when only Markdown, `docs/` or `rfcs/` changed, or when the commit is the squash merge of a pull request whose Checks passed on the commit this one follows. |
| `nightly.yml` (Nightly) | 09:43 UTC, and by hand | `boat-small` | `cargo-audit audit` (new RustSec advisories). On failure it opens one issue, or comments on the one already open. |
| `perf-full.yml` (Perf, on demand) | a pull request labelled `perf-full` (when the label is put on, and each push while it stays on), a manual dispatch on any ref, and a pushed release tag `v*`; `cancel-in-progress` per pull request or ref | `boat-large` | `cargo xtask perf-full`, the expensive measurements (the latency harness, `cargo xtask bench`, then spec 02's high-concurrency load test, `cargo xtask load-test`, about 4 hours), and uploads their reports from `target/perf-full/` with the load test's per-run reports as an artifact. A pull request without the label gets a run whose job is skipped before it reaches a runner, so it spends no start ([spec 14](../../docs/spec/14-benchmarking-plan.md), "Expensive checks run on demand"). |
| `bench-nightly.yml` (Nightly bench) | 04:17 UTC, and by hand | `boat-large` for the bench; its `plan` and `report` jobs on GitHub's `ubuntu-24.04` | `cargo xtask bench-nightly`: main's head against the last good commit, side by side on the chinook workload; a p50 or p99 regression over 5 % opens (or comments on) one issue, and a run that could not measure opens another. No start on a night without new commits. As built: `docs/adr/0005/as-built/12-nightly-bench.md`. |

Permissions are `contents: read`; only the nightly job and the nightly bench's `report` job add `issues: write` (the nightly bench's `plan` and `report` also read earlier runs' artifacts, `actions: read`). No workflow uses a secret.

**Public repository.** The Checks and Perf jobs run only when the pull request's head is a branch of this repository (`github.event.pull_request.head.repo.full_name == github.repository`). Main, Nightly, Nightly bench and Perf run only when `github.repository == 'pyowell/mokeql'`. Nightly bench also requires main. No workflow uses `pull_request_target`.

## Starts

The account's sandbox starts are limited (see `boat limits`), and every sandbox `run` starts and every CI job spends one. So:

- each workflow run has at most one boat job, and small checks are steps in it
- every workflow sets `cancel-in-progress`
- `run` waits while fewer than `BOAT_MIN_STARTS` remain, rather than spend the last starts CI needs

## Run time

Measured with `.github/boat/run cargo xtask pr` on a fresh `large` sandbox, with no snapshot and no cache: 270 s from start to deletion.

| Step | Time |
| --- | --- |
| `setup` (toolchain and nextest) | well under a minute |
| `cargo fmt` | 0 s |
| `cargo check` | 1m20s |
| `cargo clippy` | 23 s, no warnings |
| `cargo nextest run`, including its build | 1m57s, 264 tests |

That run found the eight service-dependent tests listed above and stopped there, so the doctests and the final test filter have not yet run. At about five minutes a run, a snapshot is not worth it yet.

## A snapshot later

There is no snapshot yet: each run installs the toolchain and builds the whole workspace from nothing. When that gets slow, save one:

1. On a `large` sandbox with a checkout of `origin/main` (through `run`, with a long enough `BOAT_TTL`), run `.github/boat/setup`, then `cargo xtask pr` for a warm `target/`, then `rm -rf target/debug/incremental`. Build in `/home/user/work`, where `run` copies the worktree: its rsync leaves `target/` alone, so the warm build is reused.
2. Run `boat snapshot <id> <repo>-base-v1`, then delete the sandbox.
3. Use the snapshot:
   - locally: `BOAT_SNAPSHOT=<repo>-base-v1 .github/boat/run cargo xtask pr`
   - in CI: set the repository variable `BOAT_SNAPSHOT`, and the workflows' `runs-on` becomes `boat-large/from=<snapshot>`. A CI runner checks out somewhere else, so the workflows also need a step that links `target` to the snapshot's build.
4. Never replace a snapshot that sandboxes start from. Make one under a new name, switch to it, and remove the old one when nothing uses it. Make a new one when `rust-toolchain.toml` or `Cargo.lock` changes.
