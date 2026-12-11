# As built: the load test caps TIME_WAIT itself, and the load generator's bind failures are infrastructure (#184)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section "Tests and measurement", and [spec 02](../../../spec/02-north-star-and-latency-budget.md) H6. Ticket [#184](https://github.com/pyowell/mokeql/issues/184) (`flaky:time-wait-ports`), found by #183's first run ([as-built note](183-send-lag-rule-and-refused-sessions-apart.md), "A first attempt"). It builds on #176's pair at the bound ([as-built note](176-h6-against-the-run-at-the-bound.md)) and #183's refused sessions apart.

No load test was run for this ticket: the change is in the harness only, and its tests are offline.

## What was wrong

The load generator binds each connection to one of its own source addresses with port 0. After a pass with tens of thousands of connections, their ports stay in TIME_WAIT, and the next pass's binds fail with `could not bind 127.0.0.1: Address already in use (os error 98)`. #135's, #166's, #167's and #183's first runs lost sessions so (#183's: 403 to 3,652 per pass). Two things followed:

- The connect phase counted these sessions as errors, so H6's verdict text listed them as "failed", as if the engine had failed them, and H6 failed on them.
- Over the bound, the connected sessions' run left slots free, and the refused sessions' run took them: sessions that should have been refused connected.

The runs of #167, #176, #181 and #183 avoided it by setting `net.ipv4.tcp_max_tw_buckets=4096` by hand in their run scripts.

## What was built

| Part | Where | What it does |
|---|---|---|
| The cap | `crates/latency-harness/src/time_wait.rs` (new), called first in `fleet` | Reads `/proc/sys/net/ipv4/tcp_max_tw_buckets`. At most 4,096: says so and goes on. Above: tries to write 4,096 to the file (it works as root), else runs `sudo -n sysctl -w net.ipv4.tcp_max_tw_buckets=4096`, reads the value again, and logs `capped TIME_WAIT for the load test: … 65536 -> 4096 (how); it stays so until reboot, and sudo sysctl -w …=65536 puts it back`. If neither works (no root, no password-less sudo), or the value did not change, `fleet` refuses to start, before the stack, with the reason and the one command to run. Off Linux (no `/proc` file) it refuses too: the load test runs on Linux. The report records what was found and done (`time_wait`). |
| The classification | `open_loop::is_load_generator_failure` and `LoadGeneratorErrors` | A connection that failed on the load generator's own side, before any packet reached the engine (making the socket, `SO_REUSEADDR`, binding the source address), is counted in `load_generator`, at connect and per step, and never in `errors`. A refused or reset connection, a handshake failure, a timeout and the bound's `503` stay the engine's side, as before. The warm-up and the token cache's fill, which bind no source address and judge nothing, keep one error count with both in it. `run --open-loop` still exits non-zero on them (`failures()`). |
| The fleet's record | `RunRecord::load_generator`, `Point::load_generator_errors`, `Level::load_generator_errors` | Summed over connect and the steps, and from the refused sessions' run into the run over the bound (`with_refused_apart`). |
| Infrastructure | `load_generator_failure`, `keep`, `run_notes` | A run with any is listed in `infrastructure_failures` (kept, with its figures) and noted, so `fleet`, and with it `cargo xtask load-test`, exits non-zero naming it. |
| The judges | `short_of_load`, `judge`, `judge_at_bound`, `h6_status` | A step with load-generator failures and no engine error or shed is **not measured**: the node was not sent the step's load. H6 with load-generator failures in any of its runs is **not measured**: the slots they left free may have gone to sessions past the bound, so the bound's counts say nothing of the node. What only the engine can have done still **fails** H6, with or without them: a session that failed on its side (`connect_errors`), more sessions connected than the bound, or a session refused in the run at the bound. |
| H6's text | `h6_load_generator_text` | Only when there were any: `the load generator could not open 0, 1250, 0 connections over the bound and 0, 0, 0 at it on its own side (infrastructure, not the engine's; not counted as failed): …`. The "failed" counts are the engine's only. |

`cargo xtask load-test` itself is unchanged but for its doc comment: `fleet` does the cap, so `latency-harness fleet` run any other way gets it too.

### Privileges

Setting the cap needs root. A boat large sandbox has password-less `sudo`, so there the load test sets it and prints what it did. A developer machine may not: there `fleet` refuses to start and prints `Run sudo sysctl -w net.ipv4.tcp_max_tw_buckets=4096 and start the load test again`. The setting is the machine's and stays until reboot; the log gives the command that restores the old value.

## Reports made before

Every new field is absent when empty and read as empty when missing. A report made before #184 has no `load_generator`, so `fleet-rejudge` judges it as before: its load-generator failures, if it had any, are still in `connect_errors`, where that run counted them. #165's, #176's, #181's and #183's reports keep their verdicts (tests below; #181's still changes as #183 made it).

## Tests

All offline, in `crates/latency-harness`:

| Test | What it checks |
|---|---|
| `time_wait::tests::a_cap_already_at_or_under_4096_is_left_as_it_is` | 4,096 and 1,024 are left alone; nothing is set |
| `time_wait::tests::a_higher_value_is_capped_and_the_log_says_how_to_undo_it` | 65,536 is set once, read again as 4,096, and the log gives the restore command |
| `time_wait::tests::without_the_privileges_to_set_it_the_load_test_refuses_with_the_command_to_run` | No privileges: a refusal naming the value, the reason and the command |
| `time_wait::tests::a_setting_that_did_not_take_is_refused` | A set that left the value above 4,096 is a refusal, never a run without the cap |
| `time_wait::tests::with_no_proc_file_the_load_test_says_it_runs_on_linux` | Off Linux: a refusal |
| `open_loop::tests::a_bind_failure_is_the_load_generator_s_and_a_refused_session_is_still_the_engine_s` | os error 98 and a socket failure are the load generator's; a refused connection, a handshake failure, a timeout and the bound's `503` are not |
| `open_loop::tests::sessions_that_cannot_bind_a_source_port_are_the_load_generator_s_failure` | A whole run against the stub whose sessions cannot bind their source address: 0 errors, every session and step request in `load_generator`, the run fails, and a report without the field reads as before |
| `fleet::tests::a_bind_failure_is_infrastructure_in_h6_and_a_failed_session_still_fails_it` | #183's first attempt in miniature: H6 not measured, the step not measured, "0, 0, 0 failed", the infrastructure failure listed and noted; a session past the bound connected, one refused at the bound, or one engine-side failure still fails H6, with and without the bind failures |
| `fleet::tests::a_step_short_of_its_load_is_not_measured_unless_the_engine_erred` | A flat step with load-generator failures is not measured; with a shed or an engine error it fails |
| `fleet::tests::the_refused_sessions_run_is_added_into_the_run_over_the_bound` (extended) | The refused sessions' run's bind failures are summed in, apart from the errors, and leave H6 not measured |
| `fleet::tests::the_h6_report_of_183_is_judged_again_to_the_same_verdicts` (new) | #183's report: every verdict the same, no infrastructure failure, H6's text unchanged on this point |

The rejudge tests of #165's, #176's and #181's reports pass unchanged.

## Changed expectations

None of the existing tests' expectations changed. The existing test of `with_refused_apart` gained assertions.

## Proposed (not done)

- **The perf-full workflow.** It runs `cargo xtask perf-full` on a boat runner, whose setup already uses password-less `sudo` (`.github/boat/setup`), so the load test should cap TIME_WAIT there by itself. Nothing in this ticket ran it; the first run will show the `capped TIME_WAIT` line in its log and `time_wait` in its report.
- **Other run scripts.** The `sysctl -w` lines in later tickets' run scripts are no longer needed; keeping them does no harm.
- **Port exhaustion with no source address.** A run small enough to need no source address of its own (`source_addresses_needed` of 1) lets the kernel pick the port at `connect`, where running out of ports reads `could not connect: Cannot assign requested address (os error 99)`. That is still counted as the engine's error: the classification goes by the step that failed (socket, bind), not by the error number. The load test's runs always bind a source address, so they do not meet it.

## Proposed wording for spec 02 (for Paul; the spec is not edited here)

The rule this ticket adds to the judges is not in spec 02. Proposed, as a sentence after H6's send-lag rule and under "Paired" for every target:

> A connection the load generator could not open on its own side (no socket, or no source port to bind) is an infrastructure failure, not the node's. A step with such failures and no error or shed of the node's is not measured; H6 with such failures in any of its runs is not measured, unless the node failed a session, connected more sessions than the bound, or refused one at the bound, which fails it.
