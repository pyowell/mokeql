# As built: persisted queries by hash (#90)

Under [ADR 0019: persisted queries by hash](../../0019-persisted-queries-by-hash.md). Ticket: [#90](https://github.com/pyowell/mokeql/issues/90).

**Verdict.** Built and kept. On `persisted.json`, the 64 KiB pair sent by id is lower than the same request sent as text at p50 and p99 in every one of the 10 runs, on all four profiles: the median ratio is 86 to 92 %, and its worst run is 95.6 %. The short pair shows no cost. Full text shows no rise against `main` beyond the spread (below). The ADR's defaults stand: registration is automatic, by hash only, with no manifest, and traces keep the query text. Its three open questions are still Paul's.

## What was built

| Where | What |
|---|---|
| `crates/tier1-cache/src/persisted.rs` (new) | `Digest` (SHA-256 through `sha2`, and a hex decoder), the persisted-query `Store`, the request `Body` with its lenient `extensions.persistedQuery`, `resolve` (body to the text path, the id path or a `Rejection`), the constant error bodies, and `text_body_for_plugins`. |
| `crates/tier1-cache/src/lib.rs`, `key.rs` | `Tier1Caches` holds the store. `NormalizedKey::for_id`: role, operation name, the 32 digest bytes under their own `BYTES` tag, and the variables. An id-form entry keeps its text (`Arc<str>`) beside the operation, so a hit has the text for the trace without reading the store. |
| `crates/graphql/frontend/src/tier1.rs` | `parse_and_normalize_request`: the id path. `Answer`, so that a `PersistedQueryNotFound` and a GraphQL response both reach the `handle_request` span as before. |
| `graphql-frontend` `query.rs`, `lib.rs` (upstream) | `execute_query_with_caches` takes an optional `Persisted`; `execute_query` and the other callers pass none. |
| `engine` `routes/graphql.rs`, `middleware.rs` (upstream) | `/graphql` decodes `persisted::Body` and resolves it; plugins get the text of an id-only body. |
| `crates/latency-harness` | `"send": "persisted"`, `"pair_of"`, `"query_file"`, registration counts, pair ratios per run and across runs. Workloads `persisted.json`, `persisted-text.json` and `persisted/*.graphql`. |

**The id path.** The `parse` span builds the id-form key and looks it up. On a hit, nothing else runs: no text is decoded, hashed, copied or compared. On a miss, the text comes from the request (an id with text, whose SHA-256 was checked) or from the store, is parsed in the same span, and is normalized in `normalize`. Then the id-form entry is inserted and, for a request that sent its text, the text is registered. A text that fails to parse or normalize is never stored. If the store let a text go while its id-form entries stayed, a hit with text registers it again.

**The store** is a moka `sync` cache, `Digest` to `Arc<str>`, bounded at 16 MiB by a weigher of the text's length + 32 + 288 bytes, with no TTL. Texts above 256 KiB are never stored or cached; such a request with its id runs as text. dhat (`benches/tier1_memory.rs`, `the_store`) filled a store to its bound: 40,329 texts of 128 B took 0.97 of the bound in heap, at 276 heap bytes per entry beyond its text; 3,826 texts of 4 KiB took 1.00, at 293. The overhead was set to 288 after that run, so the bound is now slightly more conservative than measured.

**The protocol's answers** are constant bodies, built before any parse:

| Request | Status | Body |
|---|---|---|
| Unknown id alone | 200 | `{"errors":[{"message":"PersistedQueryNotFound","extensions":{"code":"PERSISTED_QUERY_NOT_FOUND"}}]}` |
| Text whose SHA-256 is not the id | 400 | `provided sha does not match query` |
| `version` other than 1 | 400 | `Unsupported persisted query version` |
| Neither `query` nor the extension | 422 | `Failed to deserialize the JSON body into the target type: missing field `query`` |

A hash that is not 64 hex digits (either case) is an unknown id. Other `extensions` members and odd shapes of the extension are ignored.

**What it changes in ADR 0015.** The tier 1 caches gain a third cache, the store, and the normalized-query cache a second key form: the id form, whose key holds the text's SHA-256 instead of the text. As ADR 0019 argues, a wrong entry would need two texts with the same SHA-256: an entry is inserted only after text checked against its digest has normalized, and the role, operation name and variables stay in the key exactly. ADR 0015's body is not edited.

## Where it differs from the ADR

- **Four upstream files, not three.** `graphql/frontend/src/lib.rs` re-exports the new types; it already had its notice from #85. The upstream lines are about 140, over the ADR's 65 to 95, mostly for `Answer` and the nested `Result` that carries "not found" past `RequestError`.
- **Trace attributes.** For an id alone, `execute_query_internal_with_caches` skips `set_request_metadata_attributes` and `parse_and_normalize_request` sets the same three attributes (`session.role`, `operation_name`, `request.graphql_query`) once it has the text, from the `Arc<str>` with no copy (opentelemetry 0.31 has `From<Arc<str>>`). The ADR proposed changing `set_request_metadata_attributes` instead; this keeps that upstream function as it is. An id that is not found gets the role and operation name, without text.
- **Plugins.** Pre-response plugins decode the request as a `RawRequest` too, which the ADR did not cover: an id-only body would have failed them after it ran. When any plugin is configured, `plugins_middleware` looks up the text first and gives both kinds of plugin the text body. With only pre-response plugins, the request itself still runs by id. A body with the extension is checked before any plugin runs (unknown id, wrong hash, version), so plugins never see a request `/graphql` would refuse. A pre-parse plugin that answers `Continue` without a new request hands on the original body, so an id with its text then registers; one that hands on a new `RawRequest` runs it as text, as the ADR says.
- **The 422 body** keeps axum's wording, `missing field `query``, but is a constant: it no longer ends with axum's `at line 1 column N`.
- **The `off` build** has no store: an id alone is answered "not found", and an id with its text runs as text.
- **No parse cache.** #85 dropped it, so a miss parses the text directly.
- **The byte-for-byte test** (`crates/engine/tests/persisted_queries.rs`) runs offline, in process, against the custom connector, not against chinook on Postgres, so `cargo xtask pr` runs it. Two queries, one with variables, are sent as text, with id and text, and by id (lower- and upper-case hex). Bodies must be equal byte for byte and `Server-Timing` must carry the same stage names. The same file tests the protocol's answers, that the trace of an id request carries its text, and that pre-parse and pre-response plugins get the text.
- **The weakened key** (test 4). As in #85's property test, there is no `#[cfg(test)]` key builder that drops the role: `ids_share_an_entry_only_within_a_role` (2,000 cases) requires that the corpus has cases where the role changes the operation, so an id key without the role would fail them.
- **`query_file`**, a harness field the ADR did not name, lets a request's text live in its own file; the 16 KiB and 64 KiB texts do.

## The benchmark

On one boat `large` sandbox (8 cpus, Linux x86_64), with the ADR's commands: `persisted.json` at `--repeat 10` on the branch, then `persisted-text.json`, `chinook.json` and `variables.json` at `--repeat 10`, `main` against the branch, then a 2-round stage run of `persisted.json` (`--stages-one-in 10`). The branch is this ticket's tree before the review fixes, which touch only the plugin paths and the attributes of a "not found" trace; no workload configures a plugin.

**The pairs** (`90-e2e-persisted.json`). Each cell is the median across the 10 runs of the within-run ratio, id over text, with the lowest and highest run, and how many runs had the id lower.

| Pair | Profile | p50 % (min to max) | Lower | p99 % (min to max) | Lower |
|---|---|---|---:|---|---:|
| 64 KiB | `one-core-c1` | **88.3** (87.1 to 89.3) | 10 | **89.4** (86.6 to 95.6) | 10 |
| 64 KiB | `one-core-c8` | **87.2** (86.6 to 88.0) | 10 | **86.4** (85.3 to 89.3) | 10 |
| 64 KiB | `all-cores-c1` | 88.9 (88.0 to 89.6) | 10 | 90.9 (88.8 to 93.9) | 10 |
| 64 KiB | `all-cores-c8` | 90.5 (90.1 to 90.9) | 10 | 92.1 (91.0 to 95.6) | 10 |
| 16 KiB | `one-core-c1` | 96.8 (96.2 to 97.5) | 10 | 97.4 (94.2 to 101.4) | 8 |
| 16 KiB | `one-core-c8` | 98.1 (97.8 to 98.2) | 10 | 98.3 (97.5 to 100.4) | 8 |
| 16 KiB | `all-cores-c1` | 97.2 (96.4 to 98.0) | 10 | 97.4 (93.8 to 100.3) | 8 |
| 16 KiB | `all-cores-c8` | 98.0 (97.3 to 98.4) | 10 | 98.7 (96.2 to 100.0) | 9 |
| 126 B | `one-core-c1` | 98.4 (97.5 to 99.1) | 10 | 101.1 (95.4 to 106.2) | 3 |
| 126 B | `one-core-c8` | 100.2 (99.4 to 100.7) | 1 | 99.6 (98.6 to 102.4) | 6 |
| 126 B | `all-cores-c1` | 98.9 (98.3 to 99.1) | 10 | 101.1 (98.9 to 104.0) | 1 |
| 126 B | `all-cores-c8` | 100.1 (99.7 to 100.7) | 2 | 99.9 (97.1 to 102.1) | 6 |

- **The 64 KiB pair passes the keep rule.** Its worst run is below 100 % at p50 and p99 on every profile, so the gain is beyond the spread of the ratios. In µs, at `one-core-c1` the id is 597 against 679 at p50 (−82) and 1,245 against 1,388 at p99; at `one-core-c8`, 861 against 988 (−127) and 1,720 against 1,964. That is about twice the ADR's estimate of 47 µs (2.6 %) at c1.
- **The 16 KiB pair** is lower at p50 in every run (2 to 3 %), and at p99 in most.
- **The 126-byte pair costs nothing.** Its ratios sit around 100 %, within ±1 % at p50 and within the ratios' spread at p99.
- **No registrations** in any measure phase: the warmup registered all three texts.
- **Where the time goes** (`90-stages-persisted.json`, `one-core-c1`, p50 of the two rounds): the `parse` span takes about 3 µs by id at every length, against 4, 5.5 and 16 µs for the 126 B, 16 KiB and 64 KiB texts. Most of the rest is before any span: `engine_overhead` (end to end minus the stages) is about 368 µs by id against about 515 µs for the 64 KiB text, which is the body decode and the text's copies the ADR's #81 note measured.

**Full text against `main`** (`90-e2e-persisted-text.json`, `90-e2e-chinook.json`, `90-e2e-variables.json`): all queries together, branch over `main`, the median of 10 runs, with the spread (max − min over median) of `main` and the branch.

| Workload | Profile | p50 % | p50 spread % | p99 % | p99 spread % |
|---|---|---:|---|---:|---|
| `persisted-text` | `one-core-c1` | 98.0 | 240 / 235 | 100.4 | 335 / 327 |
| `persisted-text` | `one-core-c8` | 99.9 | 84 / 102 | 91.1 | 259 / 449 |
| `persisted-text` | `all-cores-c1` | 95.0 | 26 / 29 | 96.4 | 60 / 61 |
| `persisted-text` | `all-cores-c8` | 99.4 | 26 / 15 | 98.5 | 36 / 22 |
| `chinook` | `one-core-c1` | 101.7 | 38 / 40 | 99.5 | 121 / 122 |
| `chinook` | `one-core-c8` | 98.3 | 49 / 19 | 96.4 | 110 / 25 |
| `chinook` | `all-cores-c1` | 97.7 | 50 / 53 | 79.0 | 248 / 214 |
| `chinook` | `all-cores-c8` | 100.8 | 67 / 84 | 102.2 | 130 / 231 |
| `variables` | `one-core-c1` | 90.2 | 43 / 33 | 90.1 | 109 / 116 |
| `variables` | `one-core-c8` | 102.4 | 36 / 41 | 101.5 | 51 / 65 |
| `variables` | `all-cores-c1` | 101.0 | 67 / 20 | 107.1 | 104 / 75 |
| `variables` | `all-cores-c8` | 111.3 | 152 / 88 | 115.4 | 352 / 300 |

No rise is beyond the spread, for all queries together or for any one query (the largest, `variables` `all-cores-c8` `album_by_id` p99, is +18.5 % against spreads of 376 % and 320 %). **But this is a weak check**: the spreads are several times #85's on the same workloads (10 to 38 %), so a small rise could hide in them. The text path changes only in the body type (`persisted::Body`, whose `extensions` are read leniently) and one `Option` check, so no rise is expected there.

**This sandbox was noisy.** A first pass of the three main-against-branch runs (`90-e2e-*-noisy-pass.json`) had p50 spreads up to 313 % and latencies two to three times #85's, with 4 to 8 % CPU steal in `vmstat`. They were run again on the same sandbox, after the first batch, with `vmstat` logging: mean steal was 5.2 % during `persisted-text`, 0.4 % during `chinook` and 1.6 % during `variables`. The tables above are from that second pass. The first pass also shows no rise beyond its spread, and its `variables` `all-cores-c8` branch was lower than `main` (78 %), where the second pass has it higher: noise both ways. The pairs are not affected the same way, because a pair's two requests run interleaved in the same process.

**Tests.** `just test` on the same sandbox: 870 tests run, 870 passed, 6 skipped; no tracked file changed, so no golden file or snapshot changed. After the review fixes, `just test -p engine -p tier1-cache -p graphql-frontend`: 373 passed, among them the new pre-response plugin test and upstream's plugin tests.

**Instruction counts** (`cargo xtask bench-gate`, `iai_*`, against the merge base). The first push failed the gate. `Tier1Caches::run_pending_tasks` also drained the store, +63 % on `housekeeping` with one pending insert; it now drains only the normalized-query cache, as before, and `persisted_size` drains the store. The text-form key had moved its variables into a helper it shares with the id form, about +54 instructions on every `normalize_hit`; it writes them inline again. What is left is the entry's text field, which every text hit now clones and drops: `normalize_hit` +27 instructions (+1.8 to +2.9 %; `select_many_where_variables` −3.8 %), and `normalize_miss_overhead` +31 to +33 (+0.6 to +1.5 %). All 87 gated benchmarks (24 + 1 + 6 + 18 + 38) are within the 3 % limit; nothing in `iai_execute`, `iai_rowset_write`, `iai_metadata_resolve` or `iai_mcp_tools_list` moved beyond it.
