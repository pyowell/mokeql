---
status: proposed
---

# Latency budgets and system targets revised against the upstream baseline

The stage budgets and system targets of [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) are now set from the baseline that [#9](https://github.com/pyowell/mokeql/issues/9) measured ([As built: the upstream baseline](0005/as-built/9-upstream-baseline.md), the numbers in [`9-upstream-baseline.json`](0005/as-built/9-upstream-baseline.json)). In short:

- **The reference query is `albums_artist_50`** of the benchmark workload (`crates/latency-harness/workloads/chinook.json`), on the engine pinned to one core at concurrency 1 (`one-core-c1`), on a boat `large` sandbox. Every stage budget is a p50 and p99 in µs for that query, measured by the harness's stage run.
- **A stage that a decided change will shrink gets that change's expected result as its budget.** Decode and assemble-and-serialize ([ADR 0014](0014-serialize-straight-from-rowset.md)) and the tier 1 cache hits ([ADR 0015](0015-tier-1-caches.md)).
- **A stage with no decided change gets the baseline, rounded up**, so MokeQL may not get slower there.
- **A row the baseline could not measure keeps its old number**, marked unmeasured, and names the benchmark that will measure it.
- **The engine-overhead budget becomes ≤ 380 µs server side and ≤ 680 µs end to end at p50**, in place of ≤ 200 µs: what the stage budgets add up to, against 617 µs and 922 µs at baseline.
- **`/graphql` end to end gets a target against stock upstream**: the five queries together at most 95 % of upstream's p50 and p99, the reference query at most 92 % at p50, and no query slower. That is the map's destination ("measurably faster") in numbers.

This is a technical decision made on ticket [#10](https://github.com/pyowell/mokeql/issues/10) (Dec 7, 2026), and Paul can overrule it. The spec's tables are changed to match; the proposal they replace is kept [below](#the-old-proposal-as-it-was).

Spec: [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md), [14 Benchmarking plan](../spec/14-benchmarking-plan.md), [15 Roadmap](../spec/15-roadmap.md) (phase 0 is done when "per-stage breakdown published; budgets revised against it"). Under [ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md). Nothing was built or run for this ADR: every number is from #9's run, #8's and #62's notes.

## What the baseline says

The reference query on one core at concurrency 1, p50 / p99 in µs, from `mokeql-stages` (MokeQL's stage spans on the upstream base, one request in 10 traced), median of 5 runs:

| Stage | Baseline | Share of engine overhead, server side (p50) |
|---|---|---|
| Auth (noAuth) | 4.4 / 10.1 | 1 % |
| Parse | 8.8 / 21.1 | 1 % |
| Normalize and validate | 26.7 / 60.8 | 4 % |
| IR and plan | 69.6 / 145 | 11 % |
| NDC request build | 10.8 / 25.9 | 2 % |
| Decode connector response | 116 / 203 | 19 % |
| Assemble and serialize | 193 / 371 | 31 % |
| Between the named stages (root − connector − the stages above) | about 188 at p50 | 30 % |
| **Engine overhead, server side** (root − connector) | **617 / 1,029** | 100 % |
| Outside the root span (end to end − root) | 299 / 467 | |
| **Engine overhead** (end to end − connector) | **922 / 1,416** | |
| Connector round trip, with the database | 2,295 / 3,749 | |

Stock upstream, same run, end to end (no spans, so no stages): the reference query 2,959 / 3,960 µs; all five queries together 1,970 / 3,632 µs on one core at concurrency 1, and 3,321 / 5,883 µs and 2,322 req/s on one core at concurrency 8.

Four things follow:

1. **The old ≤ 200 µs total is three times under what the engine spends today**, server side (617 µs), and 4.6 times end to end (922 µs). About 300 µs of the end-to-end figure is outside the root span (the harness's client, loopback TCP, hyper reading the head and flushing). No engine change reaches it, and how much is the harness's own is not known (#9, open for Paul).
2. **Half the server-side overhead is decode and assemble-and-serialize** (309 of 617 µs), and both grow with rows. ADR 0014 targets exactly these.
3. **Parse, normalize, IR and plan together are 105 µs**, 17 %. The tier 1 caches of ADR 0015 can take most of it, because the workload repeats each query's text.
4. **Auth and parse already meet their old budgets, and NDC request build is at its own (10.8 against 10).** Normalize (27 against 20) and IR and plan (70 against 30) do not, and nothing is decided that makes their miss path faster.

## How each number is set

**One query, one profile.** Budgets are for `albums_artist_50` on `one-core-c1`: the engine on one core with nothing queued, so a stage's time is its own cost. That is the profile #9 compared with the old budget. At concurrency 8 on one core, stages take about half as long (the core stays warm), but 1,120 µs of the end-to-end time is queueing outside the root span, which measures load, not one request. The end-to-end and throughput targets use both one-core profiles.

**Tier 1 hit or miss.** The workload sends the same query text every time, so once the tier 1 caches exist, every request in a steady run hits. The rows for parse, normalize and IR and plan therefore have a miss budget (the path with the caches off, which must not get slower than upstream) and a hit budget. The engine-overhead totals assume hits. "Caches off" is the build-time cargo feature `tier1-cache/off` of ADR 0015, not a user-facing switch.

**Four rules**, applied row by row in the tables below:

1. **A decided change** that targets the stage: the budget is what the change should deliver, about half or a third of the baseline at p50, and at p99 about the baseline's p99 / p50 ratio times that, rounded up. A build ticket that lands the change without meeting the budget says so in its PR.
2. **No decided change**: where the baseline is inside the old budget, the old budget stands; where it is over, or there was none, the budget is the baseline rounded up, p50 to the next 5 µs and p99 to the next 10 µs. MokeQL may not make the stage slower.
3. **No baseline** (JWT auth, the database's share of the connector round trip, remote joins, everything MCP): the old number stays, marked unmeasured, unless the baseline shows it cannot hold. The row names the benchmark that will measure it.
4. **Totals** at p50 are the sum of the stage budgets plus the time between and around the stages, held at baseline because no decided change shrinks it, rounded up to the next 10 µs. At p99 (p99s do not add) they are the p50 total times the baseline's p99 / p50 ratio of the same row, rounded up to the next 50 µs.

**How a budget is checked.** Absolute µs depend on the sandbox (#6's note saw one `large` sandbox run the same workload twice as slow as another). A check runs `cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- --variant base=<baseline build> --variant head=<candidate> --stages base --stages head --stages-one-in 10` on one sandbox, where the baseline build is #9's `mokeql` (`726c7b8`). If `base`'s stage figures are within their run-to-run spread of the published baseline, `head` is compared with the budget in µs. If they are not, the comparison is a ratio: `head ÷ base` must be at most `budget ÷ published baseline`. Each figure is the median across the 5 runs.

**End to end is paired.** Against stock upstream, variants run back to back in each round, and the figure is the median of the per-round ratios, as #9's "What the instrumentation costs" computes them. The same code (MokeQL's spans unsampled against upstream) gave per-round medians of 98.6 to 101.9 % and single rounds from 85 to 111 %, so a target counts as met only when the median ratio meets it **and** at least 4 of 5 rounds are under 100 %.

## The stage budgets

Reference query, one core, concurrency 1, p50 / p99 in µs. "Stage run" is the check command above on the chinook workload.

| Stage | Old proposal | Baseline | Revised budget | Rule and reason | Measured with |
|---|---|---|---|---|---|
| Auth, noAuth | (not proposed) | 4.4 / 10.1 | **5 / 20** | 2: no change planned. | Stage run (chinook is noAuth). |
| Auth, JWT | 10 / 50 | none | **10 / 50**, unmeasured | 3: the workload has no JWT. noAuth's 4.4 µs is the floor. | Stage run of a JWT variant of chinook, not built yet. |
| Parse, tier 1 miss | 10 / 30 | 8.8 / 21.1 | **10 / 30** (holds) | 2: within the old budget. | Stage run, `tier1-cache/off` build. |
| Normalize and validate, tier 1 miss | 20 / 80 | 26.7 / 60.8 | **30 / 80** | 2: p50 raised to the baseline; nothing planned makes the miss path faster. | Stage run, `tier1-cache/off` build. |
| Parse and normalize, normalized-query cache hit or persisted query | 0 | 35.5 at p50, uncached | **5 / 15**, together | 1: ADR 0015's normalized-query cache skips both. A hit still builds the key from the text and looks it up, so the budget is not 0. | Stage run; for persisted queries, a stage run of a variant of chinook that sends them by id (not built). |
| IR and plan, plan-cache miss | 30 / 120 | 69.6 / 145 | **70 / 150** | 2: p50 raised to the baseline. | Stage run, `tier1-cache/off` build. |
| IR and plan, plan-cache hit | plan alone 5 | 69.6 / 145, uncached | **45 / 100** | 1: IR is not cached (ADR 0015). IR is about a quarter of IR and plan by instruction count (#11's benches), about 15 µs here. ADR 0015 keeps the plan cache only if a hit costs at most half of planning's instructions: about 27 µs, if time follows instructions. 45 µs is the two together, rounded up. | Stage run. |
| NDC request build | 10 / 40 | 10.8 / 25.9 | **15 / 40** | 2: p50 just over the old budget, p99 inside it. | Stage run. |
| Connector round trip | 300 / 1,000 minus the database over HTTP; near 0 in-process | 2,295 / 3,749 with the database | **No slower than upstream**; 300 / 1,000 minus the database stays phase 3's target, unmeasured | 3: the connector and database are not the engine's, and the baseline cannot split them. | Stage run (`send_request` + `read_response_body`); the database's share needs ndc-postgres's own spans collected (its compose service exports to Jaeger, not started in the bench), not built yet. |
| Decode connector response | 20 / 100 | 116 / 203 | **60 / 120** | 1: ADR 0014 step 2 (raw leaves, no `Value` per scalar), which waits on its benchmark. Until it lands, the baseline is the budget. | Stage run. |
| Remote joins | slowest branch, not the sum | none (chinook has none) | **slowest branch, not the sum**, unmeasured | 3. | Stage run of `remote_join` in `crates/latency-harness/workloads/smoke.json` (custom connector and Postgres). |
| Assemble and serialize | 20 / 80 | 193 / 371 | **60 / 120** | 1: ADR 0014 step 1 (no `Value` tree, no `from_value` / `to_value` round trips, one pass to bytes). Until it lands, the baseline is the budget. 20 µs would mean about 0.4 µs per row of 50 with its relationship, and #9 saw this stage at 127 µs even on a warm core. | Stage run. |
| MCP layer, its own time (MCP only) | 50 / 250 | none | **20 / 60**, unmeasured | 3, lowered: the layer replaces GraphQL's parse and normalize (35.5 µs at p50 on a miss). At 50 µs, `tools/call` would start behind `/graphql` before planning. "Own time" is the `mcp` span minus its plan, execute and write children (ADR 0016): protocol checks and the argument decode. | Stage run of the MCP twin of `albums_artist_50`, in a workload not built yet (phase 2). |
| **Engine overhead, server side** (root − connector) | ≤ 200 / ≤ 1,000 | 617 / 1,029 | **≤ 380 / ≤ 650** | 4: stage budgets on tier 1 hits (5 + 5 + 45 + 15 + 60 + 60 = 190) plus the 188 between stages, held: 378. p99: 380 × 1,029 / 617 = 634. Assumes the tier 1 caches and ADR 0014 steps 1 and 2. | Stage run. |
| **Engine overhead** (end to end − connector) | (not proposed) | 922 / 1,416 | **≤ 680 / ≤ 1,050** | 4: server side plus the 299 outside the root span, held: 679. p99: 680 × 1,416 / 922 = 1,044. | Stage run. |

The old table's last row named "root minus connector" as its span, so the old ≤ 200 µs compares with the server-side row. CONTEXT.md defines engine overhead from end to end, so that row is added.

## The system targets

| Metric | Old proposal | Baseline it is set from | Revised target | Measured with |
|---|---|---|---|---|
| **`/graphql` end to end against stock upstream** (new) | none | Upstream, one core, c1: all five queries 1,970 / 3,632, reference 2,959 / 3,960; one core, c8: 3,321 / 5,883 and 3,973 / 6,276 | All five chinook queries together: p50 and p99 ≤ 95 % of upstream's. The reference query: p50 ≤ 92 %, p99 ≤ 95 %. No query above 100 %. Each a median of per-round ratios over at least 5 rounds, with at least 4 rounds under 100 %, on `one-core-c1` and `one-core-c8`. | `cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 5 -- --variant upstream=<stock build> --variant mokeql=<candidate>`, boat `large`. |
| **`/graphql` throughput per core** (new) | none | Upstream, one core, c8: 2,322 req/s (7 % spread) | At least upstream's, by the same paired rule. | The same run, `one-core-c8`. |
| End-to-end `tools/call` against the same query on `/graphql` | p50 and p99 no slower than GraphQL | The GraphQL twins: today upstream's numbers in the first row | Unchanged: p50 and p99 no slower, per query, paired within rounds, on `one-core-c1` and `one-core-c8`. Measured ([#104](0017/as-built/104-mcp-twins.md)): met at `one-core-c1`; at `one-core-c8` two pairs are 0.5 to 1.0 % slower, within the spread of the ratios ([#143](https://github.com/pyowell/mokeql/issues/143)). | The chinook queries and their MCP twins in one workload, so they share rounds. The harness takes one endpoint per workload today, so this needs a per-request endpoint (phase 2, not built). Replaces oha and the in-process custom connector: ADR 0013 chose the harness, and #37 chose Postgres. |
| `tools/call` throughput per core | at least the GraphQL req/s for the same query | #9's report has no per-query throughput; the five queries together on `/graphql`, upstream, one core, c8: 2,322 req/s | Unchanged. Measured, met ([#104](0017/as-built/104-mcp-twins.md)). | The same workload, `one-core-c8`. At concurrency 8 the engine's core is close to busy (#9: 1,120 µs queued outside the root), so per-core throughput shows there. |
| `tools/list` time in the `/mcp` root span | p50 ≤ 20 µs, flat as model count grows | No upstream counterpart. The cheapest `/graphql` request today, `album_by_id` on one core at c8, spends 162 µs in the root besides the connector, of which the named stages are 69 | **p50 ≤ 20 µs on `one-core-c8`**, flat in compact mode (50, 500 and 2,000 models within 10 % of each other); per-model mode grows with its bytes. Unmeasured. If the ~90 µs between stages turns out to sit in the shared middleware, 20 µs cannot hold and phase 2 revises it with that number. | The `/mcp` root span of a `tools/list` workload with stages, on the synthetic supergraphs (`cargo xtask supergraphs --permissions light`, 50, 500 and 2,000 models, 10 roles); `iai_mcp_tools_list` (ADR 0016) for the flat instruction count. Not built. |
| `tools/list` throughput per core | ≥ 50,000 req/s | none | Unchanged, unmeasured. It needs a profile with more workers: at concurrency 8 the ~300 µs each request spends outside the root span (client, loopback TCP, hyper) caps it near 27,000 req/s. | The same `tools/list` workload with a new profile, one core at concurrency 64. |
| `tools/list` size | ≤ 2 KB per tool on average | not a latency | Unchanged. | Catalog snapshot test (ADR 0016) on the chinook metadata and the synthetic presets. |
| Catalog build at metadata load (500 models, 10 roles) | ≤ 50 ms and ≤ 10 % of metadata resolve time | Resolve 1.67 to 2.0 s heavy, 454 ms light; `engine::build_state` (GraphQL schema and JSON:API catalog) 41 to 66 ms heavy, 32 ms light (#8, #62) | **≤ 50 ms, and no longer than `build_state` on the same preset**, heavy and light. 10 % of resolve (167 ms heavy) is looser than 50 ms and moves with resolve's own hot spot, so `build_state`, the same kind of per-role build, replaces it. | A criterion bench in `crates/mcp/benches` beside `synthetic-supergraph`'s `metadata_resolve`, on `supergraph-500m-10r.json` and `supergraph-500m-10r-light.json`. Not built. |
| Cold start to first `/mcp` 200 (500 models) | ≤ 500 ms and ≤ 10 % over the stock engine | Stock, parse and resolve plus schema and state: 1 role 29 + 14 ms; 10 roles light 484 + 32 ms; heavy 1.76 to 1.88 s + 41 to 66 ms (#8, #62) | **≤ 10 % over the stock engine's cold start to its first `/graphql` 200 on the same preset**, for 1 role and 10 roles in both shapes. The absolute 500 ms is dropped: the stock engine already misses it at 10 roles (516 ms light, about 1.9 s heavy). | The cold-start harness of spec 14, which starts both binaries on the same preset. Not built; `engine_serves` in release (#8, #62) times MokeQL alone, one run each. |
| Metadata hot reload (500 models, 10 roles) | ≤ 1 s with zero failed requests | Reload is not measured. Stand-in: the stock engine's cold build of the same preset (parse and resolve plus `build_state`, #8 and #62), about 0.52 s light and about 1.9 s heavy | **≤ 1 s on the light preset, ≤ 10 % over the stock build on the heavy one, zero failed requests on both.** The heavy preset cannot reload in 1 s while resolving it takes 1.7 s. | The reload-under-load scenario of spec 14 (phase 4): a role-filtered query on the preset, like `engine_serves`'s, sent by the latency harness throughout a reload. Not built. |
| Added memory (500 models, 10 roles) | ≤ 50 MB RSS over the stock engine | none: the harness records no RSS | Unchanged, unmeasured. | RSS after the same warm-up of both engines (the role-filtered query of `engine_serves` on the heavy and light presets), not built. |
| Allocations per `tools/call` | fewer than the GraphQL path for the same query | none | Unchanged, unmeasured. | dhat on the reference query's MCP and GraphQL twins. Not built. |
| Context search, when enabled | p99 ≤ 200 µs | none | Unchanged, unmeasured (phase 7). | criterion; its workload is defined with the feature (phase 7), none yet. |

## Where the end-to-end percentages come from

If every stage meets its budget, the reference query's engine overhead falls from 922 to 680 µs at p50 (242 µs less) and from 1,416 to 1,050 at p99 (366 less). On upstream's 2,959 / 3,960 µs that is 91.8 % and 90.8 %. The p50 target, 92 %, is that projection; the p99 target, 95 %, leaves room for p99's larger noise.

The same budgets applied to the other queries (their own stages from #9, scaled the way the reference query's are: parse and normalize to 5 µs, IR and plan × 0.65, decode × 0.52, assemble and serialize × 0.31, between stages unchanged) give:

| Query | Upstream p50 | Projected cut | Projected ratio |
|---|---|---|---|
| `album_by_id` | 1,431 | about 61 | 96 % |
| `tracks_50` | 1,745 | about 174 | 90 % |
| `albums_artist_50` | 2,959 | about 244 | 92 % |
| `artists_albums_tracks` | 2,933 | about 372 | 87 % |
| `tracks_by_album` | 1,714 | about 102 | 94 % |

So the five together come to about 92 %, and the target is 95 %. The point lookup gains least (4 %), inside the noise of one round, which is why the per-query floor is "no slower" rather than a cut. These projections put one-core, c1 stage times against upstream's end-to-end times. At one core with concurrency 8 the stages are cheaper but each µs saved also shortens the queue, so the same percentages are a fair target there too.

## The old proposal, as it was

Spec 02 in v0.8, before this ADR:

> Reference query: one model, 50 rows, one same-connector relationship, cache miss, engine and connector on the same host.
>
> | Stage | Budget p50 / p99 | Span |
> |---|---|---|
> | Auth (JWT) | 10 µs / 50 µs | `authentication_middleware` |
> | Parse | 10 µs / 30 µs; 0 for persisted queries | parse (new) |
> | Normalize and validate | 20 µs / 80 µs; 0 on cache hit | normalize (new) |
> | IR and plan | 30 µs / 120 µs; 5 µs on plan-cache hit | `plan` |
> | NDC request build | 10 µs / 40 µs | new |
> | Connector round trip, minus DB | 300 µs / 1 ms over HTTP; near 0 in-process | `execute_query_field_plan` |
> | Decode connector response | 20 µs / 100 µs | new |
> | Remote joins | slowest branch, not the sum | `execute_remote_join_query` |
> | Assemble and serialize | 20 µs / 80 µs | new |
> | MCP layer (MCP only) | 50 µs / 250 µs | mcp (new) |
> | Engine overhead, total | ≤ 200 µs / ≤ 1 ms | root minus connector |
>
> ### Other system targets
>
> | Metric | Proposed target | Measured with |
> |---|---|---|
> | End-to-end tools/call vs the same query on `/graphql` | p50 and p99 no slower than GraphQL | oha, in-process custom connector |
> | tools/list server time | p50 ≤ 20 µs, flat as model count grows | criterion and oha |
> | tools/list size | ≤ 2 KB per tool on average | catalog snapshot test |
> | Catalog build at metadata load (500 models, 10 roles) | ≤ 50 ms and ≤ 10% of metadata resolve time | criterion beside `metadata-resolve/benches` |
> | Cold start to first `/mcp` 200 (500 models) | ≤ 500 ms and ≤ 10% over the stock engine | startup harness |
> | Metadata hot reload (500 models) | ≤ 1 s with zero failed requests | goose, reload under load |
> | Throughput per core, tools/call | at least the GraphQL req/s for the same query | oha, one pinned core |
> | Throughput per core, tools/list | ≥ 50,000 req/s | oha, one pinned core |
> | Added memory (500 models, 10 roles) | ≤ 50 MB RSS over the stock engine | RSS after warm-up |
> | Allocations per tools/call | fewer than the GraphQL path for the same query | dhat |
> | Context search, when enabled | p99 ≤ 200 µs | criterion |
>
> > **Proposed, not measured**: None of these numbers has been measured. Phase 0 benchmarks upstream v3 GraphQL on the same metadata and hardware, and the targets get revised against that baseline before any MCP code lands.

## Considered options

- **Keep ≤ 200 µs.** It needs the server-side overhead cut to a third, or end to end to a fifth with 300 µs of it outside the root span. No decided change gets there, and a budget no planned build can meet does not tell a build ticket whether it did well. It is replaced, not kept as a goal; phase 1's measured numbers are the time to set a lower one.
- **Budgets on one core at concurrency 8.** Stage times there are about half and the end-to-end spread is the narrowest (8 %). But engine overhead there is mostly queueing (1,120 µs outside the root for the reference query), which measures load. The stage budgets stay on concurrency 1; the end-to-end and throughput targets use concurrency 8 too.
- **Budgets as ratios of the baseline only.** Robust to a slow sandbox, but they hide the absolute cost that the spec's readers think in. The budgets are in µs, and the check falls back to ratios against the baseline build when the sandbox differs.
- **Budgets for all five queries.** Five times the numbers for the same levers. The reference query has the stages; the other queries enter through the end-to-end targets.
- **The baseline as every budget** (no regression only). It would commit phase 1 to nothing. ADR 0014 and ADR 0015 each name what they cut; recording the expected result makes a build that misses it visible.
- **Budgets per sandbox type.** Only `large` has numbers; the benchmark workload runs there (#37). Another type gets budgets when it gets a baseline.

## Consequences

- Phase 1 build tickets for ADR 0014 and ADR 0015 report their stages against these budgets with the check above, `726c7b8` as `base`.
- ADR 0015 refers to spec 02's "5 µs on plan-cache hit"; that row is now IR and plan on a plan-cache hit, 40 / 90 µs.
- Benchmarks named here that do not exist yet, each for the phase that needs it: a JWT variant of the chinook workload; the `tier1-cache/off` build (ADR 0015); the database's share of the connector round trip (ndc-postgres's spans collected); a workload of chinook queries and their MCP twins with a per-request endpoint in the harness; a `tools/list` workload with a concurrency-64 profile; the catalog-build criterion bench; the cold-start harness; the reload-under-load scenario; RSS sampling; dhat runs. Spec 14 lists most of these under benchmarks beyond phase 0.
- Spec 02's prose outside the tables still says "the oha and goose harnesses" (item 1) and calls the stage spans a hypothesis (item 3), from before ADR 0013 and #61; the spec index (`docs/spec/README.md`) still calls 02's numbers "proposed, not measured". This ADR leaves those lines to Paul.
- Two glossary gaps for CONTEXT.md, left out of this docs-only change: **Baseline** is "stock upstream v3 GraphQL at a pinned upstream commit", but the stage figures can only come from that code with MokeQL's stage spans added (`726c7b8`), since stock upstream has none; and **engine overhead, server side** (root span minus the connector round trip) is used here and in #9 without an entry.

## Questions for Paul

- **The ≤ 200 µs budget** (open from #9): this ADR replaces it with ≤ 380 µs server side and ≤ 680 µs end to end at p50.
- **What "measurably faster" means in the destination**: here, the five queries together at ≤ 95 % of upstream's p50 and p99, the reference query at ≤ 92 % p50, no query slower, and 4 of 5 rounds under 100 %. That is a reading of Paul's destination, so he may want to set the line himself.
- **Calibrating the harness** (open from #9): the end-to-end overhead budget holds the ~300 µs outside the root span at baseline because nobody knows how much of it is the harness's client. A run against a server that answers at once would split it off and could lower the end-to-end budget.

## Notes as built

- [As built: tools/call against its GraphQL twins, end to end and per stage](0017/as-built/104-mcp-twins.md)
- [As built: tools/call against /graphql at one-core-c8, with the twins in shuffled order](0017/as-built/143-mcp-twins-order.md)
- [As built: the decoded-call cache and the MCP layer's own time](0017/as-built/142-decoded-call-cache.md)
- [As built: tools/list server time on the synthetic supergraphs, compact and per-model mode](0017/as-built/105-tools-list.md)
- [As built: phase 5 measured performance](0017/as-built/238-phase-5-check.md)
- [As built: Phase 5 follow-up batch](0017/as-built/238-followup-batch.md)
