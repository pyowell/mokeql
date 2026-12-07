# As built: the upstream baseline on the benchmark workload, end to end and per stage (#9)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#9](https://github.com/pyowell/mokeql/issues/9). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Baseline against upstream"; the stages and budgets of [02 North-star metric and latency budget](../../../spec/02-north-star-and-latency-budget.md). The workload is Paul's choice in [#37](https://github.com/pyowell/mokeql/issues/37): Postgres with a small sample schema.

The results are [`9-upstream-baseline.json`](9-upstream-baseline.json): the harness's report of the whole run, written once without whitespace (`jq -c`, same content). It records the machine, the commits, the workload with every request in full, each run's numbers per request and per stage, and each figure's median across runs with its range and spread (`profiles[].across_runs`). Later baselines go beside it as `<ticket>-<name>.json` with their note.

## What was measured

Three **variants** of the engine on one boat sandbox, side by side, on the same stack:

| Variant | Engine | Tracing |
|---|---|---|
| `upstream` | Stock upstream v3 at the split commit `main` is based on: `4e6f996` in MokeQL's history (upstream's own id `cc07047a`, the commit in `xtask/upstream-base`). Built from `git archive 4e6f996` in a tree of its own, `cargo build --release --locked --bin engine`, with no change. | Nothing sampled |
| `mokeql` | `main` at `726c7b8`: the same upstream base with only the stage spans of [#6](6-stage-spans.md) added. Every commit between `4e6f996` and `726c7b8` that touches the engine's code is #61's; the rest are new crates, tests, benches and docs. Built on the same sandbox with the same toolchain (Rust 1.94.1) and command. | Nothing sampled |
| `mokeql-stages` | The same binary as `mokeql`. | One request in 10 of each query traced, for the stages |

Every engine ran with the same settings: noAuth (`static/auth/noauth_config_v3.json`, role `admin`), `--otlp-endpoint http://127.0.0.1:4317`, and `OTEL_TRACES_SAMPLER=parentbased_always_off` plus the batch exporter's queue settings (`crates/latency-harness/workloads/chinook.json`). So an engine traces only the requests the client marks as sampled; in `upstream` and `mokeql` nothing is marked, and their spans are created unsampled, as in #6's sampling-off comparison. The instrumentation's cost is `mokeql` against `upstream`; the cost of collecting stages is `mokeql-stages` against `mokeql`.

**The workload**, `crates/latency-harness/workloads/chinook.json`: ndc-postgres (`postgres_connector_ndc_v01` of `docker-compose.yaml`, port 8080) on the Chinook data of the `postgres` container. The metadata is the engine's test fixture `models/select_many/permission_filter/relationships/object` with the connector link of `common_metadata/postgres_connector_ndc_v01_schema.json`: four models (Artist, Albums, Tracks, Genres) and six relationships, all on one connector, so relationships are pushed down and each request makes one connector call. Five queries:

| Query | Shape | Rows returned |
|---|---|---|
| `album_by_id` | Point lookup by primary key | 1 |
| `tracks_50` | One model, 50 rows, ordered | 50 |
| `albums_artist_50` | The spec's reference query: one model, 50 rows, one same-connector (object) relationship | 50, each with its artist |
| `artists_albums_tracks` | Two levels of array relationships, 10 artists | 10 artists, their albums and tracks |
| `tracks_by_album` | A filter with a variable, one object relationship | the tracks of one album |

**Profiles**: the engine pinned to core 0 (`one core`) or free on cores 0 to 7 (`all cores`), each at concurrency 1 and 8 (`c1`, `c8`). The client, ndc-postgres and Postgres stay on cores 1 to 7 in every profile (as in [the harness note](5-client-side-latency-harness.md)), so with all cores the engine shares them.

**Runs**: 5 runs of each variant in each profile, 5 s of warm-up and 20 s measured, each on a freshly started engine. A round runs the three variants back to back, in an order that rotates from round to round. 60 runs, 1,631,334 measured requests, **0 errors**.

**Machine**: one boat `large` sandbox, 8 cores, 15 GB, Linux x86_64, Docker 29.7. Dec 7, 2026, 07:40 to 08:05 UTC; `cargo xtask bench` took 27 min 16 s including the release build.

### The command

On a sandbox holding this repository in `/home/user/work` and the upstream tree (`git archive $(tail -1 xtask/upstream-base)`, built with `cargo build --release --locked --bin engine`) in `/home/user/upstream`:

```sh
cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- \
  --variant upstream=/home/user/upstream/target/release \
  --variant mokeql=target/release \
  --variant mokeql-stages=target/release \
  --stages mokeql-stages --stages-one-in 10
```

The engine binary has been `mokeql` since #73 (`cargo xtask bench` builds it under that name); the harness starts `engine` instead in a directory that has no `mokeql`, as in the upstream tree, so the command above still measures both.

The report's `stamp.engine_commit`, `7f31178`, is this branch's harness commit before it was rebased onto `main` (the rebase, `3a397b72b`, has the same harness and engine files; the review fixes after it change no measurement). Its engine code is `726c7b8`'s. One hand-made sandbox ran the builds, the harness's checks and tests, a 3-second dry run and the bench (one boat start), and was deleted afterwards.

## How stages are measured

Upstream has no stage spans and no `Server-Timing`, so the per-stage numbers come from `mokeql-stages`. The harness asks the engine to trace exactly the requests it picks:

1. For one sending in 10 of each query (counted per query, so the round robin cannot line up with the rate and trace one query only), the client adds a W3C `traceparent` with the sampled flag and a trace id it chose. Under `parentbased_always_off` the engine traces those requests and no others.
2. The engine exports their spans to an OTLP/gRPC receiver inside the client process (`crates/latency-harness/src/otlp.rs`), which keeps each span's name, start and end by trace id.
3. After the measured phase the client waits for the last batches, then matches each trace with the request it sent and the latency it measured (`src/stages.rs`).

A stage's time in one request is the sum of its spans' durations in that request's trace:

| Stage (spec 02) | Spans |
|---|---|
| Auth | `authentication_middleware` |
| Parse | `parse` |
| Normalize and validate | `normalize` |
| IR and plan | `generate_ir` + `plan` |
| NDC request build | `build_ndc_request` |
| Connector round trip (with the database) | `send_request` + `read_response_body` |
| Decode connector response | `deserialize_response` |
| Remote joins | `execute_remote_join_query`: none in this workload |
| Assemble and serialize | `process_response` + `assemble_response` + `serialize_response` + `write_response` |

Derived per request: the server total (the `/graphql` root span); **engine overhead**, end to end minus the connector round trip (CONTEXT.md: end-to-end latency minus connector and database time); its server-side part, the root minus the connector round trip; and what lies outside the root span, end to end minus the root. The engine-overhead share is engine overhead over end to end, per request; the tables give its median. It exists only for `mokeql-stages`: upstream has no spans to take the connector time from. The connector round trip is the same work in both engines, so `upstream`'s own engine overhead is its end to end minus about the same connector time.

A trace counts only if it has its root and every span of the stages above but remote joins. All 52,238 sampled requests answered without error, and all 52,238 traces arrived complete. Per query and run that is 155 to 185 traces at c1 and 777 to 987 at c8, so a c1 p99 rests on the 2nd largest of about 170 values in each run.

## Results

Latencies in µs. Each figure is the median of the 5 runs' values; in brackets, the spread between those runs, (largest − smallest) / smallest.

### End to end, all five queries together

| Profile | Variant | p50 | p95 | p99 | Throughput (req/s) |
|---|---|---|---|---|---|
| one core, c1 | `upstream` | 1,970 (19%) | 3,299 (17%) | 3,632 (17%) | 436 (11%) |
| one core, c1 | `mokeql` | 2,067 (19%) | 3,402 (22%) | 3,866 (22%) | 436 (20%) |
| one core, c1 | `mokeql-stages` | 1,995 (22%) | 3,512 (22%) | 3,968 (20%) | 427 (19%) |
| one core, c8 | `upstream` | 3,321 (9%) | 5,097 (6%) | 5,883 (4%) | 2,322 (7%) |
| one core, c8 | `mokeql` | 3,292 (8%) | 5,211 (6%) | 6,030 (4%) | 2,319 (7%) |
| one core, c8 | `mokeql-stages` | 3,521 (11%) | 5,602 (9%) | 7,163 (6%) | 2,140 (9%) |
| all cores, c1 | `upstream` | 2,028 (17%) | 3,473 (14%) | 3,865 (15%) | 422 (12%) |
| all cores, c1 | `mokeql` | 1,984 (11%) | 3,455 (6%) | 3,905 (7%) | 429 (7%) |
| all cores, c1 | `mokeql-stages` | 2,059 (12%) | 3,555 (9%) | 3,964 (9%) | 415 (7%) |
| all cores, c8 | `upstream` | 3,123 (31%) | 5,167 (34%) | 6,310 (37%) | 2,416 (31%) |
| all cores, c8 | `mokeql` | 3,294 (31%) | 5,500 (37%) | 6,798 (43%) | 2,280 (32%) |
| all cores, c8 | `mokeql-stages` | 3,368 (25%) | 5,686 (35%) | 7,076 (47%) | 2,200 (27%) |

### End to end, per query: the baseline

`Upstream` is the baseline every later change is judged against. `MokeQL` (instrumented, unsampled) and `Traced` (`mokeql-stages`, every request of the run, sampled or not) stand beside it so the instrumentation's cost shows.

| Query | Profile | Upstream p50 | p95 | p99 | MokeQL p50 | p99 | Traced p50 | p99 |
|---|---|---|---|---|---|---|---|---|
| `album_by_id` | one core, c1 | 1,431 (23%) | 1,956 (23%) | 2,174 (32%) | 1,536 (24%) | 2,224 (15%) | 1,474 (26%) | 2,285 (18%) |
| `album_by_id` | one core, c8 | 2,749 (9%) | 4,235 (5%) | 4,894 (5%) | 2,695 (9%) | 4,910 (5%) | 2,878 (12%) | 6,198 (12%) |
| `album_by_id` | all cores, c1 | 1,513 (14%) | 1,969 (21%) | 2,200 (25%) | 1,470 (9%) | 2,091 (17%) | 1,539 (8%) | 2,191 (20%) |
| `album_by_id` | all cores, c8 | 2,388 (32%) | 4,093 (43%) | 5,046 (45%) | 2,509 (31%) | 5,328 (53%) | 2,601 (27%) | 5,784 (56%) |
| `tracks_50` | one core, c1 | 1,745 (23%) | 2,301 (19%) | 2,688 (27%) | 1,858 (26%) | 2,698 (16%) | 1,815 (25%) | 2,697 (20%) |
| `tracks_50` | one core, c8 | 2,983 (9%) | 4,485 (7%) | 5,147 (5%) | 2,954 (8%) | 5,291 (4%) | 3,163 (12%) | 6,625 (6%) |
| `tracks_50` | all cores, c1 | 1,824 (13%) | 2,310 (18%) | 2,580 (24%) | 1,842 (6%) | 2,509 (19%) | 1,930 (7%) | 2,647 (14%) |
| `tracks_50` | all cores, c8 | 2,764 (29%) | 4,485 (36%) | 5,515 (39%) | 2,901 (30%) | 5,823 (51%) | 2,995 (26%) | 6,283 (54%) |
| `albums_artist_50` | one core, c1 | 2,959 (26%) | 3,519 (32%) | 3,960 (34%) | 2,981 (42%) | 4,174 (39%) | 3,060 (23%) | 4,395 (19%) |
| `albums_artist_50` | one core, c8 | 3,973 (7%) | 5,573 (6%) | 6,276 (3%) | 3,986 (7%) | 6,500 (4%) | 4,195 (9%) | 7,724 (7%) |
| `albums_artist_50` | all cores, c1 | 3,094 (10%) | 3,770 (14%) | 4,182 (11%) | 3,066 (6%) | 4,154 (9%) | 3,151 (7%) | 4,324 (6%) |
| `albums_artist_50` | all cores, c8 | 3,896 (30%) | 5,749 (34%) | 6,854 (38%) | 4,137 (29%) | 7,457 (44%) | 4,176 (23%) | 7,813 (50%) |
| `artists_albums_tracks` | one core, c1 | 2,933 (11%) | 3,483 (17%) | 3,826 (21%) | 2,946 (21%) | 3,997 (14%) | 2,953 (22%) | 4,175 (24%) |
| `artists_albums_tracks` | one core, c8 | 3,888 (8%) | 5,506 (4%) | 6,192 (4%) | 3,890 (8%) | 6,263 (5%) | 4,097 (11%) | 7,587 (2%) |
| `artists_albums_tracks` | all cores, c1 | 2,987 (12%) | 3,672 (15%) | 4,035 (16%) | 2,929 (7%) | 3,803 (13%) | 3,027 (7%) | 4,064 (12%) |
| `artists_albums_tracks` | all cores, c8 | 3,833 (29%) | 5,667 (35%) | 6,815 (39%) | 4,081 (28%) | 7,404 (47%) | 4,139 (22%) | 7,725 (50%) |
| `tracks_by_album` | one core, c1 | 1,714 (18%) | 2,251 (25%) | 2,498 (31%) | 1,802 (21%) | 2,538 (15%) | 1,742 (23%) | 2,622 (21%) |
| `tracks_by_album` | one core, c8 | 3,018 (9%) | 4,533 (7%) | 5,208 (6%) | 2,972 (7%) | 5,281 (5%) | 3,173 (12%) | 6,517 (8%) |
| `tracks_by_album` | all cores, c1 | 1,852 (16%) | 2,403 (27%) | 2,646 (32%) | 1,744 (11%) | 2,422 (16%) | 1,791 (9%) | 2,473 (24%) |
| `tracks_by_album` | all cores, c8 | 2,599 (32%) | 4,278 (40%) | 5,282 (47%) | 2,680 (31%) | 5,617 (52%) | 2,806 (26%) | 5,902 (53%) |

### What the instrumentation costs

The runs of one round are back to back, so comparing variants within each round takes out the drift between rounds. `mokeql` p50 over `upstream` p50, per round, in percent:

| Profile | Round 1 | 2 | 3 | 4 | 5 | Median |
|---|---|---|---|---|---|---|
| One core, c1 | 100.4 | 110.4 | 97.4 | 103.1 | 101.9 | 101.9 |
| One core, c8 | 98.1 | 94.7 | 109.6 | 100.0 | 98.6 | 98.6 |
| All cores, c1 | 96.1 | 99.8 | 85.3 | 102.8 | 103.3 | 99.8 |
| All cores, c8 | 98.7 | 89.7 | 98.8 | 111.3 | 107.7 | 98.8 |

The added spans, unsampled, cost nothing that shows above this noise: the medians are within 2 % either way, and single rounds range from 15 % below to 11 % above. Tracing one request in 10 (`mokeql-stages` over `mokeql`) costs more, mostly in the tail: median round ratios of 99.2, 102.6, 103.8 and 106.3 % at p50, and up to 19 % at p99 on one core at c8, where exporting spans takes the engine's only core. The sampled requests themselves are a little slower than the rest: at c1 their end-to-end p50 (the stage tables' "End to end" row) is 0 to 15 % above the same query's p50 in `mokeql` (one core: 1,537 against 1,536 µs for `album_by_id`, 1,982 against 1,802 for `tracks_by_album`; all cores: up to 2,000 against 1,744 for `tracks_by_album`), the cost of recording and exporting their spans. The stage figures carry up to that much inflation, most likely in the stages that hold the most spans.

### Per stage, per query

From `mokeql-stages`. Each cell is p50 / p99 (µs), the median across the 5 runs. The last row is the median engine-overhead share, with its spread between runs.

#### `album_by_id`

| Stage | One core, c1 | One core, c8 | All cores, c1 | All cores, c8 |
|---|---|---|---|---|
| Auth | 4.6 / 10.3 | 2.4 / 4.1 | 4.4 / 18.7 | 3.9 / 18.1 |
| Parse | 7.7 / 28.8 | 4.4 / 10.5 | 7.7 / 22.4 | 6.5 / 28.7 |
| Normalize and validate | 17.5 / 55.9 | 10 / 27.5 | 17.8 / 58.1 | 14.9 / 49.4 |
| IR and plan | 54.6 / 109 | 29.2 / 57.7 | 53.6 / 110 | 44.3 / 156 |
| NDC request build | 6.1 / 17.9 | 3.6 / 9.8 | 6 / 15.3 | 5.2 / 23.7 |
| Connector round trip (with DB) | 978 / 1,533 | 1,794 / 3,956 | 1,034 / 1,504 | 1,775 / 4,418 |
| Decode connector response | 5.6 / 27.9 | 3.1 / 5.5 | 5.3 / 16.9 | 4.7 / 21.7 |
| Assemble and serialize | 28.2 / 66.6 | 16 / 38.3 | 26.8 / 79.1 | 25.6 / 76.9 |
| Server total (`/graphql` root) | 1,261 / 1,929 | 1,957 / 4,136 | 1,317 / 1,884 | 2,071 / 5,216 |
| End to end (client) | 1,537 / 2,307 | 2,958 / 6,126 | 1,591 / 2,395 | 2,646 / 6,184 |
| **Engine overhead** (end to end − connector) | 550 / 824 | 1,178 / 3,105 | 569 / 853 | 781 / 2,640 |
| Engine overhead, server side (root − connector) | 276 / 465 | 162 / 250 | 293 / 523 | 279 / 835 |
| Outside the root span (end to end − root) | 268 / 400 | 1,028 / 2,916 | 275 / 418 | 468 / 2,274 |
| Engine-overhead share, p50 | 36.1 % (4%) | 40.3 % (9%) | 36 % (5%) | 30.9 % (5%) |

#### `tracks_50`

| Stage | One core, c1 | One core, c8 | All cores, c1 | All cores, c8 |
|---|---|---|---|---|
| Auth | 4.3 / 10.7 | 2.4 / 4.1 | 4.1 / 13.5 | 4 / 23.2 |
| Parse | 8.1 / 30.5 | 5.3 / 16.3 | 8.2 / 33.3 | 8.1 / 31.4 |
| Normalize and validate | 24.7 / 67.2 | 14.5 / 33.4 | 24.8 / 56.8 | 22.3 / 70.4 |
| IR and plan | 50.6 / 104 | 28.2 / 56.3 | 48.6 / 111 | 41.6 / 119 |
| NDC request build | 7.1 / 23.3 | 4.3 / 12 | 6.8 / 23.9 | 6.4 / 24.3 |
| Connector round trip (with DB) | 1,171 / 1,755 | 1,925 / 4,300 | 1,242 / 1,977 | 1,898 / 4,780 |
| Decode connector response | 69.5 / 131 | 41.5 / 72.7 | 74.8 / 137 | 75.9 / 226 |
| Assemble and serialize | 138 / 252 | 95.5 / 150 | 144 / 296 | 146 / 590 |
| Server total (`/graphql` root) | 1,662 / 2,431 | 2,244 / 4,675 | 1,756 / 2,690 | 2,450 / 5,403 |
| End to end (client) | 1,946 / 2,821 | 3,273 / 6,497 | 2,048 / 3,053 | 3,023 / 6,508 |
| **Engine overhead** (end to end − connector) | 762 / 1,238 | 1,359 / 3,076 | 789 / 1,237 | 1,047 / 2,744 |
| Engine overhead, server side (root − connector) | 478 / 791 | 306 / 447 | 507 / 841 | 516 / 1,359 |
| Outside the root span (end to end − root) | 281 / 454 | 1,055 / 2,699 | 285 / 447 | 488 / 2,109 |
| Engine-overhead share, p50 | 39.7 % (3%) | 41.3 % (5%) | 39.7 % (2%) | 36.2 % (5%) |

#### `albums_artist_50`

| Stage | One core, c1 | One core, c8 | All cores, c1 | All cores, c8 |
|---|---|---|---|---|
| Auth | 4.4 / 10.1 | 2.5 / 4.1 | 4.2 / 10.3 | 4 / 19.6 |
| Parse | 8.8 / 21.1 | 5.6 / 16.2 | 8.7 / 25.2 | 8.6 / 32.2 |
| Normalize and validate | 26.7 / 60.8 | 15.1 / 36.8 | 25.5 / 70.4 | 23.7 / 66.8 |
| IR and plan | 69.6 / 145 | 36 / 66.7 | 64.3 / 139 | 55.5 / 162 |
| NDC request build | 10.8 / 25.9 | 5.9 / 16.2 | 10.1 / 31.3 | 9.1 / 33.8 |
| Connector round trip (with DB) | 2,295 / 3,749 | 2,820 / 5,466 | 2,323 / 3,342 | 2,953 / 5,570 |
| Decode connector response | 116 / 203 | 59.6 / 99.5 | 116 / 210 | 117 / 413 |
| Assemble and serialize | 193 / 371 | 127 / 205 | 189 / 298 | 192 / 644 |
| Server total (`/graphql` root) | 2,919 / 4,562 | 3,194 / 5,899 | 2,997 / 4,076 | 3,635 / 6,274 |
| End to end (client) | 3,232 / 4,940 | 4,288 / 7,759 | 3,303 / 4,436 | 4,229 / 7,585 |
| **Engine overhead** (end to end − connector) | 922 / 1,416 | 1,479 / 3,434 | 906 / 1,367 | 1,186 / 3,021 |
| Engine overhead, server side (root − connector) | 617 / 1,029 | 370 / 549 | 621 / 942 | 620 / 1,514 |
| Outside the root span (end to end − root) | 299 / 467 | 1,120 / 2,966 | 290 / 457 | 505 / 2,301 |
| Engine-overhead share, p50 | 28.8 % (6%) | 34.2 % (6%) | 28 % (5%) | 28.1 % (4%) |

#### `artists_albums_tracks`

| Stage | One core, c1 | One core, c8 | All cores, c1 | All cores, c8 |
|---|---|---|---|---|
| Auth | 4.8 / 14.1 | 2.5 / 4.5 | 4.3 / 9 | 4 / 20.4 |
| Parse | 10.5 / 40.3 | 6.1 / 19.1 | 9.7 / 26 | 9.6 / 33.8 |
| Normalize and validate | 37.4 / 80.8 | 20 / 41.8 | 33.9 / 80.7 | 31.8 / 84.2 |
| IR and plan | 94.2 / 162 | 49.4 / 89.4 | 86 / 166 | 78.4 / 245 |
| NDC request build | 13.2 / 50.1 | 7.4 / 21.7 | 12 / 36.4 | 12 / 40 |
| Connector round trip (with DB) | 2,008 / 2,783 | 2,578 / 5,467 | 2,056 / 2,800 | 2,673 / 5,570 |
| Decode connector response | 151 / 264 | 88.2 / 142 | 156 / 280 | 167 / 531 |
| Assemble and serialize | 325 / 619 | 216 / 353 | 314 / 485 | 329 / 1,055 |
| Server total (`/graphql` root) | 2,852 / 4,093 | 3,087 / 6,054 | 2,887 / 3,766 | 3,591 / 7,008 |
| End to end (client) | 3,141 / 4,548 | 4,186 / 7,980 | 3,202 / 4,250 | 4,215 / 8,016 |
| **Engine overhead** (end to end − connector) | 1,152 / 1,837 | 1,646 / 3,769 | 1,114 / 1,588 | 1,413 / 3,177 |
| Engine overhead, server side (root − connector) | 820 / 1,399 | 505 / 784 | 803 / 1,225 | 838 / 1,910 |
| Outside the root span (end to end − root) | 321 / 472 | 1,150 / 3,027 | 316 / 480 | 519 / 2,205 |
| Engine-overhead share, p50 | 36.5 % (4%) | 38.8 % (7%) | 35.8 % (4%) | 34.7 % (5%) |

#### `tracks_by_album`

| Stage | One core, c1 | One core, c8 | All cores, c1 | All cores, c8 |
|---|---|---|---|---|
| Auth | 4.9 / 12.9 | 2.4 / 5 | 5.5 / 13.4 | 4 / 21 |
| Parse | 9.8 / 31.4 | 5.8 / 18 | 12.2 / 30.4 | 9.1 / 31 |
| Normalize and validate | 31.7 / 70.1 | 17 / 40.7 | 34.5 / 76.9 | 25.8 / 82.2 |
| IR and plan | 86.2 / 149 | 44.2 / 80.7 | 92.8 / 175 | 64.6 / 210 |
| NDC request build | 10.4 / 35.2 | 5.5 / 16.5 | 11.4 / 41.1 | 8.4 / 31.3 |
| Connector round trip (with DB) | 1,251 / 1,820 | 1,896 / 3,808 | 1,254 / 1,737 | 1,959 / 4,390 |
| Decode connector response | 12.7 / 34.5 | 6.7 / 19.1 | 13.6 / 42.7 | 11.4 / 40.7 |
| Assemble and serialize | 42.1 / 91 | 23.3 / 48.5 | 43.3 / 108 | 37.3 / 119 |
| Server total (`/graphql` root) | 1,653 / 2,467 | 2,110 / 3,987 | 1,681 / 2,386 | 2,355 / 5,007 |
| End to end (client) | 1,982 / 2,792 | 3,267 / 6,380 | 2,000 / 2,870 | 2,974 / 5,635 |
| **Engine overhead** (end to end − connector) | 682 / 1,127 | 1,435 / 3,523 | 734 / 1,201 | 868 / 2,638 |
| Engine overhead, server side (root − connector) | 379 / 624 | 211 / 323 | 428 / 694 | 354 / 1,070 |
| Outside the root span (end to end − root) | 304 / 518 | 1,226 / 3,217 | 314 / 463 | 481 / 2,119 |
| Engine-overhead share, p50 | 36.3 % (3%) | 43.6 % (7%) | 37.7 % (3%) | 32.5 % (8%) |

The spread between runs of the stage figures (p50 and p99 of every stage, query and profile, 520 figures) has a median of 23 % and a 90th percentile of 71 %. It is widest at one core, c1 (p50 spreads: median 30 %, largest 47 %) and narrowest at all cores, c8 (median 9 %). The largest, 499 %, is a p99 of a stage of a few µs. Every run's figures are in the JSON.

## What the numbers say

1. **The connector round trip is most of the latency.** At c1 it takes 1.0 to 2.3 ms of the 1.5 to 3.2 ms end to end, 60 to 71 %. It holds ndc-postgres, Postgres and two trips through Docker's published port. MokeQL's own levers on it are phase 3's (connector path), not the engine's.
2. **Engine overhead is 550 to 1,150 µs at p50 at c1, 28 to 40 % of end to end.** The spec's target is ≤ 200 µs p50 and ≤ 1 ms p99. Only part of it is inside the server's root span: 276 to 820 µs (root minus connector).
3. **About 270 to 320 µs at c1 lies outside the root span**, the same for every query. That is the harness's client (reqwest), loopback TCP, hyper's reading of the request head before the root starts, and the flush after it ends. The harness charges this to engine overhead, by the definition. How much of it is the client's own work is not known: calibrating the harness against a server that answers at once would split it off. At one core, c8 it grows to over 1 ms: requests wait for the engine's only core before hyper reads them, which is the engine's queueing.
4. **The named stages do not cover the whole root span.** For the reference query at one core, c1 they add up to 429 µs of the 617 µs the root holds besides the connector; the other ~190 µs fall between spans (middleware, the planning and execution wrappers, query usage analysis, task switches).
5. **What grows with rows is decode and assemble and serialize**: 6 + 28 µs for one row, 116 + 193 µs for the reference query's 50 albums with their artists, 151 + 325 µs for the two-level query. IR and plan take 50 to 95 µs. Parse (8 to 12 µs) and auth (about 5 µs) are small.
6. **Busy is faster per stage.** At one core, c8 most stages take about half their c1 time (IR and plan 29 against 55 µs for `album_by_id`): an engine core that is never idle stays warm, while at c1 it sleeps through every connector call.
7. **The engine is not the bottleneck at c8.** With all cores the engine serves 2,200 to 2,420 req/s, about what it serves on one core (2,140 to 2,320); the connector and Postgres on cores 1 to 7 set the pace.
8. **The noise is large.** End-to-end p50 spreads run from 8 % (one core, c8) to 31 % (all cores, c8). A change of a few percent cannot be told from five runs on one sandbox; compare within rounds on one sandbox, as above, with more runs where the effect is small.

### The reference query against the budget

`albums_artist_50`, one core, c1, p50 / p99 in µs. The budgets are the spec's proposals, to be revised against this baseline.

| Stage | Budget | Measured |
|---|---|---|
| Auth (here noAuth, not JWT) | 10 / 50 | 4.4 / 10.1 |
| Parse | 10 / 30 | 8.8 / 21.1 |
| Normalize and validate | 20 / 80 | 26.7 / 60.8 |
| IR and plan | 30 / 120 | 69.6 / 145 |
| NDC request build | 10 / 40 | 10.8 / 25.9 |
| Connector round trip | 300 / 1,000, minus the database | 2,295 / 3,749, with the database |
| Decode connector response | 20 / 100 | 116 / 203 |
| Remote joins | slowest branch | none in this query |
| Assemble and serialize | 20 / 80 | 193 / 371 |
| Engine overhead, total | ≤ 200 / ≤ 1,000 | 922 / 1,416 end to end; 617 / 1,029 inside the root span |

## Limits

- **One sandbox.** The #6 note saw one sandbox run the same workload twice as slow as another. These absolute numbers are this sandbox's; compare variants measured on one sandbox in one run.
- **noAuth and one role** (`admin`): the auth stage here does not verify a JWT, and no permission filter is applied.
- **No remote joins and no MCP layer**: those two budget rows have no numbers. Stage times sum spans, which would count concurrent connector calls twice; this workload makes one call per request.
- **The connector round trip includes the database.** Splitting them needs the connector's own spans (ndc-postgres exports to the compose file's Jaeger, which is not started).
- **c1 p99 per stage** rests on about 170 traces per query and run.

## Harness changes for this ticket

In `crates/latency-harness`; the module-level account is [As built: variants and stages in the latency harness (#9)](../../0013/as-built/9-variants-and-stages.md), under [ADR 0013](../../0013-latency-harness-is-our-own-rust-load-generator.md). In short:

- `bench --variant NAME=DIR` (repeatable) measures several engine builds on one stack, alternating by round as described above; `--stages NAME` and `--stages-one-in N` mark a variant whose runs report stages. Without `--variant`, `bench` runs as before.
- `run --stages-one-in N [--otlp-listen ADDR]`: the sampling, the OTLP receiver and the stage report (`stages` in each run of the JSON).
- `across_runs` on each profile: every figure's median across runs with its range and spread.
- A workload's engine takes `env`; every engine `bench` starts exports to `127.0.0.1:4317` (the OTLP default port, so a run without stages is unchanged).
- `cargo xtask bench <workload> --repeat N -- <args>` passes the arguments after `--` to `latency-harness bench`.
- The receiver uses `tonic` (with its `server` feature) and `opentelemetry-proto`, at the versions the engine's exporter already brings: `Cargo.lock` gains no crate, only dependency edges.

Offline unit tests cover the stage breakdown and its incomplete traces, the per-query sampling, a gRPC export round trip through the receiver, variant parsing, and the median and spread across runs; `cargo xtask pr` runs them.
