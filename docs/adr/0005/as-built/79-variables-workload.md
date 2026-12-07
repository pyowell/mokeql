# As built: the variables workload, with drawn variable values and two JWT roles (#79)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#79](https://github.com/pyowell/mokeql/issues/79). It is the workload [ADR 0015: tier 1 caches](../../0015-tier-1-caches.md) measures its caches on, so it is built and baselined first, and each cache ticket only has to compare against it. The harness it extends is described in [ADR 0013](../../0013-latency-harness-is-our-own-rust-load-generator.md) and its as-built notes.

This ticket changes no engine code. Its baseline is `main` measured alone, so it claims no direction of change: **none**.

The results are in [`79-variables-workload.json`](79-variables-workload.json). It is the harness's report of the whole run, written once without whitespace (`jq -c`, same content). It records the machine, the commits, the workload with every request, the seed and the users in full, each run's numbers per request and per stage, and each figure's median across runs with its range and spread.

## Why a new workload

`chinook.json` sends five fixed requests. A cache keyed on the text and the variables would hit on every one of them. ADR 0015's normalized-query cache is keyed on (role, operation name, text, variable values), and its plan cache on (every session variable, OpenDD query). This workload makes both keys hit and miss at rates the workload sets, and it gives the plan cache per-user keys.

## The workload

`crates/latency-harness/workloads/variables.json` uses ndc-postgres (`postgres_connector_ndc_v01`, port 8080) on the Chinook data of the `postgres` container, over `/graphql`. It has the same stack, profiles (one core or all cores, each at c1 and c8), warm-up (5 s) and measured phase (20 s) as `chinook.json`.

**The metadata.** `crates/latency-harness/workloads/variables/metadata.json` is MokeQL's own file. It is the Chinook fixture that `chinook.json` uses (`models/select_many/permission_filter/relationships/object`), with the same four models, six relationships and boolean expressions. All of that fixture's permissions are replaced by two roles. jq generated it from that fixture: the fixture's objects minus its TypePermissions and ModelPermissions, plus the eight below. The connector link is still `common_metadata/postgres_connector_ndc_v01_schema.json`.

| Model | Role `artist` | Role `genre` |
|---|---|---|
| Artist | `ArtistId = x-mokeql-artist-id` | every row |
| Albums | `ArtistId = x-mokeql-artist-id` | every row |
| Tracks | its `Album`'s `ArtistId = x-mokeql-artist-id` (a relationship predicate) | `GenreId = x-mokeql-genre-id` |
| Genres | every row | every row |

Both roles may read every field. The two roles filter differently, and every filter reads a session variable.

**Users and authentication.** There are 16 users. `artist-1` to `artist-8` have the artist ids 1, 2, 8, 22, 50, 58, 90 and 150. `genre-1` to `genre-8` have the genre ids 1 to 8. Every user also has an `x-mokeql-user-id` that no permission reads. That holds for any real deployment too, so a key on every session variable is per user.

Authentication is JWT, with no network call per request. `variables/auth_config.json` holds an HS256 key made for this workload. It is test data, committed as the engine's own JWT tests commit theirs, and it is not a real secret. The claims are under `/claims`: `x-mokeql-default-role`, `x-mokeql-allowed-roles` (the user's role only) and the user's session variables. The harness signs each user's token once at start, from the workload's `users` and `jwt`. A test checks that `jwt` matches the auth config.

**Requests.** Five queries, each with variables:

| Query | Shape | Drawn variables (fixed set) |
|---|---|---|
| `album_by_id` | Point lookup by primary key | `albumId`: 1 to 10 |
| `tracks_by_album` | A filter, `limit`, one object relationship | `albumId`: 1 to 10; `limit`: 100, and a fresh value on 1 sending in 10 |
| `albums_artist` | One model, ordered, one object relationship | `limit`: 10, 20, 30, 40, 50 |
| `tracks_by_genre` | A filter, 50 rows, ordered | `genreId`: 1 to 10 |
| `artist_albums_tracks` | Point lookup, two levels of array relationships | `artistId`: the eight artist users' ids, plus 100 and 200 |

The query mix differs from `chinook.json`'s (no variables there), so per-query numbers are not comparable row by row.

**Draws.** The `n`th sending of request `r` takes its user and each drawn value from a hash (splitmix64) of the seed (79), `r`, `n` and the slot. So the order is fixed by the seed: it is the same in every run and on every engine, whichever worker sends it. Users and values are drawn uniformly and independently.

**Fresh values, so misses never stop.** Fixed sets alone would let a value-keyed cache hit on every request once the warm-up has seen each key. So `tracks_by_album`'s `limit` sends, on exactly every 10th sending, an integer that no other sending of the run sent. Fresh values start at 1000, beyond any album's track count, so the rows are the same as with `limit: 100`, and only the key changes. This is the one place where the workload goes beyond "values from a fixed set". It is how it "makes hits and misses both happen, at rates set by the workload".

**What each role sees.** The filters make many responses empty, which is inherent to per-user row filters over shared value sets. Each artist sees only its own artist, albums and tracks. Album ids 1 to 10 belong to artists 1 to 8, so only `artist-1` (albums 1 and 4), `artist-2` (2 and 3) and `artist-3` (10) get rows from `album_by_id` and `tracks_by_album`. A genre user sees one genre's tracks. The others get `null` or `[]`: valid answers, not errors. This was checked by hand on the stack, with tokens signed with openssl:

- `artist-1` lists albums 1 and 4 only, and tracks of those albums only.
- `artist-1` gets `null` for artist 90.
- `genre-3` gets only genre-3 tracks, all 50 of the first albums, and Iron Maiden with its 21 albums.
- No token gets HTTP 400.

So a query's latency mixes full and empty responses, as a per-user workload does.

## Hit rates the keys would see

These are computed from the workload's lists by `latency-harness hit-rates --workload crates/latency-harness/workloads/variables.json --sendings N`. It replays the draws of run 0 into an unbounded cache that starts empty.

- **(role, text, values)** is the normalized-query cache key: role, operation name, query text and variable values. A request has one text and one operation name.
- **(session variables, query)** is the plan cache key: every session variable, the role among them, and the OpenDD query. Here the query varies only with the values.
- **Keys** is how many keys the fixed sets allow (roles or distinct sessions × the product of the set sizes), or unbounded where fresh values come in.

| Query | Keys, (role, text, values) | Hit rate, first 100 / 1,000 / 10,000 sendings | Keys, (session variables, query) | Hit rate, first 100 / 1,000 / 10,000 | Steady state |
|---|---|---|---|---|---|
| `album_by_id` | 20 | 80 / 98 / 99.8 % | 160 | 28 / 84 / 98.4 % | 100 % |
| `tracks_by_album` | unbounded | 71 / 88 / 89.8 % | unbounded | 19 / 74.1 / 88.4 % | 90 % |
| `albums_artist` | 10 | 90 / 99 / 99.9 % | 80 | 41 / 92 / 99.2 % | 100 % |
| `tracks_by_genre` | 20 | 80 / 98 / 99.8 % | 160 | 21 / 84 / 98.4 % | 100 % |
| `artist_albums_tracks` | 20 | 81 / 98 / 99.8 % | 160 | 21 / 84 / 98.4 % | 100 % |

"Steady state" is the rate once every key of the fixed sets is cached: 1, less the share of fresh sendings (exactly 1 in 10 for `tracks_by_album`). Both keys converge to it. The plan key has 8 times as many keys (16 users against 2 roles), so it gets there more slowly.

**Which rate a run sees.** Each query gets about 1,000 sendings of warm-up at c1 and 5,000 at c8 in this run, and 4,000 to 22,000 measured sendings. So the measured phase of a run on a fresh engine sees almost exactly the steady state. Cache tickets compare two variants, and `bench` then starts a fresh engine for each run. With one variant, as here, the runs of a profile share an engine, and fresh values still never repeat across them: each run's fresh values start `run × 2^24` higher (the harness's hidden `--run-index`).

## The baseline on `main`

### The command

```sh
cargo xtask bench crates/latency-harness/workloads/variables.json --repeat 5 -- \
  --variant main=target/release --stages main --stages-one-in 10
```

It ran on one hand-made boat `large` sandbox (8 cores, Linux x86_64) on Dec 7, 2026, from 09:44 to 09:53 UTC, in 8 min 39 s with the release build already done. The report's `stamp.engine_commit` is `f37772e`, `main` at the time, with `engine_dirty: true`. The changes on top are this ticket's, in the harness and in new workload files only, so the engine binary is `main`'s. The upstream split commit is `4e6f996` (origin id `cc07047a`).

There is one variant with stages, so every run samples one request in 10 per query. Its end-to-end figures therefore include tracing's cost (0 to 15 % at c1 on the #9 baseline). 20 runs, 1,329,012 measured requests, **0 errors**. Every one of the 132,943 sampled traces arrived complete.

### End to end, all five queries together

Latencies are in µs. Each figure is the median of the 5 runs' values; the brackets give the spread between those runs, (largest − smallest) / smallest.

| Profile | p50 | p95 | p99 | Throughput (req/s) |
|---|---|---|---|---|
| one core, c1 | 936.4 (40%) | 1,518 (60%) | 1,985 (64%) | 1,001 (45%) |
| one core, c8 | 1,312 (8%) | 2,255 (9%) | 3,225 (17%) | 5,539 (8%) |
| all cores, c1 | 805.1 (77%) | 1,443 (90%) | 1,840 (108%) | 1,127 (79%) |
| all cores, c8 | 1,349 (19%) | 2,250 (25%) | 2,848 (30%) | 5,539 (20%) |

### End to end, per query

| Query | Profile | p50 | p95 | p99 |
|---|---|---|---|---|
| `album_by_id` | one core, c1 | 702.1 (41%) | 1,113 (60%) | 1,408 (47%) |
| `album_by_id` | one core, c8 | 1,081 (9%) | 1,925 (9%) | 2,751 (18%) |
| `album_by_id` | all cores, c1 | 613.5 (74%) | 967.3 (112%) | 1,260 (139%) |
| `album_by_id` | all cores, c8 | 1,092 (19%) | 1,882 (25%) | 2,431 (31%) |
| `tracks_by_album` | one core, c1 | 947.6 (44%) | 1,427 (58%) | 1,804 (47%) |
| `tracks_by_album` | one core, c8 | 1,360 (9%) | 2,253 (9%) | 3,203 (22%) |
| `tracks_by_album` | all cores, c1 | 858.3 (77%) | 1,463 (98%) | 1,811 (117%) |
| `tracks_by_album` | all cores, c8 | 1,392 (19%) | 2,253 (27%) | 2,865 (32%) |
| `albums_artist` | one core, c1 | 913.2 (35%) | 1,435 (40%) | 1,789 (33%) |
| `albums_artist` | one core, c8 | 1,319 (9%) | 2,226 (9%) | 3,298 (15%) |
| `albums_artist` | all cores, c1 | 891.5 (72%) | 1,461 (85%) | 1,840 (105%) |
| `albums_artist` | all cores, c8 | 1,367 (20%) | 2,196 (24%) | 2,774 (32%) |
| `tracks_by_genre` | one core, c1 | 910.3 (45%) | 1,443 (76%) | 1,873 (76%) |
| `tracks_by_genre` | one core, c8 | 1,291 (8%) | 2,196 (8%) | 3,183 (14%) |
| `tracks_by_genre` | all cores, c1 | 790.8 (79%) | 1,357 (102%) | 1,701 (115%) |
| `tracks_by_genre` | all cores, c8 | 1,323 (19%) | 2,173 (25%) | 2,765 (31%) |
| `artist_albums_tracks` | one core, c1 | 1,134 (45%) | 1,723 (75%) | 2,230 (78%) |
| `artist_albums_tracks` | one core, c8 | 1,503 (8%) | 2,466 (9%) | 3,551 (26%) |
| `artist_albums_tracks` | all cores, c1 | 937.5 (75%) | 1,646 (91%) | 2,042 (118%) |
| `artist_albums_tracks` | all cores, c8 | 1,560 (20%) | 2,475 (26%) | 3,110 (28%) |

### Stages, per query and profile

These are the traced requests, measured as in [#9's note](9-upstream-baseline.md#how-stages-are-measured). Each cell is p50 / p99 in µs, the median across the 5 runs.

- **Auth** is now a JWT check (HS256), not noAuth.
- **IR and plan** is `generate_ir` + `plan`.
- **Connector** is the connector round trip, with the database.
- **Overhead** is engine overhead: end to end − connector.
- **Share** is the median share of engine overhead.

| Query | Profile | Auth | Parse | Normalize | IR and plan | Connector | End to end | Overhead | Share |
|---|---|---|---|---|---|---|---|---|---|
| `album_by_id` | one core, c1 | 22.2 / 56 | 4.2 / 11.8 | 8.6 / 27.6 | 22.4 / 72.5 | 465.4 / 1,019 | 744.6 / 1,420 | 269.7 / 553.2 | 37.6 % |
| `album_by_id` | one core, c8 | 11.7 / 27.8 | 2.4 / 6.3 | 4.9 / 14.2 | 12.2 / 29.2 | 749.1 / 1,840 | 1,114 / 2,856 | 347.9 / 1,421 | 32.2 % |
| `album_by_id` | all cores, c1 | 22.8 / 63.6 | 4.2 / 12.1 | 9.4 / 27.1 | 23.5 / 80.3 | 390.4 / 761.1 | 668.2 / 1,320 | 272.2 / 560.7 | 41.6 % |
| `album_by_id` | all cores, c8 | 19.1 / 59.8 | 3.8 / 11.6 | 8.3 / 25.2 | 20.2 / 70.6 | 757.4 / 1,875 | 1,122 / 2,521 | 333.5 / 965.1 | 30.7 % |
| `tracks_by_album` | one core, c1 | 18.6 / 46.3 | 4.8 / 14.3 | 12.1 / 34.3 | 35.9 / 100.6 | 764.4 / 1,487 | 1,052 / 1,951 | 285 / 652.7 | 27.4 % |
| `tracks_by_album` | one core, c8 | 11.8 / 26.1 | 3.2 / 8.1 | 7 / 18.1 | 19.9 / 42.2 | 997.4 / 2,328 | 1,392 / 3,307 | 379.1 / 1,370 | 27.8 % |
| `tracks_by_album` | all cores, c1 | 19.5 / 64.4 | 5 / 18 | 13.1 / 42.7 | 36.9 / 123.4 | 596.5 / 1,325 | 908.4 / 2,058 | 295.6 / 747.7 | 34.7 % |
| `tracks_by_album` | all cores, c8 | 19.5 / 66.9 | 5 / 15.3 | 11.8 / 36.9 | 31.7 / 91.2 | 1,052 / 2,360 | 1,456 / 3,098 | 368.7 / 1,027 | 26 % |
| `albums_artist` | one core, c1 | 18.8 / 54 | 4.7 / 14.3 | 12.2 / 43.1 | 28.7 / 93.1 | 653.8 / 1,405 | 1,031 / 2,066 | 333.5 / 773.5 | 31.9 % |
| `albums_artist` | one core, c8 | 12.2 / 27.8 | 3.1 / 8.1 | 7 / 18.9 | 16.3 / 35.7 | 933.7 / 2,359 | 1,360 / 3,419 | 400.6 / 1,440 | 30.2 % |
| `albums_artist` | all cores, c1 | 20.1 / 67.8 | 5.2 / 14.8 | 13.6 / 39.6 | 31 / 91.9 | 624.8 / 1,210 | 987.5 / 1,900 | 350.5 / 727.7 | 36.9 % |
| `albums_artist` | all cores, c8 | 19.5 / 52.5 | 4.9 / 14.6 | 12.1 / 41.3 | 26.4 / 79.4 | 958.1 / 2,098 | 1,413 / 2,751 | 422.3 / 1,047 | 30.7 % |
| `tracks_by_genre` | one core, c1 | 18.8 / 53.9 | 5.5 / 15 | 11.9 / 33.5 | 31.7 / 86.4 | 715.2 / 1,478 | 1,012 / 2,072 | 291.7 / 729.7 | 29.4 % |
| `tracks_by_genre` | one core, c8 | 11.8 / 25.8 | 3.5 / 8.6 | 6.9 / 17.9 | 17.2 / 37.5 | 933.8 / 2,144 | 1,327 / 3,509 | 373.5 / 1,523 | 28.7 % |
| `tracks_by_genre` | all cores, c1 | 19.5 / 55.1 | 5.7 / 15.4 | 12.7 / 36.5 | 31.8 / 91.7 | 575.6 / 1,272 | 879 / 1,852 | 296.7 / 620.8 | 35.4 % |
| `tracks_by_genre` | all cores, c8 | 19 / 59.8 | 5.2 / 17.8 | 11.2 / 38.4 | 26.1 / 83.1 | 971.9 / 2,192 | 1,358 / 2,898 | 356.8 / 1,019 | 26.9 % |
| `artist_albums_tracks` | one core, c1 | 18.8 / 51.2 | 4.4 / 12.9 | 13.7 / 39.3 | 45 / 122.7 | 931.7 / 2,023 | 1,265 / 2,550 | 319.9 / 799.5 | 26.2 % |
| `artist_albums_tracks` | one core, c8 | 11.6 / 26.9 | 2.9 / 7.7 | 7.9 / 20.1 | 25.6 / 55.7 | 1,119 / 2,586 | 1,536 / 3,739 | 393.3 / 1,457 | 26.4 % |
| `artist_albums_tracks` | all cores, c1 | 20.3 / 61.9 | 5 / 16.7 | 15.5 / 42 | 48.5 / 137.1 | 656.4 / 1,538 | 1,038 / 2,090 | 334.7 / 785.6 | 35.7 % |
| `artist_albums_tracks` | all cores, c8 | 19.1 / 60.3 | 4.7 / 14.9 | 13.8 / 47 | 41.3 / 127.7 | 1,170 / 2,528 | 1,608 / 3,281 | 404.8 / 1,056 | 25.6 % |

## What the numbers say

1. **What the caches can save is small next to end to end.** For the c1 rows, the stages the tier 1 caches replace take p50 3.8 to 5.7 µs (parse), 8.6 to 15.5 µs (normalize) and 22 to 49 µs (IR and plan). Together that is 35 to 70 µs of 670 to 1,270 µs end to end, at most about 7 %. The rest of engine overhead (270 to 420 µs at p50) lies in other stages and outside the root span, as on #9's baseline.
2. **JWT auth costs about 20 µs at c1** (12 µs at one core, c8), against about 5 µs for noAuth on #9's baseline. It is the largest of the small stages.
3. **This sandbox was faster than #9's.** Its connector round trip for `album_by_id` at one core, c1 was 465 µs, against 978 µs there. Absolute numbers belong to one sandbox; compare variants that ran on the same sandbox in the same run (ADR 0005 and #9's note).
4. **The c1 profiles are noisy on this sandbox.** End-to-end p50 spread 40 % (one core) and 77 % (all cores) across runs; the runs drifted between about 670 and 1,190 µs. c8 spread 8 % and 19 %. A cache ticket that wants to show a change of a few percent should lean on the c8 profiles, or on paired comparisons within each round (as #9 did), with more runs at c1.

## Harness changes for this ticket

These are in `crates/latency-harness`, under [ADR 0013](../../0013-latency-harness-is-our-own-rust-load-generator.md).

| Module | What changed |
|---|---|
| `workload` | New optional fields, all defaulted, so `smoke.json` and `chinook.json` are unchanged:<br>- a workload's `seed`, `users` (name, role, `x-mokeql-*` session variables) and `jwt` (HS256 key and claims namespace);<br>- a request's `draw`, which maps a variable to its `values` and an optional `fresh` (`one_in`, `from`).<br>Checks refuse:<br>- users without `jwt`, and `jwt` without users;<br>- duplicate users, empty roles, and session variables that are not `x-mokeql-*` or that set the role;<br>- empty value sets, `fresh` on more than one variable of a request, `fresh.from` outside 0 to 2^30 − 1, and fixed values that lie among the fresh ones. |
| `draw` (new) | The per-sending draw (user and values from a hash of seed, request, sending and slot), the fresh values, each user's JWT, and `hit_rates`. |
| `load` | Sendings are counted per request across warm-up and the measured phase. A sending that draws gets its body built before the clock starts, so drawing is not timed. Requests that draw nothing still send a body serialized once. |
| `report` | The report's workload records the `seed` and the `users` (not the key). |
| `bench`, `main` | `run --run-index N` (hidden; `bench` passes the run's index, and `--repeat` may be at most 64). `latency-harness hit-rates --workload W --sendings N` (repeatable) prints the hit-rate tables as JSON. |

Dependencies: `jsonwebtoken` (the workspace's version 9, which the engine already uses) and `mokeql-brand`, for the claim and session-variable names. `Cargo.lock` gains no crate, only two dependency edges.

Offline tests (`cargo xtask pr` runs them) cover:

- the draws: fixed by the seed, about even across users and values, fresh on exactly 1 in `one_in` and never repeated across runs, and fitting a GraphQL `Int`;
- the variables set on top of the fixed ones;
- a token that decodes with the key, has the claims, and fails with another key;
- the hit-rate counts;
- the sending's body and `Authorization` header;
- the new workload checks;
- the checked-in workload's JWT settings matching its auth config.

## Limits

- One sandbox, five runs, one variant, with stages on every run (so the end-to-end figures include tracing's cost).
- Fresh values wrap after 2^24 fresh sendings of one request in one run, which is far beyond a 25-second run.
- With the fixed sets as they are, most `artist` sendings of `album_by_id`, `tracks_by_album` and `artist_albums_tracks` return `null` or `[]`. Drawing album ids from the users' own albums would change that; it changes no key count.
