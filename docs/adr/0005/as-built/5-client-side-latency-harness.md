# As built: the client-side end-to-end latency harness

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md); the tool choice is [ADR 0013](../../0013-latency-harness-is-our-own-rust-load-generator.md). Ticket [#5](https://github.com/pyowell/mokeql/issues/5).

## The command

```sh
.github/boat/run cargo xtask bench
```

On a fresh `large` boat sandbox this builds `engine`, `custom-connector` and `latency-harness` in release mode, then `latency-harness bench` starts the stack of `crates/latency-harness/workloads/smoke.json`, runs each of its two profiles twice back to back, stops the stack, and writes the report to `target/bench/smoke.json` and to stdout (the sandbox is deleted afterwards, so the run's log is where the report survives). `cargo xtask bench <workload.json> --repeat N` runs another workload or another number of repeats.

## What it measures

- **Latency** of one request: from just before it is handed to the HTTP client (its first byte) until the last byte of the response body has been read, on the client's monotonic clock. The response check runs after the clock stops.
- **Errors**: a transport failure, a status other than 2xx, a body that is not JSON, or a JSON body with a non-empty `errors` array (GraphQL errors come with status 200). Percentiles are over the successful requests; errors are counted apart, with the first few distinct messages kept.
- **Percentiles**: nearest rank over every sample (`ceil(n × p)`-th smallest), in integer arithmetic so p99.9 of 1,000 samples is the 999th and not the maximum. Offline unit tests in `crates/latency-harness/src/stats.rs`; `cargo xtask pr` runs them.
- **Load**: a closed loop of `concurrency` workers, each sending the workload's requests round robin from a different starting point, after a warm-up whose samples are dropped. HTTP/1.1 keep-alive, one connection per worker, no compression.
- **Profiles** pin the engine with `taskset`: `one` puts it on core 0, `all` lets it use every core. The client, the connectors (`taskset`) and the containers (`docker update --cpuset-cpus`) stay off core 0 in both, so only the engine's share changes. With `all`, the engine therefore shares cores 1 to N−1 with the client, the connectors and the database, and its numbers include that contention, as they would on a single host. The engine is restarted for each profile; the runs of a profile share it.

## The report

One JSON shape for `run` (against an engine already running) and `bench`: the harness version; the workload's name, file, endpoint, requests in full (query, variables, operation name, headers), warm-up and measured phase; the engine commit, whether the worktree had changes on top, and the upstream commit, both as its hash in MokeQL's history (the newest commit with a `V3_GIT_ORIGIN_REV_ID:` line, which every commit of the upstream split has) and as that line's value, upstream's own id (`.github/boat/run` passes all of these, since a sandbox gets the files without their history; neither id is a hasura/graphql-engine hash, which the split rewrites); the sandbox type, core count, OS and architecture; start and end times; and per profile its concurrency, CPU lists, each run (requests, errors, error samples, elapsed time, throughput, min, mean, p50, p95, p99, p99.9 and max in microseconds, overall and per request) and the spread of p50 and p99 between the runs, as (largest − smallest) / smallest.

## The smoke workload

Not the baseline ([#37](https://github.com/pyowell/mokeql/issues/37) settled that as Postgres with a small sample schema): a check that the harness works against the stack of `docker-compose.yaml`. Containers `postgres` (Chinook plus the engine's test tables) and `postgres_connector_ndc_v01` (ndc-postgres at a pinned image tag, port 8080); the custom connector from this repository's release build (port 8102); the engine on the metadata of the test fixture `remote_relationships/remote_in_local/local_array_remote_object/custom_ndc_and_pg_ndc` plus the two connector links of `crates/engine/tests/execute/common_metadata/`, composed the way the engine's tests compose them, with `static/auth/noauth_config_v3.json` (role admin). Three requests: `postgres_authors` (ndc-postgres only), `custom_movies` (custom connector only) and `remote_join` (movies and actors from the custom connector, each actor's favourite author from Postgres). 5 s warm-up, 20 s measured, concurrency 8 in both profiles.

The Postgres requests read the `author` test table rather than a Chinook table: the fixture is the one in the engine's tests that already joins ndc-postgres and the custom connector, and its metadata has no Chinook models. The baseline's own workload is for [#9](https://github.com/pyowell/mokeql/issues/9).

## Two back-to-back runs

`.github/boat/run cargo xtask bench` on Dec 6, 2026: engine commit `a4caa68` (clean worktree; a commit of pull request #52 before its rebase onto main, which changed no harness code), upstream split commit `4e6f996` (origin id `cc07047a`), a fresh `large` sandbox (8 cores, Linux x86_64). Release build 3m15s, bench 1m58s, 357 s from sandbox start to deletion. Every run had **0 errors**.

| Profile | Run | Requests | Throughput | p50 | p95 | p99 | p99.9 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| one core | 1 | 126,960 | 6,348 req/s | 1,167.7 µs | 2,224.7 µs | 2,529.8 µs | 3,163.8 µs |
| one core | 2 | 124,863 | 6,243 req/s | 1,187.3 µs | 2,255.5 µs | 2,568.3 µs | 3,153.2 µs |
| all cores | 1 | 135,256 | 6,762 req/s | 1,091.7 µs | 2,131.5 µs | 2,619.8 µs | 3,416.4 µs |
| all cores | 2 | 138,157 | 6,907 req/s | 1,069.4 µs | 2,091.3 µs | 2,555.0 µs | 3,201.1 µs |

Spread between the two runs, (largest − smallest) / smallest:

| Profile | p50 | p99 |
| --- | --- | --- |
| one core | 1.7 % | 1.5 % |
| all cores | 2.1 % | 2.5 % |

Per request, one core, run 1 (p50 / p99): `custom_movies` 810.2 / 1,475.5 µs, `postgres_authors` 1,068.7 / 1,803.3 µs, `remote_join` 1,809.3 / 2,742.2 µs.

An earlier run on a development sandbox, with the same harness before the review fixes, also had 0 errors but a p50 spread of 22.3 % on all cores (5.8 % on one core); its first all-cores run was the fast one. A spread that size between two runs of one sandbox is what the baseline ([#9](https://github.com/pyowell/mokeql/issues/9)) has to beat before it can call a few percent a change: it should repeat runs more than twice, and on fresh sandboxes, before comparing.
