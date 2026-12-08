# As built: the expensive performance work runs on demand (#131)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket [#131](https://github.com/pyowell/mokeql/issues/131), pull request [#138](https://github.com/pyowell/mokeql/pull/138). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Expensive checks run on demand" (Paul, Dec 7, 2026).

## What runs, and when

One workflow, `.github/workflows/perf-full.yml` ("Perf (on demand)"), with one job on one `boat-large` runner, so one sandbox start per run. Three ways to start it:

| Trigger | When the job runs |
| --- | --- |
| A pull request with the label `perf-full` (`pull_request`, `types: [labeled, synchronize]`) | when the label is put on, and on each push while it stays on. A pull request without the label, or another label put on, gets a workflow run whose job is skipped by its `if` before it reaches a runner: no boat start. |
| `workflow_dispatch`, input `ref` (default `main`) | on the branch, tag or commit given |
| A pushed tag `v*` | on that tag (no release process exists yet; the trigger waits for the first one) |

The job runs one command, `cargo xtask perf-full`, then uploads `target/perf-full/` as the artifact `perf-full-<run id>-<attempt>` (kept 90 days). `cargo xtask perf-full` runs every step of `perf_full_steps` in `xtask/src/main.rs`, even after one fails, and copies each step's report into `target/perf-full/`. Its first and only step is `cargo xtask bench`, the latency harness on its default workload (`crates/latency-harness/workloads/smoke.json`), whose report is `smoke.json`. A later measurement (size and memory profiling, large load tests) joins as a step there, not as a workflow or a job.

Details:

- **Checkout.** A pull request is measured at its own head commit, not GitHub's merge commit, so the report's `engine_commit` is a commit of the branch. The full history is fetched: the report records the newest upstream commit from it. `MOKEQL_BOAT_TYPE=large` is set, as `.github/boat/run` sets it on a sandbox.
- **Cancelling.** The concurrency group is on the job, not the workflow: a run whose job is skipped never cancels a measurement in progress. A new push to a labelled pull request, or a new dispatch of the same ref, cancels the one before (`cancel-in-progress`).
- **What a pull request without the label sees.** GitHub cannot filter `pull_request` events by label, so each push to any pull request still creates a Perf workflow run; its one job is skipped by its `if` and shows as a skipped "Perf (on demand)" check. A skipped job takes no runner and no boat start.
- **Dispatch.** The workflow file comes from the branch picked under "Use workflow from"; the code measured is the `ref` input, and that code must have `cargo xtask perf-full`: a ref from before this pull request fails at once with the usage message (exit 2), as the first dispatch below did.
- **Which workload.** `cargo xtask bench` with no arguments runs the smoke workload, as the ticket says. Running the other workloads (`chinook`, `variables`, `remote_joins`, ...) is a step each in `perf_full_steps`, for a later ticket to add.
- **A failed step.** Its report is still gathered when it was written, so the artifact keeps the numbers of a run that went wrong late; the job then fails.
- **Public repository.** The job runs only in `pyowell/mokeql` and, for a pull request, only when its head is a branch of this repository. No `pull_request_target`, no secret; permissions are `contents: read`.
- **Checks is unchanged.** `checks.yml` is not in this pull request's diff: the cheap checks, the docs-only path and the instruction-count gate run exactly as before.

## Proof

Dec 8, 2026, on pull request #138 at its first push, commit `bc7c320` (the same code as the pull request's final commit; only this note differed). Every run on a `boat-large` runner (8 cores, Linux x86_64).

| What | Run | Result |
| --- | --- | --- |
| The pull request opened without the label | [Checks](https://github.com/pyowell/mokeql/actions/runs/48026291765) only | No Perf run at all: `opened` is not one of its trigger types. Checks passed, including the instruction-count gate (`cargo xtask bench-gate`: 38 benchmarks, 0 regressed), since `xtask/` changed. |
| The label `perf-full` added | [Perf, pull_request](https://github.com/pyowell/mokeql/actions/runs/48026375538) | One job, success in 5m25s; artifact `perf-full-48026375538-1` with `smoke.json`. Checks did not run again: a label is not one of its trigger types. |
| Another label (`enhancement`) added while that job ran, then taken off | [Perf, pull_request](https://github.com/pyowell/mokeql/actions/runs/48026528483) | Job skipped, no runner. The measurement in progress went on: the job-level concurrency group is not entered by a skipped job. |
| `workflow_dispatch`, `ref` = `main` | [Perf, workflow_dispatch](https://github.com/pyowell/mokeql/actions/runs/48026455360) | **Failure**, on purpose kept here: `main` did not have `cargo xtask perf-full` yet, so the step printed the usage message and exited 2, and the upload found no files. A dispatch measures the code of its `ref`, which must include this pull request. After the merge, a dispatch on `main` works like the next row. |
| `workflow_dispatch`, `ref` = `impl/issue-131` | [Perf, workflow_dispatch](https://github.com/pyowell/mokeql/actions/runs/48026622718) | One job, success in 5m26s; artifact `perf-full-48026622718-1` with `smoke.json`. |
| A pushed `v*` tag | not run | Checked by reading: `push: tags: ["v*"]`, the job's `if` passes any event that is not a pull request in this repository, and the checkout falls back to `github.ref`, the tag. No release was cut. |

Both reports record engine commit `bc7c320` (clean), upstream split commit `4e6f996` (origin id `cc07047a`), sandbox type `large`, and 0 errors in every run. Smoke workload, end to end, p50 / p99 in µs:

| Profile | Labelled run 1 | Labelled run 2 | Dispatch run 1 | Dispatch run 2 |
| --- | --- | --- | --- | --- |
| one core | 856.0 / 1,799.9 | 854.4 / 1,812.3 | 926.4 / 2,052.6 | 922.6 / 2,312.7 |
| all cores | 603.1 / 1,521.5 | 602.5 / 1,516.9 | 607.0 / 1,523.9 | 718.9 / 2,004.9 |

These numbers only show the trigger works. They are not a measurement of any change: same code, two runners, and a spread of 18 % on p50 between the two all-cores runs of the dispatch.

After the proof the label was taken off #138, so its later push got a skipped Perf run and no perf job.

## Sandbox starts

The proof spent three starts: the labelled run, the failed dispatch on `main` and the dispatch on the branch. The skipped runs spent none. Not counted as proof: the pull request's own Checks runs, which every pull request spends, and two `.github/boat/run cargo xtask pr` runs before pushing (the first stopped at `cargo fmt --check`).
