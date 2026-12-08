# As built: the open loop, generated sessions and the fleet workload in the latency harness (#134)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), section "Tests and measurement", and spec 02's section "High concurrency". Ticket [#134](https://github.com/pyowell/mokeql/issues/134). It extends [ADR 0013](../../0013-latency-harness-is-our-own-rust-load-generator.md)'s harness, `crates/latency-harness`. No engine change.

This is harness code, not the load test. The load test and its first run are [#135](https://github.com/pyowell/mokeql/issues/135). Like every expensive check, it runs only on demand: on a `perf-full`-labelled pull request, by manual dispatch, or before a release (spec 14). Nothing here adds a run to any check of every pull request. The offline tests below are ordinary unit tests: they use a stub on a local port and run in a few seconds.

## What a run does

`latency-harness run --open-loop` runs the workload's new `open_loop` block instead of a profile. `bench --open-loop` starts the workload's stack, then the engine on `open_loop.engine_cores`, and passes the engine's pid to that run. Without `--open-loop`, every workload runs closed loop, as before, `fleet.json` included.

| Phase | What happens | Reported as |
| --- | --- | --- |
| Limits | The harness's soft open-files limit (`/proc/self/limits`) and the engine's (`/proc/<pid>/limits`) must be at least sessions + 256. Otherwise the run stops at once and names the `ulimit -n` it needs. It also counts the source addresses the connections need: one address has `ip_local_port_range` ports towards one destination, and a tenth of them is left for everything else. Towards a loopback engine it uses `127.0.0.1` and up by itself. Elsewhere, `--source-address` (repeatable) gives them, and the run refuses to start with too few. | `open_files_limit`, `engine_open_files_limit`, `source_addresses`, `source_addresses_needed`, `ports_per_address` |
| Role check | Each role's first session in the run sends every request once, with each drawn variable's first value. Two roles whose answers are byte for byte the same for every request are listed. They fail the run, as errors do. A role none of the run's sessions has is listed in `without_sessions`, not checked. `--skip-role-check` skips the check. | `role_check` |
| Warm-up | The workload's `warmup`, closed loop on one connection as session 0. The connection is then closed and the harness waits until the engine has seen it close. Its `503`s are counted as `shed`, and neither they nor its errors count in the run's. RSS is read: **zero connections**. | `warmup`, `memory.zero_connections` |
| Connect | Every session opens its own connection, 64 at a time (so few requests are in flight to leave memory behind), and sends one request. Then it stays idle for `idle_seconds` (5). RSS is read: **idle sessions**. The steps start once every session task is spawned: 100 ms later, plus 1 ms per 100 sessions. | `connect`, `memory.idle_sessions`, `memory.per_session_bytes` |
| Steps | Each step offers a percentage of the stated rate for `seconds`. Every session sends with exponential gaps at its share of the step's rate, one request at a time on its own connection. RSS and the open connections are read at each step's end. | `steps[]` |
| Idle again | `idle_seconds` more, then RSS a last time (H3's leak check), then the connections close. | `memory.idle_after_steps`, `memory.growth_pct` |

**Timing (no coordinated omission).** A request is timed from its *scheduled* start to its last response byte. When the engine stalls, every request due meanwhile waits for its session's connection, and its wait is in its latency. A request belongs to the step it was scheduled in, even when it is answered after that step ends. The body is drawn and serialized before the scheduled time, so its cost is not timed unless the session is already late.

**One connection per session.** Each session owns one `hyper` client connection (`hyper::client::conn`), opened from its source address with `TCP_NODELAY`. It sends one request at a time, on HTTP/1.1 keep-alive, or on HTTP/2 with prior knowledge (`--http http2`, or `open_loop.http`). A connection that fails is dropped, and the session's next request opens another, which the step counts in `reconnects`. A request that takes over 30 s is an error. So is a request whose connection the engine closed while idle: the request fails at once, and the session opens a new connection for its next one. A run against an engine with an idle timeout shorter than the sessions' gaps therefore shows errors and reconnects, which is what a real client would meet.

**Shed is not an error.** A `503` counts as **shed**, with its latency reported apart (`shed`, `shed_latency_us`). A timeout, a reset or closed connection, any other non-2xx status, a body that is not JSON, and a `200` with GraphQL `errors` (or an MCP error) are errors, judged as the closed loop judges them (`load::response_error`). Shed requests are not counted in `goodput_rps`, which is a step's successful requests over its length.

**Each step's report:** `percent`, `offered_rps`, `seconds`, `scheduled`, `requests` (successful), `latency_us` (min, mean, p50, p95, p99, p99.9 and max, from the scheduled start), `errors` with `error_samples`, `shed` with `shed_latency_us`, `goodput_rps`, `connections_open`, `reconnects`, and `rss` (with the TCP line of `/proc/net/sockstat`) when the pid is known.

**Memory per session (spec 02 H3)** is `(RSS idle − RSS at zero connections) ÷ connected sessions`, from `Rss` in `/proc/<pid>/smaps_rollup`. It is judged against 16 KiB on HTTP/1.1 and 32 KiB on HTTP/2 (`within_budget`), but only after at least 5 s of idle (`idle_seconds`): with less, the figure is reported and `within_budget` is absent. The same figure after the steps gives `growth_pct`, and over 10 % is a leak. `/proc/net/sockstat`'s TCP line (`inuse`, `orphan`, `tw`, `alloc`, `mem` in bytes) is reported beside it and not counted. That line is for the whole network namespace, so with the harness on the same machine its own sockets are in it too. `mem` is in pages, taken as 4 KiB.

## Generated sessions

`open_loop.roles` lists the roles, largest first. Session `i` is `session-<i>`, which is its JWT's `sub`. Its role is drawn with a Zipf spread (role `k`, from 0, weighs `1 / (k + 1)^zipf_exponent`), and each of its role's session variables draws a value from a `{"from", "to"}` range or a `{"values"}` set. Every draw hashes the seed, `i` and a slot. So the same seed gives the same sessions and the same tokens, in any order. Tokens are signed with the workload's `jwt` block, as users' are (`draw::token`). Every session's token is signed before the connect phase and kept for the run, as its `Authorization` value: about 300 bytes each, some 150 MB of the harness's memory at 500,000 sessions.

Each request's variables are drawn as before (`draw::draw`), counted per request over all sessions. So a workload's `fresh` draws (#109) keep their exact rate, 1 in `one_in`, whatever the number of sessions.

## The workload block

```json
"open_loop": {
  "sessions": 50000,
  "rate_per_session": 0.1,
  "http": "http1",
  "zipf_exponent": 1.0,
  "roles": [{"role": "artist", "session_variables": {"x-mokeql-artist-id": {"from": 1, "to": 22}}}],
  "steps": {"percents": [10, 20, 30], "seconds": 60},
  "idle_seconds": 5,
  "engine_cores": "all"
}
```

The stated rate (100 %) is `sessions × rate_per_session` unless `--rate` states another. The steps default to 10 % to 200 % in 10 % steps, 60 s each. On the command line, `--sessions`, `--rate`, `--steps 50,100,150`, `--step-seconds`, `--http`, `--idle-seconds`, `--engine-pid`, `--source-address` and `--skip-role-check` override the block. An open loop needs `jwt`, and refuses requests sent by id: the registration round trip of ADR 0019 is the closed loop's.

## The fleet workload

`crates/latency-harness/workloads/fleet.json`, as spec 02 "The fleet workload" describes:

- **Requests.** The five chinook queries, each over `/graphql` (100 %: the report's `endpoints_pct` says so). The `/mcp` twins join when #104's exist. Each query takes one drawn variable (an id or an offset) from a small set. One sending in 10 of each carries a fresh value from 100,000 up: an id or offset past the data, so a fresh request costs no more than a repeated one. That makes 90 % repeated and 10 % fresh.
- **Sessions.** 50,000 by default, spec 02 H2a's floor per node. Each sends 0.1 req/s, so the stated rate is 5,000 req/s. They are spread over 10 roles with a Zipf exponent of 1 (the first role gets 1 / H(10), about 34 %).
- **Roles.** The metadata is `workloads/variables/metadata.json`. It had the two roles of `variables.json`, `artist` and `genre`, and gains eight more, each filtering rows on per-session variables:

  | Role | Its sessions draw | Artist | Albums | Tracks | Genres |
  | --- | --- | --- | --- | --- | --- |
  | `artist` | artist 1 to 22 | its artist | its artist's | its artist's (via Album) | all |
  | `genre` | genre 1 to 25 | all | all | its genre's | all |
  | `album` | album 1 to 347 | the album's artist | its album | its album's | all |
  | `track` | track 1 to 3503 | all | its track's album | its track | all |
  | `genre_albums` | genre 1 to 25 | all | albums with a track of its genre | its genre's | its genre |
  | `not_artist` | artist 1 to 22 | all but its artist | all but its artist's | all but its artist's | all |
  | `not_genre` | genre 1 to 25 | all | all | all but its genre's | all but its genre |
  | `artist_and_genre` | artist, genre | its artist | its artist's | its artist's of its genre | its genre |
  | `artist_or_genre` | artist, genre | all | all | its artist's or its genre's | all |
  | `artist_albums` | artist 1 to 22 | all | its artist's | all | all |

  Artist ids stop at 22 because every Chinook artist from 1 to 22 has albums (`crates/engine/tests/chinook-postgres.sql`: 347 albums, 25 genres, 3,503 tracks). The `variables` workload is unchanged: its users have only the first two roles.
- **Single user.** Without `--open-loop`, `fleet.json`'s one profile, `single-user`, sends the same mix as one `artist` user at concurrency 1. This is spec 02's single-user baseline, for #135 to pair with its loaded runs.

An offline test (`the_fleet_workload_s_roles_each_filter_rows_their_own_way`) checks the workload against the metadata. There are 10 roles, a Zipf exponent of 1 and 0.1 req/s; the five chinook queries all go to `/graphql` with one fresh value in 10; every role has permissions on every model and type; each role's filters read exactly the session variables its sessions draw; and no two roles filter alike. The run's role check confirms against the database that their rows differ (below).

## Offline tests

`.github/boat/run cargo xtask offline -p latency-harness`:

| Test | What it shows |
| --- | --- |
| `open_loop::…the_open_loop_s_tail_shows_a_stall_and_the_closed_loop_s_does_not` | A stub stalls one request for 200 ms. The open loop (1 session at 200 req/s for 2 s) has a p99 of at least 100 ms. The closed loop (1,000 requests at concurrency 1) has the stall in one sample, and its p99 stays under 100 ms. |
| `sessions::every_session_has_its_own_token`, `…the_same_seed_gives_the_same_tokens_in_any_order`, `…claims_decode_under_the_workload_key`, `…values_stay_in_their_range_or_set_and_vary`, `…roles_follow_the_zipf_spread` | Generated sessions: 2,000 distinct tokens; the same seed gives the same tokens, forwards or backwards, and another seed does not; claims (`sub`, role, session variables) decode under the workload's key and not under another; values stay in range; roles follow 1 / H(10) within five standard deviations over 100,000 sessions. |
| `open_loop::…steps_are_percentages_of_the_stated_rate_back_to_back`, `…overrides_replace_the_workload_s_steps_and_rate`, `…arrivals_follow_the_rate_with_exponential_gaps` | The step schedule: offered and per-session rates, start and end times, the 10 % to 200 % default, the command-line overrides; arrivals per step match the rate, and gaps have the spread of an exponential (standard deviation equal to the mean). |
| `open_loop::…a_503_is_shed_and_not_an_error`, `…a_503_from_the_engine_is_counted_as_shed_with_its_own_latency` | `503` is shed; 500, 504, 429 and a 200 with `errors` are errors. Against a stub that answers every third request `503`, a run has shed and no errors, with `scheduled = requests + shed`. |
| `memory::…memory_per_session_is_the_idle_rise_over_the_sessions`, `…growth_after_the_steps_is_against_the_first_figure` and the parsers | H3 on fixed RSS readings: 15,625 bytes per session is within 16 KiB, 20,000 is not on HTTP/1.1 but is on HTTP/2; an idle under 5 s gives a figure but no verdict; growth of 12 % is a leak; `smaps_rollup`, `sockstat`, `limits` and `ip_local_port_range` parsing; source addresses needed (20 for 500,000 sessions). |
| `open_loop::…a_run_reports_each_step_and_its_sessions` | Against a stub, 20 sessions and 3 steps: every step has its fields, its offered rate, all 20 connections open and no errors. |
| `report::…a_closed_loop_report_has_the_same_fields_as_before`, `workload::…an_open_loop_reads_with_its_defaults`, `…open_loop_mistakes_are_refused` | A closed-loop report keeps exactly its earlier fields. The new block reads with its defaults, and refuses its mistakes. |

The existing harness tests are unchanged and pass.

## The smoke run

On one `large` boat sandbox (8 cores, x86-64 Linux), with the release build of this branch. The engine, ndc-postgres and Postgres ran on the same machine as the harness, so the latencies are not a capacity figure. They show that the harness works and what it reports:

```bash
cargo xtask bench crates/latency-harness/workloads/fleet.json --repeat 1 -- \
  --open-loop --sessions 1000 --steps 50,100,150 --step-seconds 20
```

That command starts Postgres and the connector, then the engine on all cores, then `run --open-loop --engine-pid <pid>`. It took 2 min 27 s, after the build. The HTTP/2 run that follows it added `--http http2` with `--step-seconds 10`.

| | HTTP/1.1 | HTTP/2 |
| --- | --- | --- |
| Role check | 10 roles, 0 pairs alike, 0 errors | the same |
| Sessions per role (Zipf, s = 1) | 360, 152, 96, 86, 80, 61, 43, 40, 50, 32 | the same (same seed) |
| Connect | 1,000 connected in 0.5 s, 0 errors; first request p50 25.2 ms, p99 185 ms (64 in flight) | 1,000 in 0.7 s, 0 errors |
| RSS at zero connections / idle / idle after the steps | 71.1 / 125.9 / 124.4 MB | 71.6 / 132.3 / 136.0 MB |
| Memory per session (H3) | 54,800 B (budget 16,384 B: over) | 60,719 B (budget 32,768 B: over) |
| After the steps, growth | 53,330 B, −2.7 % | 64,393 B, +6.1 % |
| sockstat TCP at idle | inuse 1,080, alloc 2,394, mem 736 KiB | inuse 1,079, alloc 2,387, mem 752 KiB |

| Step | Offered | Scheduled = successful | Errors | Shed | p50 | p99 | Goodput | Connections |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1, 50 % | 50 req/s | 1,005 | 0 | 0 | 5.01 ms | 8.34 ms | 50.3 req/s | 1,000 |
| HTTP/1.1, 100 % | 100 req/s | 1,943 | 0 | 0 | 4.88 ms | 8.27 ms | 97.2 req/s | 1,000 |
| HTTP/1.1, 150 % | 150 req/s | 2,942 | 0 | 0 | 4.71 ms | 9.36 ms | 147.1 req/s | 1,000 |
| HTTP/2, 50 % | 50 req/s | 498 | 0 | 0 | 5.33 ms | 12.21 ms | 49.8 req/s | 1,000 |
| HTTP/2, 100 % | 100 req/s | 1,006 | 0 | 0 | 5.08 ms | 8.46 ms | 100.6 req/s | 1,000 |
| HTTP/2, 150 % | 150 req/s | 1,553 | 0 | 0 | 5.02 ms | 8.74 ms | 155.3 req/s | 1,000 |

Every field the ticket lists is in each run's JSON: per step p50, p95, p99, errors, shed, goodput and connections open; and memory per session.

What the run found, for #135:

- **Memory per session is over budget**: about 55 KB on HTTP/1.1 against 16 KiB, and 61 KB on HTTP/2 against 32 KiB. This is at only 1,000 sessions, where the requests in flight while sessions connect still weigh in. With 256 in flight instead of 64, an earlier run of this branch read 75 to 80 KB. #135 measures it at C_conn, where that share is small. ADR 0020 section 8 lists the levers.
- **A one-off stall.** The first run on the sandbox, straight after the release build, had a stall of about 3.7 s at the start of its first step (p99 3.55 s, mean 353 ms, as one stall of that length explains). Two repeats of the same command on the same sandbox had none (first-step maximum 16 ms and 30 ms). The harness reported it as it should: requests timed from their scheduled start carried the stall into the tail. Its cause, on the engine, the connector or the machine, was not found. #135's warm-up phase is there for this.


## Dependencies

`hyper` 1 (`client`, `http1`, `http2`), `hyper-util` 0.1 (`tokio`), `http` and `http-body-util`. These are the versions and features `reqwest` already brings, so `Cargo.lock` gains no crate, only four dependency edges. They are needed because `reqwest` pools connections itself: it cannot pin a session to exactly one connection, bind it to a chosen source address, or say how many connections are open. `tokio` gains its `io-util` feature, for the test stub. No other crate is added, and no Python.

## Limits, each for a later ticket when one needs it

- The harness keeps a few kilobytes per session (its connection, token and task). At 500,000 sessions that is a few GiB on the load-generator machine, which spec 02 puts on machines of its own.
- `/proc` is read on Linux only. Elsewhere the limits check and memory are skipped (`memory` is absent).
- A session sends one request at a time on HTTP/2 too. Spec 02 defines a session as one client with one connection. More than one stream per session is not measured.
- The step test leaves out H4's queue depth and wait (server side, from the engine's admission counters once ADR 0020's `crates/admission` exists), H5's balancer and H6's connection bound. #135 adds what it needs.
