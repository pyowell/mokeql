# As built: the load test judges flatness against its 10 % step, not the single-user pass (#168)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section "Tests and measurement", and [spec 02](../../../spec/02-north-star-and-latency-budget.md)'s section "High concurrency". Ticket [#168](https://github.com/pyowell/mokeql/issues/168), from question 2 of [#135's note](135-first-load-test.md). A harness change only (`crates/latency-harness`): no engine code, and no new load run. Spec 02 is unchanged; the wording proposed for it is at the end of this note, for Paul to decide.

## Why

#135's single-user pass sends the loaded run's own mix at about 0.1 requests in flight, so the node's pinned core sits idle between requests and pays its wake-up costs. In the first run, one node's single-user p50 and p99 were 4.01 and 6.57 ms (medians), against 3.29 and 5.80 ms at the 10 % step. Running slower than a lightly loaded node, it made the 105 % flatness bound looser than it reads: the lowest steps' ratios to it started at 74 % to 92 %.

## The rule as built

- **The light step.** Each run's step at 10 % of the stated rate (`fleet::LIGHT_PCT`), in the same round, is the baseline. H2's "p50 and p99 at most 105 %" and H4 (g)'s recovery are judged against it. So are H1, H5 and H6, through the same per-step judge (`fleet::judge`). The median of the per-round ratios must be at most 105 %, with at least 4 of 5 rounds at or under it, as spec 02 "Paired" asks, and with no error and nothing shed.
- **Backend-bound.** A step that misses is backend-bound when the connector round trip's p99 rose above 105 % of the light step's. The single-user pass's connector p99 is slow for the same reason as its end-to-end figures, so this check uses the same baseline as the judge.
- **The light step itself** is at 100 % by definition. It passes unless it had errors or shed requests.
- **Runs with no 10 % step of their own** (`fleet::light_step`, `LightFrom` in the report):

  | Run | Steps | Light step |
  |---|---|---|
  | One node and two nodes, HTTP/1.1 | 10 % to 100 % | Its own 10 % step (`own-step`) |
  | Overload (H4), in rounds | 100, 150, 200 and 50 % of C_rps | The 10 % step of the same round's one-node run (`same-round-one-node`). That run was made earlier in the fleet run, so the pair is from the same round but not back to back. |
  | Over the bound (H6), made once | 100 % of C_rps | The median, figure by figure, of the one-node runs' 10 % steps (`one-node-median`) |
  | One node, HTTP/2 | 50 and 100 % | None of the same HTTP version: **not measured**. No target reads these levels; H3 on HTTP/2 is memory, and it is unchanged. |

- **Not moved:** H4 (d) stays "admitted p99 at most single-user p99 + W", as the ticket did not list it. Its backend-bound check uses the light step, like every other.
- **The single-user pass stays.** It still runs in every pass, and every level keeps its ratios against it as a labelled reference column: `p50_vs_single_pct`, `p99_vs_single_pct` and `connector_p99_vs_single_pct`, beside the judged `p50_vs_light_pct`, `p99_vs_light_pct` and `connector_p99_vs_light_pct`. The levels' old fields `p50_pct`, `p99_pct`, `connector_p99_pct`, `p50_vs_first_pct` and `p99_vs_first_pct` are gone. The report's `settings.light_pct` records the rule (10; 0 or absent in a report judged before this change). The targets' texts and the summary on stderr give both columns.
- **C_rps follows the judge,** so a future run's overload and over-the-bound passes start at the C_rps the light step finds.

## `fleet-rejudge`

`latency-harness fleet-rejudge --report <file> [--out <file>]` still reads reports made before this change. The levels' old fields are ignored, and the new ones are derived again from the runs. It now prints each step's and each target's verdict before and after (`fleet::verdict_changes`). With `--out`, it writes the re-judged report elsewhere and leaves the original as it was. That is how #135's JSON was re-judged here, so [135-first-load-test.json](135-first-load-test.json) and its note are unchanged. To reproduce:

```text
latency-harness fleet-rejudge --report docs/adr/0020/as-built/135-first-load-test.json --out /tmp/rejudged.json
```

A unit test (`the_first_load_test_report_is_judged_again_against_the_light_step`) re-judges that committed file and checks the changes below. Before writing the tests, the same verdicts were worked out independently from the JSON's runs, and the harness matched them figure for figure.

## #135's first run, judged again

No measured figure changed. Each ratio is the median of the per-round ratios. The bracket gives how many rounds were within 105 % on p99, out of the rounds that could be paired. Single-user is the reference column, which was the judge before.

**One node, HTTP/1.1, 50,000 sessions**

| Step | p50 / p99 vs 10 % step | Connector p99 vs 10 % step | p50 / p99 vs single-user (reference) | Connector p99 vs single-user | Old verdict | New verdict |
|---|---|---|---|---|---|---|
| 10 % | 100 % / 100 % (5 of 5) | 100 % | 82.8 % / 92.4 % (4) | 77.8 % | pass | pass |
| 20 % | 98.0 % / 100.7 % (5 of 5) | 103.2 % | 80.0 % / 93.9 % (4) | 81.0 % | pass | pass |
| 30 % | 93.9 % / 103.7 % (**3 of 5**) | **105.8 %** | 75.8 % / 95.0 % (4) | 90.5 % | pass | **backend-bound** |
| 40 % | 103.3 % / 131.9 % (0) | 145.8 % | 83.7 % / 114.8 % (2) | 113.4 % | backend-bound | backend-bound |
| 50 % | 110.7 % / 149.5 % (0) | 204.5 % | 95.7 % / 161.7 % (1) | 163.8 % | backend-bound | backend-bound |
| 60 % | 116.2 % / 194.0 % (0) | 214.7 % | 95.1 % / 179.2 % (0) | 167.1 % | backend-bound | backend-bound |
| 70 % | 137 % / 50× (0) | 28× | 102 % / 42× (0) | 17× | backend-bound | backend-bound |
| 80 % to 100 % | collapse | collapse | collapse | collapse | backend-bound | backend-bound |

At 30 %, the median p99 is within 105 % of the 10 % step, but only 3 rounds are, and the connector's p99 rose 5.8 %. So the step that ends C_rps moves down by one.

**Two nodes, 50,000 sessions:** the same verdicts at every step. At 10 %: pass, with 74 % / 83.4 % of single-user as the reference. At 20 %: backend-bound, with p50 / p99 at 106.5 % / 150 % of the 10 % step and the connector at 161.6 %. From 30 % on: backend-bound, collapse.

**One node, HTTP/2:** 50 % and 100 % go from backend-bound to **not measured**. There is no HTTP/2 10 % step. The reference column still shows 50 % at 99.7 % / 219 % of single-user.

**Overload, at the run's C_rps of 1,011 req/s:** the ratios now pair all 5 rounds. Round 5's own single-user pass had failed, but its one-node 10 % step did not.

| Step | p50 / p99 vs 10 % step | Connector p99 vs 10 % step | p99 vs single-user (reference) | Old verdict | New verdict |
|---|---|---|---|---|---|
| 100 % | 114.3 % / 152.9 % (1 of 5) | 190.7 % | 107.5 % (1 of 4) | fail | **backend-bound** |
| 150 % | 109.9 % / 147.5 % (1 of 5) | 163.6 % | 136.9 % (1 of 4) | backend-bound | backend-bound |
| 200 % | 175.5 % / 1,484 % (0) | 1,415 % | 1,239× (1 of 4) | backend-bound | backend-bound |
| 50 % | 138.7 % / 172.5 % (1 of 5) | 198.8 % | 2,029× (2 of 4) | backend-bound | backend-bound |

**Over the bound (H6), 72,090 sessions:** p99 at 196.7 % of the one-node 10 % steps' median (172.4 % of single-user), connector at 232 %: backend-bound, as before.

**The targets:** none changes its verdict. Some figures do:

| Target | Old | New | What moved |
|---|---|---|---|
| H1 | backend-bound | backend-bound | The pair's C_rps stays 674 req/s; p50 / p99 there are 100 % / 100 % of the 10 % step (74 % / 83.4 % of single-user) |
| H2 | pass, C_rps **1,011 req/s** | pass, C_rps **674 req/s** | Broken at 30 %, backend-bound. Each round's own C_rps: 20, 30, 20, 30 and 30 % (was 40, 30, none, 30 and 50 %). The p99 at C_rps spans 96.7 % to 101.6 %, 5 of 5 within. |
| H2a | fail | fail | C_rps 674 req/s, further below the 5,000 floor |
| H3, H4 (a) to (c), (e), (f) | — | — | Not judged on latency ratios: unchanged |
| H4 (d) | backend-bound | backend-bound | Still against single-user + W; connector check against the 10 % step (163.6 %) |
| H4 (g) | backend-bound | backend-bound | Recovery p99 at 174.7 % of the 10 % step, 1 of 5 rounds within (was 2 of 4 against single-user). The connector is at 198.8 %. |
| H5 | backend-bound | backend-bound | Scale 674 / 674 = 1.0× (was 674 / 1,011 = 0.67×) |
| H6 | fail | fail | No connection bound on main; the p99 figure above |

**What this says about the first run:** the one-node node was flat to 20 % of the stated rate (674 req/s) against its own light load, not to 30 %. At 30 %, the backend had started to rise. The conclusion of #135 stands: the first limit met on that machine was the backend.

**A caveat for the overload rounds:** their own single-user passes were slower than the one-node rounds' (p99 10.2 to 10.5 ms in rounds 1 to 3, against 6.3 to 6.6 ms). The backend was still working off the earlier collapses. Pairing them with the one-node 10 % steps, made before, folds that backend state into H4's ratios. The connector check sees it, and every overload step is backend-bound. A cleaner baseline is a 10 % step at the start of each overload pass (proposal 2 below).

## Provisional choices (technical; Paul can overrule)

The ticket moves H2 and H4 (g) to the 10 % step. These choices went further, or filled gaps:

1. **The backend-bound check moved with the judge.** Spec 02 says "the connector round trip … rises above 105 % of its single-user p99", and the ticket does not name it. It was moved because the single-user pass's connector p99 is slow for the same reason as its end-to-end p99: 77.8 % of it at the 10 % step. Left on single-user, a step's latency would be judged against one baseline and its backend against another.

   This is the only choice that changes a step's verdict in #135's report. With the check left on single-user, two steps read **fail** instead of backend-bound:
   - one node at 30 %, connector p99 90.5 % of single-user;
   - overload at C_rps, connector p99 102.5 % of single-user.

   No target's verdict differs either way: H2 still passes at 674 req/s, and H5 is backend-bound through the two-node 20 % step. Under that reading, H2a's text would no longer say that the step ending C_rps was backend-bound.
2. **H1, H5 and H6 follow,** because they read the same per-step judge as H2.
3. **H4 (d) stays on single-user + W,** as spec 02 has it. Its backend check uses the 10 % step, like every other target.
4. **The baseline is the step at exactly 10 %** (`LIGHT_PCT`). A fleet run given `--steps` without 10 has no baseline anywhere: its one-node and two-node steps, which share those steps, are not measured, and so are the overload and over-the-bound passes that would borrow from them.
5. **The overload and over-the-bound passes borrow a 10 % step,** and the HTTP/2 levels are not measured (the table under "The rule as built").
6. **"Light step"** is a new term. It is defined here and in `fleet.rs`, not in `CONTEXT.md`. Add it there if spec 02 takes it.

## Tests

In `fleet.rs`, offline:

| Test | What it checks |
|---|---|
| `a_flat_run_passes_against_its_light_step_with_single_user_as_reference` | Single-user 20 % slower than the 10 % step: the steps within 5 % of the 10 % step pass, and the reference column reads them at 85 % / 86.7 %, the loose reading |
| `a_step_8_percent_over_the_light_step_fails` | The 40 % step 8 % over the 10 % step fails (the connector stayed flat), though single-user reads it at 90 %; C_rps is 30 % |
| `runs_with_no_light_step_borrow_the_one_node_runs` | Overload: the same round's one-node step. Over the bound: the median. HTTP/2: none, not measured. A round with no one-node run: none. |
| `h4_g_is_judged_against_the_light_step` | H4 (g): pass within 105 % of the 10 % step; backend-bound or fail when over it, even with p99 equal to single-user's |
| `the_first_load_test_report_is_judged_again_against_the_light_step` | #135's committed report, re-judged: the changes above, C_rps 674 req/s |

**Changed expectations** in existing tests:

- `a_level_passes_flat_and_clean_and_capacity_is_its_unbroken_top`: the same verdicts, now against the 10 % step. Its 102.5 % is now the single-user reference column, and the 10 % step reads 100 %.
- `a_rounds_capacity_is_its_last_flat_step_from_the_first`: a round's C_rps is taken against its light step. A round with none gives "no light-step figures", where it used to give "no single-user figures".
- `h4_g_missed_with_the_connector_up_is_backend_bound` became `h4_g_is_judged_against_the_light_step`, with a pass case added.
- `errors_outside_the_engine_are_noted_and_steps_compared_with_the_first` became `…_and_steps_judged_against_the_light_step`: the former "vs first" figures are now the judge, and the step is checked to fail.

## Proposed wording for spec 02 (Paul decides; not edited here)

1. **Terms, "Single-user p50 / p99"**, keep, and add a term after it: "**Light-load p50 / p99**: the same round's step at 10 % of the stated rate, on the same node and connections. Flatness (H1, H2, H4 (g)) and the backend-bound rule are judged against it. The single-user figures are reported beside it as a reference, since a node at concurrency 1 idles between requests and runs slower than a lightly loaded one."
2. **H2**: "…p50 and p99 stay at most 105 % of the light-load p50 and p99 of the same round…". **H1**: "…at most 105 % of light-load p99, and p50 at most 105 % of light-load p50…". **H4 (g)**: "…p99 is back within 105 % of the light-load p99". If the overload passes should have a light step of their own, add to H4's "Checked by": "each overload pass starts with a step at 10 % of the stated rate, its light load". That is a change to the run plan, not built here.
3. **Backend-bound runs**: "…rises above 105 % of its light-load p99…".
4. **H4 (d)**: keep "single-user p99 + W", or make it "light-load p99 + W". With W = 10 ms, the two differ by about 1.6 ms. Not changed here.

## Boat starts used

| Start | What |
|---|---|
| 1 | `.github/boat/run` on a boat large sandbox: `cargo fmt --check`, clippy with `-D warnings` and nextest on `latency-harness` (130 of 130 passed), then the re-judge of #135's report into a copy. 85 s. |
| 2 | `.github/boat/run cargo xtask pr` on a boat large sandbox: passed in 6 min 18 s (845 offline tests passed) |
| 3 | The pull request's Checks run (one boat runner) |
