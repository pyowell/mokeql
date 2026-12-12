# As built: the nightly end-to-end benchmark on main and its regression issue (#12)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#12](https://github.com/pyowell/mokeql/issues/12). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Gate CI": nightly, alert on p50 or p99 regressions over 5 %, results stored as JSON artifacts and charted. It builds on the harness of [#5](5-client-side-latency-harness.md) and the side-by-side variants of [#9](9-upstream-baseline.md).

## What runs

Paul approved the scheduled run on Dec 11, 2026 ([#12](https://github.com/pyowell/mokeql/issues/12)). When main still points to the last good commit, GitHub's `plan` job sets `run=false`. The `bench` job checks this output before requesting a runner, so a quiet night starts **zero boat sandboxes**.

`.github/workflows/bench-nightly.yml` (Nightly bench), at 04:17 UTC and by hand (`workflow_dispatch`, with an optional `reference` commit), on main, in this repository only. Three jobs:

| Job | Runner | What |
| --- | --- | --- |
| `plan` | GitHub's `ubuntu-24.04` | Finds the **last good commit**: the head commit of the newest unexpired `nightly-bench-pass` artifact of a run on main. With none (the first run, or 90 days without a pass) the head is measured against itself, which seeds the chain. When the last good commit is the head (no new commits), the bench is skipped. |
| `bench` | `boat-large` | `cargo xtask bench-nightly --reference <last good>`, then uploads `target/nightly/{bench,comparison}.json` and `summary.md` as the artifact `nightly-bench-pass` or `nightly-bench-regression` (90 days). |
| `report` | GitHub's `ubuntu-24.04` | `.github/scripts/nightly-bench-report`: files the outcome as an issue (below). |

`cargo xtask bench-nightly` (`xtask/src/main.rs`):

1. Builds `mokeql` at the last good commit in a detached worktree and a target directory of its own (`target/nightly/reference-src`, `reference-target`; a shared one can reuse the other side's binaries, as the instruction-count gate found), and keeps the binary in `target/nightly/reference/`.
2. Builds `mokeql`, `custom-connector` and `latency-harness` at the head, in release mode.
3. Runs `latency-harness bench` on the chinook workload (#37: Postgres with a small sample schema; four profiles, 5 s warm-up, 20 s measured) with `--variant reference=… --variant head=… --repeat 5`: each round runs both builds on freshly started engines, in an order that rotates from round to round, on one stack.
4. Runs `latency-harness compare` (`crates/latency-harness/src/compare.rs`), which writes the verdict.
5. On `regression` only: runs the bench again, 5 more rounds (`bench-confirm.json`), and compares on all 10 rounds together. That verdict stands. A flag that one noisy bench raised is not reported.

It exits 0 whenever it reaches a verdict, a regression included, and fails only when it could not measure: a build, the stack, the harness, or a run with failed requests.

## The verdict: paired rounds, not stored numbers

The ticket says "compare with the stored results". The stored results give the commit to compare with; its numbers are not compared with tonight's. Numbers measured on another night's machine cannot judge 5 %: #9 saw end-to-end p50 spread **8 to 31 %** between runs of one build on one sandbox. So the last good commit is built and measured again beside the head, and the comparison is paired within rounds, which takes out the drift between rounds (the method #9 and ADR 0017's end-to-end target use).

For each profile, and for its p50 and its p99 over every request: the ratio head / last good in each round; the profile **regresses** when the median of those ratios is **over 105 %**. The verdict is `regression` when any profile regresses at p50 or p99, else `pass`. Per-query figures are in the JSON but not judged: twenty more comparisons a night would raise false alarms.

How noisy is that median? #9's report has two builds that differ only by unsampled spans (upstream and MokeQL at its base), five paired rounds each. The same rule over them gives these medians of the round ratios:

| Profile | p50 | p99 |
| --- | ---: | ---: |
| one-core-c1 | 101.9 % | 103.1 % |
| one-core-c8 | 98.6 % | 100.5 % |
| all-cores-c1 | 99.8 % | 101.6 % |
| all-cores-c8 | 98.8 % | 102.9 % |

All below 105 %, but single rounds range from 85 to 117 %, and the medians reach 103 %. The clean proof run below, the same engine code on both sides, came closer: all-cores-c8 p50 at **104.8 %**, with rounds from 71.6 to 123.4 %. That is why a flag is confirmed with 5 more rounds (step 5) before it is reported. Even so, a real 2 to 3 % slowdown will often pass, and an unlucky night can still flag one that is not there; a flagged regression should be read with its round ratios, which the issue shows.

## The issues

Issues are public: they carry numbers, commit hashes and the run link, nothing about the machine or the account.

| Outcome | Issue |
| --- | --- |
| `bench` succeeded, verdict `regression` | **Nightly bench: p50 or p99 regression on main**, opened, or commented on while open, with `summary.md`: per profile the last good and head p50 and p99 (median of the rounds), the median ratio (bold when over the threshold), each round's ratio, and the commits since the last good commit, oldest first. The run shows red. The last good commit stays the reference, so the next nights compare with it again until a run passes. |
| `bench` succeeded, verdict `pass` | None. A note on either issue if one is open; none is closed. This run's commit becomes the last good commit. |
| No new commits | None, and no boat start. |
| Anything else: `plan` or `bench` failed, timed out, was cancelled or never started (sandbox, quota), or reached no verdict | **Nightly bench could not measure**, opened or commented on, with the job results, the commits and the run link. Never the regression issue. The run shows red. |

Only a successful job can report a regression. The workflow runs directly on a boat runner. It never starts a nested sandbox with `.github/boat/run`. GitHub exposes a nonzero step exit, including infrastructure exit 75 from [#121](121-boat-run-reports-infrastructure-failures.md), as a failed job. A failed runner or artifact upload takes precedence over any verdict already written. If the completed run's summary cannot be downloaded, the issue links to the step summary. A manual run outside `main` files nothing.

`report` runs on GitHub's runner because a bench job that boat never starts, or that dies, cannot report itself; `plan` runs there so a night with no new commits spends no sandbox start. Neither builds or tests anything.

## The proof

On the Dec 11 rebase, an offline run of the workflow's plan step checked the first run, an unchanged head, a changed head and an explicit reference. Only the unchanged head skipped the bench. The dry runs in `xtask/tests/nightly_bench.rs` check the report job, including a failed job with a leftover regression verdict. The comparison tests read the current variant report through JSON and check the unrounded median against 5%. Exactly 5% passes and 5.01% regresses. Replaying #9's stored report reproduced the four profile ratios above. The measurements below come from the original proof.

The workflow can only be dispatched once it is on main, so the proof ran the same command, `cargo xtask bench-nightly --reference <main>`, on hand-made boat `large` sandboxes, each a clone of main (`f37772e`) with commits added on the sandbox. It then ran the `report` step's script on the verdicts. Two sandbox starts, Dec 7, 2026, both sandboxes deleted afterwards.

| Head | What it is | Verdict | Time on the sandbox |
| --- | --- | --- | --- |
| `b1907ec` (clean) | main plus this branch's files: the engine code is main's | **pass**, 5 rounds | 21 min 50 s (reference build 1 min 33 s, head build 3 min 6 s, bench 17 min 10 s) |
| `7eb9f5c` (slow) | the clean head of the second sandbox (after the confirmation step was added) plus a deliberate slowdown, below | **regression**, flagged on 5 rounds and confirmed on 10 | 41 min 32 s (two benches of about 17 min) |

The deliberate slowdown, at the top of `handle_request` in `crates/engine/src/routes/graphql.rs`, never committed outside the sandbox:

```rust
    // #12 proof: a deliberate slowdown, a 300 us spin per request.
    let spin = std::time::Instant::now();
    while spin.elapsed() < std::time::Duration::from_micros(300) {
        std::hint::spin_loop();
    }
```

**Clean** (`summary.md`). No profile over 105 %, but the margin was small: all-cores-c8 p50 reached 104.8 %, with rounds of 104.8, 94.8, 71.6, 110.7 and 105.7 %. That margin is the reason for the confirmation step.

| Profile | p50 last good | p50 head | p50 head / last good | p99 last good | p99 head | p99 head / last good |
|---|---:|---:|---:|---:|---:|---:|
| one-core-c1 | 617 µs | 609 µs | 102.8 % | 1376 µs | 1334 µs | 103.3 % |
| one-core-c8 | 1236 µs | 1188 µs | 99.2 % | 2599 µs | 2540 µs | 95.9 % |
| all-cores-c1 | 735 µs | 728 µs | 103.9 % | 1596 µs | 1466 µs | 97.3 % |
| all-cores-c8 | 1614 µs | 1525 µs | 104.8 % | 3565 µs | 3664 µs | 102.8 % |

**Slow** (`summary.md`, 10 rounds). Every profile was over 105 % at both p50 and p99, and in every round but one (all-cores-c1, round 3: 86.5 and 93.7 %). Where 300 µs takes the engine's only core at c8, p50 nearly triples.

| Profile | p50 last good | p50 head | p50 head / last good | p99 last good | p99 head | p99 head / last good |
|---|---:|---:|---:|---:|---:|---:|
| one-core-c1 | 598 µs | 930 µs | **153.8 %** | 1323 µs | 1651 µs | **126.2 %** |
| one-core-c8 | 1360 µs | 3955 µs | **294.5 %** | 2854 µs | 5960 µs | **219.7 %** |
| all-cores-c1 | 766 µs | 1099 µs | **147.1 %** | 1493 µs | 1866 µs | **124.0 %** |
| all-cores-c8 | 1410 µs | 1827 µs | **132.7 %** | 2914 µs | 3452 µs | **122.4 %** |

**The issues.** The script ran with each verdict, from a workstation, against this repository:

- Clean (`VERDICT=pass`): no issue opened, nothing to comment on; exit 0.
- Slow (`VERDICT=regression`, with the slow `summary.md`): it opened [#113](https://github.com/pyowell/mokeql/issues/113), "Nightly bench: p50 or p99 regression on main", with the table above, each round's ratios and the two commits since the last good commit; exit 1. Run a second time, it commented on #113 instead of opening another. #113 was then closed with a note that it was this proof, so that the first real regression opens its own issue.
- Infrastructure failure (`BENCH_RESULT=failure`, no verdict; dry run, `NIGHTLY_DRY_RUN=1`): it would open "Nightly bench could not measure", never the regression issue. The same holds for a plan failure, a cancelled or timed-out bench, and a bench that never started. A dry run checked each of those combinations.

The run's own steps around the command (the `plan` lookup, the artifact upload, `report` on GitHub's runner) first run on the first nightly after merge.

## Decisions (technical, an agent's; Paul can overrule)

- The stored results name the reference commit; the reference is measured again rather than its stored numbers reused (above).
- GitHub hosts `plan` and `report` so a quota failure can be reported even when no boat runner starts.
- `cancel-in-progress: false`: a second run waits, since a cancelled bench would be reported as one that could not measure.
- A passing run comments on an open issue but closes none.
- Five rounds, the whole-workload p50 and p99 per profile, median of paired ratios; per-query figures recorded, not judged.
- Failed requests count as "could not measure", not as a regression.

## Not done, and open for Paul

- **Slow drift.** The reference moves forward on every pass, so a slowdown of 3 % a night never trips 5 %. A fixed anchor, such as a monthly reference or the #9 baseline commit, measured beside the head too, would catch it, at the cost of a third build and longer runs.
- **Expiry.** Artifacts last 90 days. After 90 days of regressions with no pass, `plan` finds no good run and seeds again from the head, which accepts the regression. The same happens if a force-push makes the last good commit unreachable (until then every run reports "could not measure").
- **Noise.** See "How noisy is that median?": more rounds or a higher threshold would trade time or sensitivity for fewer false alarms.
- Charts: every run's `bench.json` is an artifact for 90 days (GitHub's limit for this repository); nothing draws them yet.
- Criterion benches nightly (spec 14 names criterion beside the HTTP benchmark): none exists in `crates/mcp` yet.
