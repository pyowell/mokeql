---
status: proposed
---

# Persisted queries: registered automatically by SHA-256 hash, looked up straight into the normalized-query cache

Persisted queries come in their smallest form. In short:

- **What they save.** With the tier 1 caches on, a request sent by id skips no stage that a text request does not already skip on a hit. What it still saves is the text's own cost: carrying it, decoding it from the JSON body, and hashing and comparing it in the normalized-query key. That cost was measured at about **0.7 µs per KiB of query text** in the engine and on loopback, plus about 0.4 µs per KiB to encode it in the client. That is 0.1 µs for a 257-byte query (chinook's are 59 to 148 bytes), 12 µs at 16 KiB and 47 µs at 64 KiB, against an end-to-end p50 of 1,536 to 2,981 µs at one core, c1. So on loopback the gain shows only for long text.
- **Registration.** Only at run time, by hash, with Apollo's automatic persisted queries protocol (`extensions.persistedQuery.sha256Hash`, version 1). There are no ids shipped with the metadata or in a file beside it. Whether those are wanted, and what they would be called, is a question for Paul. Paul's rule of #27 holds: clients may always send full text, and there is no allowlist mode.
- **Lookup.** An id goes straight to the normalized-query cache. Its key there is the role, the operation name, the 32-byte digest and the variable values. On a miss, the text comes from a new **persisted-query store** (digest to text) and takes the normal parse-and-normalize path. An id the store does not hold gets the protocol's `PersistedQueryNotFound` error, so the client sends it again with its text.
- **Bounds.** The store is one more tier 1 cache in `crates/tier1-cache`: moka, a byte weigher, a 16 MiB bound, no text above 256 KiB, W-TinyLFU admission and no TTL. A text is stored only once its hash has been checked and the request has normalized without error.
- **Wire names.** Only the protocol's own: the request extension, the `PersistedQueryNotFound` error with its code, and Apollo's two 400 messages. MokeQL invents no name, header or span.
- **Upstream diff.** 3 upstream files and about 65 to 95 lines, on top of the seams #85 builds. The rest is MokeQL's own code.
- **Benchmark.** A new `persisted.json` workload sends the same request as text and by id, at 126 B, 16 KiB and 64 KiB of text. It is judged on the 64 KiB pair: p50 and p99 lower by id, beyond the spread. `chinook.json` and `variables.json` must show no rise against `main`. If the 64 KiB pair does not show the gain, this ADR recommends removing persisted queries, so its answer becomes "none". Whether to keep them anyway, for the real-network case, is a question for Paul.

This is a technical decision made on ticket [#81](https://github.com/pyowell/mokeql/issues/81) (Dec 7, 2026), and Paul can overrule it. It is built in [#90](https://github.com/pyowell/mokeql/issues/90), after the parse and normalized-query caches of [#85](https://github.com/pyowell/mokeql/issues/85).

Spec: [03 Request pipeline](../spec/03-request-pipeline.md) (stage 2, and Paul's decision of #27: optional, for speed, never a required allowlist), [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) (the "persisted query" budget row, and slicing by persisted query id), [05 Caching](../spec/05-caching.md), [15 Roadmap](../spec/15-roadmap.md) (phase 1). Decisions it builds on: [ADR 0015](0015-tier-1-caches.md) (the tier 1 caches, their keys and bounds), [ADR 0003](0003-x-mokeql-headers-only.md), [ADR 0010](0010-metadata-may-diverge-from-stock-v3.md), [ADR 0017](0017-revised-latency-budgets.md), and [As built: the upstream baseline](0005/as-built/9-upstream-baseline.md). The code was read at `3b03c5fb6`. One throwaway program measured what an id saves on a boat sandbox: [As built: what a request sent by id saves](0019/as-built/81-what-an-id-saves.md). Nothing in the engine was built or run.

## What a persisted query still saves once the tier 1 caches are on

ADR 0015's normalized-query cache already skips parse and normalize on a hit. Its key holds the text, so a client that repeats a query pays nothing for parsing it. What is left is the cost of the text as bytes, at each place a request carries it:

1. **Client:** the client encodes the text into the JSON body. A real client does this on every request. The harness does it once, up front (`crates/latency-harness/src/load.rs`, `body`).
2. **Wire:** the body crosses the network, and hyper collects it into one buffer (`plugins_middleware`, `engine/src/middleware.rs` line 190).
3. **Decode:** axum's `Json<RawRequest>` decodes the body (`engine/src/routes/graphql.rs`). `RawRequest.query` is an owned `String` (`graphql/lang-graphql/src/http.rs` line 16), so decoding the text means a scan for escapes and a copy.
4. **Span attribute:** `set_request_metadata_attributes` clones the whole text into the `request.graphql_query` attribute (`graphql/frontend/src/query.rs`, the end of the function). The clone is made before the call, so it happens on unsampled requests too.
5. **Normalized-query key:** the key copies the text into its tagged encoding. moka hashes the key and, on a hit, compares it byte for byte (ADR 0015, "Exact keys, no hashes").

An id is a 64-character hex digest in a body of about 185 bytes, whatever the text's length. The [measurement](0019/as-built/81-what-an-id-saves.md) timed each of these steps for text and for id, at five text lengths. It used fragment-heavy, indented query text, as client tooling sends it, and moka 0.12.16 with ADR 0015's key layout. The figures are medians in µs, on one boat `default` sandbox:

| Query text | Body, text / id (bytes) | Decode, text / id | Key and hit, text / id | Span clone | Loopback transfer, extra | **Saved in the engine and on the wire** | Client encode, saved |
|---|---|---|---|---|---|---|---|
| 257 B (near chinook's size) | 347 / 185 | 0.29 / 0.24 | 0.15 / 0.12 | 0.01 | 0 | **0.1** | 0 |
| 1.1 KiB | 1,343 / 185 | 0.93 / 0.26 | 0.28 / 0.12 | 0.04 | 0 | **0.9** | 0.4 |
| 4.1 KiB | 4,680 / 185 | 2.6 / 0.26 | 0.67 / 0.12 | 0.05 | 0.4 | **3.4** | 1.8 |
| 16 KiB | 18,215 / 185 | 8.8 / 0.26 | 2.2 / 0.12 | 0.08 | 1.0 | **12** | 7.0 |
| 64 KiB | 72,143 / 185 | 34 / 0.26 | 8.8 / 0.12 | 0.54 | 4.5 | **47** | 27 |

That comes to about 0.7 µs per KiB in the engine and on the wire, and 0.4 µs per KiB more in a client that encodes per request. Registering a text costs a SHA-256 over it, about 0.38 µs per KiB, once per text and per store eviction.

**What this means for the north star.** At one core, c1, the chinook queries' end-to-end p50 is 1,536 to 2,981 µs (1,802 µs for `tracks_by_album`) ([baseline](0005/as-built/9-upstream-baseline.md#end-to-end-per-query-the-baseline)). An id therefore saves:

- under 0.01 % for chinook-sized text,
- about 0.7 % at 16 KiB,
- about 2.6 % at 64 KiB, the only size here where the gain is likely to clear the noise of a within-run comparison.

At one core, c8, every µs of engine CPU saved also shortens the queue for the engine's only core, so the gain should be larger there. Persisted queries cannot beat the tier 1 caches on loopback for typical client text, which is a few KiB. That is why this ADR proposes the smallest form, and a benchmark that keeps it only if the long-text case shows the gain.

**What loopback does not show.** The north star is client-observed, and a real client's body crosses a real uplink, which the harness's loopback cannot model. The 16 KiB text's 18 KB body takes about 15 ms to send at 10 Mbit/s and 1.5 ms at 100 Mbit/s; the 185-byte id body takes 0.15 ms and 15 µs. A body larger than TCP's initial congestion window (10 segments, about 14 KiB) also needs an extra round trip on a new connection, or on one that Linux has let go idle (`tcp_slow_start_after_idle`). This is arithmetic, not a measurement. It is the strongest reason to build persisted queries, but the harness cannot judge it, so this ADR does not rest the keep-or-drop rule on it.

## Registration

| Option | What it needs | Verdict |
|---|---|---|
| **Automatic, at run time, by hash** (Apollo's automatic persisted queries) | Nothing from operators. Clients that speak the protocol, such as Apollo Client's persisted-queries link, urql's persisted exchange, and others, use it unchanged. | **Chosen.** |
| Ids shipped with the metadata (a new MokeQL kind) or in a file beside it (a manifest) | A file format, a loader, and for a kind, either an open-dds variant or removing the objects before open-dds parses them, since open-dds rejects unknown kinds ([research note 0031](../research/0031-unknown-metadata-kinds.md)). Client tooling must also produce the manifest. | **Not now.** Its file, kind or flag name is user-facing, so whether it is wanted is a question for Paul (below). Nothing in this design blocks it: a manifest would fill the same store at startup. |
| Both | Both of the above. | Waits on the same question. |

Shipped ids would add one thing that run-time registration lacks: the first request of each query after a start would not need its text. But the tier 1 caches start empty on every start anyway ([ADR 0015](0015-tier-1-caches.md#a-new-metadata-version-starts-empty-caches)), so a client's first request costs a parse and a normalize whichever way it registered. The automatic form also adds only one extra round trip per text per store lifetime: an unknown id, then the same request with its text.

**The protocol, as MokeQL implements it.** It follows Apollo's server: `packages/server/src/requestPipeline.ts`, and the client in `src/link/persisted-queries/index.ts`, read on 2026-12-07.

- A request may carry `extensions.persistedQuery = {"version": 1, "sha256Hash": "<hex>"}`, where the hex is the SHA-256 of the query text exactly as sent. `query` may then be left out.
- **Id only.** The engine looks the id up (next section). If the store does not hold it, the response is `PersistedQueryNotFound`.
- **Id and text.** The engine computes the SHA-256 of the text. A mismatch is a 400 error. On a match, the request runs as an id request with its text in hand. Once the request has normalized without error, the text is stored under the digest. This is the order Apollo's server uses: it stores only after parse and validation succeed. So text that does not parse or validate is never stored, and a flood of invalid text cannot fill the store.
- **Text only.** Unchanged from today: the text-form keys of ADR 0015, and nothing is stored. Paul's #27 rule is that clients may always send full text. A text request that also carries `extensions.persistedQuery` is an id-and-text request: today the extension is ignored, and after the build a wrong hash or version gets a 400. Only a client that sends a wrong hash is affected, and that is a client bug the protocol is meant to catch.
- **Neither.** Rejected as today, with status 422 and an error that names the missing field `query`.
- `sha256Hash` is decoded from hex into 32 bytes, in upper or lower case. A value that is not 64 hex characters can never match a digest. So it is handled as an unknown id when the request has no text, and as a mismatch when it has text. This is what Apollo's string comparison does as well.
- GET requests with the id in the URL, the protocol's other use, are out of scope: `/graphql` takes POST only (`engine/src/routes.rs` line 40).

## Lookup: where an id meets the tier 1 caches

```text
text only ──► [normalized, text key: role, op, text, vars] ─hit─────────────────────────────► IR ─► plan ─► execute
                     │ miss ─► [parse cache] ─► normalize ─► insert
id ──────────► [normalized, id key: role, op, digest, vars] ─hit────────────────────────────► (same)
                     │ miss ─► [store: digest → text] ─found─► [parse cache] ─► normalize ─► insert id-form entry
                     │                               └ not found ─► PersistedQueryNotFound (200)
id + text ───► check SHA-256 ─mismatch─► 400
                     └ match ─► as "id", with the text in hand; after normalize succeeds, store the text
```

**An id goes straight to the normalized operation, not to the text.** Going through the text would cost the store lookup plus hashing and comparing the text in the text-form key: 2.2 µs of the 12 saved at 16 KiB, and 8.8 of the 47 at 64 KiB. The id-form key is ADR 0015's normalized key with the 32-byte digest in place of the text, under a type tag of its own, so an id-form key can never equal a text-form key. The value is the same `Arc<Operation>`, plus the text as an `Arc<str>` shared with the store. `request.graphql_query` is then set from that `Arc<str>` with no copy, because `opentelemetry::Value` takes an `Arc<str>` (opentelemetry 0.31, `From<Arc<str>> for Value`). So a trace of an id request looks the same as a trace of the text request.

_Contradicts ADR 0015 (exact keys, no hashes) for the id-form key only, but worth it because the gain at long text is mostly the hashing of the text that the exact key needs._

**This departs from ADR 0015's "exact keys, no hashes" for the id form only, and here is why that is safe.** ADR 0015 rejected digest keys for two reasons. A digest costs a hash on every request, and it carries a collision risk on a path where a collision would serve another role's operation. Neither applies here:

- The client sends the digest, so the engine computes no hash on the request path. It hashes only when registering.
- An id-form entry is inserted only after the text under that digest has been normalized. That text either was checked against the digest in the same request, or came from the store, which holds only checked text.
- The role, the operation name and the variable values are still in the key exactly, so roles never share an entry.

A wrong entry would therefore need two texts with the same SHA-256. That is the assumption the protocol itself rests on. A client cannot plant text under another text's id, because the hash is checked before anything is stored. A client cannot learn whether someone else registered a text without already knowing the text, since the id is its hash.

**Misses.**

- **The id is in the store, but the normalized cache misses** (another role, new variable values, or the entry was evicted). The text comes from the store and takes the parse cache and normalize, then the id-form entry is inserted. This costs a store lookup, about 0.09 µs, on top of a text request's miss.
- **The id is not in the store.** The response is `PersistedQueryNotFound`. The client resends with the text, which registers it.
- **The store evicted a text whose id-form normalized entries are still cached.** Those entries keep serving hits, because a hit never reads the store. The next miss for that id answers `PersistedQueryNotFound`, and the client registers the text again.

## Bounds and abuse

The store is a third cache in ADR 0015's `Tier1Caches`, built with the others in `build_state`. So it belongs to one metadata version and starts empty with it.

| Cache | Key | Value | Weight of an entry | Bound | Not admitted |
|---|---|---|---|---|---|
| Persisted-query store | 32-byte digest | `Arc<str>`, the text | 32 + the text's length + a fixed per-entry overhead (the build measures it with dhat, as ADR 0015 does its ratios) | 16 MiB | Text above 256 KiB (ADR 0015's limit) |

- The rest follows ADR 0015: moka `=0.12.16` (`sync` only), W-TinyLFU admission, no TTL or time-to-idle, plain `get` and then `insert`. Admission matters most here, because any client can register. A flood of new texts, valid or not, cannot push out the ids that are in use.
- Abuse is bounded at every step. Registration needs text that hashes to the id, parses and normalizes for the caller's role. So it costs the attacker a full text request each time, and it costs the engine one SHA-256 more than that request would. The store cannot grow past 16 MiB, whatever arrives. Id-form normalized entries count against the normalized-query cache's own 32 MiB bound, weighted by the text's length, as text-form entries are.
- There is no allowlist mode and no setting that turns full-text requests off (Paul, #27). The store is a tier 1 cache: it holds a pure function of the text, with no data, so it cannot go stale. Like the parse and normalized-query caches, it ignores `MOKEQL_CACHE=off`.
- The 16 MiB bound is a constant, as ADR 0015's bounds are, until Paul says whether operators get a setting for tier 1 bounds (ADR 0015's question 2, which covers this store too).

## Wire names and errors

MokeQL invents no name. It speaks the protocol's own names, which clients match. Apollo Client's link retries on the message `PersistedQueryNotFound` or the code `PERSISTED_QUERY_NOT_FOUND`, and it never reads the HTTP status. Reusing a widely spoken client protocol is a technical choice (#81), so nothing here is a question for Paul.

| Case | Status | Body |
|---|---|---|
| Unknown id, no text | 200 | `{"errors":[{"message":"PersistedQueryNotFound","extensions":{"code":"PERSISTED_QUERY_NOT_FOUND"}}]}` |
| Text does not hash to the id | 400 | `{"errors":[{"message":"provided sha does not match query"}]}` |
| `version` other than 1 | 400 | `{"errors":[{"message":"Unsupported persisted query version"}]}` |
| Neither `query` nor `extensions.persistedQuery` | 422 | As today: an error that names the missing field `query` |

- The bodies are written as constant bytes. Upstream's `GraphQLError` has only `extensions.details` and cannot carry `extensions.code`.
- 200 for "not found" follows the `/graphql` convention that GraphQL errors come back with 200 (the comment in `engine/src/routes/graphql.rs`). It also keeps proxies and client HTTP stacks from treating a normal registration step as a failure.
- The two 400 messages are Apollo's own wording. No client matches them.
- MokeQL never answers `PersistedQueryNotSupported`, because the feature is always on.
- No response header is added, and no new span or `Server-Timing` token. The lookup runs inside whatever span #85 gives the normalized-query lookup, so traces and `Server-Timing` keep their names.

## Pre-parse plugins, explain and `graphql-ws`

- **Pre-parse plugins** decode the body as `RawRequest` (`plugins/pre-parse-plugin/src/execute.rs`, `pre_parse_plugins_handler`), whose `query` is required. So an id-only body would fail there. When pre-parse plugins are configured, `plugins_middleware` resolves an id-only body before calling them. It rewrites the body with the stored text and without the extension, so plugins see the text as they always have, and the request then runs as a text request (with plugins configured, an id saves only the wire bytes). An unknown id is answered with `PersistedQueryNotFound` before any plugin runs. When no pre-parse plugin is configured (the benchmark's case), the middleware does nothing new. A plugin that answers `ContinueWithRequest` hands on a `RawRequest` with no extensions, which then runs as a text request. So with pre-parse plugins configured, an id-and-text request runs as text and is not registered. Its next id-only request is answered "not found" and resolves the same way again, at the cost of one extra round trip each time. That is the price of keeping plugins unchanged.
- **Explain** (`handle_explain_request`) and **`graphql-ws`** keep text only, as they keep the uncached path in ADR 0015. An id sent to them fails as a body without `query` does today.

## Upstream files

New code goes in `crates/tier1-cache` (MokeQL's own), in a `persisted` module:

- `Digest`, and a hex decoder of a few lines, so no `hex` dependency is added.
- The store.
- The request body type: `RawRequest`'s three fields with `query` optional, plus an optional `extensions.persistedQuery`. Other `extensions` members are ignored.
- The resolver, which turns a decoded body into the text path, the id path or an error response.
- The constant error bodies.
- The SHA-256 check, through `sha2`, already a workspace dependency (0.10.9 in the lock).

Its tests are new files too. The upstream edits sit on #85's seams, and each gets its notice ([ADR 0012](0012-patch-list-generated-from-notices-in-files.md)):

| File | Change | Lines (estimate) |
|---|---|---|
| `engine/src/routes/graphql.rs` | `handle_request` decodes `Json<tier1_cache::persisted::Body>` instead of `Json<RawRequest>`, calls the resolver, returns its error response, or passes the text or the id and stored text to `execute_query_with_caches`. | 25 to 35 |
| `graphql/frontend/src/query.rs` | `execute_query_with_caches` (#85) takes an optional digest. With one, it uses the id-form key and, for a registering request, stores the text after normalize succeeds. `set_request_metadata_attributes` takes the text as an `AttributeValue`, so a stored `Arc<str>` is not copied. `execute_query` and its other callers are unchanged. | 25 to 40 |
| `engine/src/middleware.rs` | `plugins_middleware`, in the pre-parse-plugins branch only: an id-only body is resolved to its text, or answered `PersistedQueryNotFound`, before the plugins decode it. | 15 to 20 |

That is 3 upstream files and about 65 to 95 lines. `EngineState` already holds `Tier1Caches` after #85, so `state.rs` and `types.rs` do not change again. If #85 lands its seams under other names, #90 follows the As-built note of #85. The harness changes below are in `crates/latency-harness`, which is MokeQL's own.

## Tests the build adds

All of these run offline unless marked.

1. **Byte for byte** (#90's "Done when"; needs the services). Each chinook request and one `variables.json` request is sent as text and by id. The responses must be equal byte for byte, and the `Server-Timing` stage names must be the same.
2. **The protocol** (unit tests of the resolver):
   - an unknown id gives exactly the "not found" body, with status 200;
   - a mismatched text gives 400 and is not stored;
   - `version: 2` gives 400;
   - a body with neither field gives 422;
   - a hash that is not hex behaves as an unknown id;
   - a valid id with text that fails normalization is not stored, so the next id-only request is "not found".
3. **Bound under a flood.** Many times the bound's worth of distinct valid texts is registered. After moka's pending tasks run, the store's weighted size never passes 16 MiB.
4. **ADR 0015's property test, with ids.**
   - For each generated request, its id-form entry and its text-form entry must both equal the uncached `Operation`.
   - Two roles must never share an id-form entry.
   - Under `#[cfg(test)]`, a weakened id key without the role must make the test fail.
5. **Pre-parse plugin** (an engine plugin test, which needs the services). A plugin configured to receive the query gets the full text for an id-only request.

## The benchmark that judges the build

**The workload.** `crates/latency-harness/workloads/persisted.json` is new. It uses `chinook.json`'s stack (ndc-postgres, noAuth, role admin) and its four profiles. It has six requests, three pairs of the same query sent two ways:

- `tracks_by_album_text` and `tracks_by_album_id`: chinook's `tracks_by_album` text, 126 bytes.
- `tracks_by_album_16k_text` and `tracks_by_album_16k_id`: the same root field, with its selection spread over overlapping named fragments on `Track` (`TrackId_opendd Name AlbumId GenreId Genre { Name } Album { AlbumId Title }`, repeated under new fragment names) until the text is about 16 KiB.
- `tracks_by_album_64k_text` and `tracks_by_album_64k_id`: the same, at about 64 KiB.

Fields with the same name and arguments merge, so both long texts return the same rows. All six use `{"albumId": 3}`. The 64 KiB text is below the 256 KiB admission limit, so every form hits the tier 1 caches after warmup.

**The harness change.** A request gets an optional `"send": "persisted"`:

- The harness computes the SHA-256 of the text once, and sends a body with the extension and without `query`.
- On a `PersistedQueryNotFound` response, it sends the same request once more with the text, which registers it. It counts this as a registration, not an error.
- The report gives registrations per request. The measure phase must have none, because the store holds all three texts after warmup.
- An id request may name its text twin, `"pair_of": "<request name>"`. For each such pair the report gives, per run, the ratio of the id request's p50 and p99 to its twin's, and across runs the median ratio and its spread. Today the report has only each request's own figures and their spread across runs (`crates/latency-harness/src/bench.rs`, `across_runs`), so this is new.
- Offline unit tests cover the body, the retry and the pair ratios.

**The run.** On one boat `large` sandbox, as the baseline did:

- `cargo xtask bench crates/latency-harness/workloads/persisted.json --repeat 10 -- --variant branch=target/release`.
- `main` cannot send ids, so the pairs are compared within each run of the branch. The two requests of a pair run interleaved in the same process, which is the tightest pairing the harness has.
- For full text against `main`: `persisted-text.json` (new: `persisted.json`'s three text requests only, so the long text is compared too), `chinook.json` and `variables.json`, each with `--repeat 10 -- --variant main=<main tree>/target/release --variant branch=target/release`.

| Workload and pair | Profiles | Expected | Judged by |
|---|---|---|---|
| `persisted.json`, 64 KiB pair | `one-core-c1`, `one-core-c8` | **id p50 and p99 lower**, by about 47 µs at c1 (about 2.6 %), more at c8 | The median across rounds of the within-run ratio, id over text: below 100 % beyond the spread of those ratios |
| `persisted.json`, 64 KiB pair | `all-cores-*` | id lower or level | Reported |
| `persisted.json`, 16 KiB pair | All four | id lower by about 12 µs (about 0.7 %), likely inside the spread | Reported, not judged |
| `persisted.json`, 126 B pair | All four | **No change**: an id must never cost more than its text | No rise beyond the spread |
| `persisted-text.json`, `chinook.json`, `variables.json`, main against branch | All four | **No change** for full text | No rise beyond the spread, per query and for all queries together |

**It stays** only if the 64 KiB pair shows id lower at p50 and p99 beyond the spread on both one-core profiles, the short pair shows no cost, and full text shows no rise on any workload. Otherwise persisted queries are removed with their upstream diff, as ADR 0015 removes a cache that does not pay, and #90's note says that on loopback they buy nothing. This is a recommendation, not a rule: whether to keep them for the real-network case is Paul's to say (question 3). The expected gain, about 2.6 % at c1, is close to the noise, and at p99 it may not show at all. So #90 runs at least 10 rounds, and 20 if the pair ratios' spread is wider than the gain. Removal is a likely outcome, and the note should treat it as a result, not a failure.

## Considered options

- **Registration from metadata or a manifest only.** This needs user-facing names and client build tooling, and it brings no speed the automatic form lacks once the caches are warm. It waits on Paul.
- **An id that leads only to the text, which then takes the text-form keys.** This is simpler, with no id-form key, but it gives up the hashing and comparing of the text, which is 18 % of what an id saves at 16 and 64 KiB.
- **Store a parsed `ExecutableDocument` instead of text.** The parse cache already holds the document for a text it has seen. And on an id-form hit, nothing reads the store.
- **A MokeQL-named protocol** (an `x-mokeql-*` header carrying the id). It works with no existing client, and naming it would be Paul's. Apollo's protocol is spoken by the common clients and is a technical choice.
- **A shorter id (blake3, or a truncated hash).** The protocol fixes SHA-256, and clients compute it.
- **Check the hash on every id-and-text request, even when the id is known.** Chosen. It costs a SHA-256 only on the requests that carry text anyway, and it never lets text and id disagree.
- **Return 404 or 400 for an unknown id.** Clients ignore the status. 200 matches `/graphql`'s convention and keeps a normal step from looking like a failure.
- **Persisted queries for explain and `graphql-ws`.** Left out, as ADR 0015 leaves them out of tier 1.
- **None.** This is the right answer if the 64 KiB pair cannot show its gain, and the keep rule above makes it so. It is not chosen up front, because the build is small (3 upstream files) and the real-network case argues for it.

## Consequences

- **Spec 03** names the optimization "persisted queries (id to prebuilt document)". Here the id leads to a normalized operation (on a hit) or to its text (on a miss), not to a stored document. **Spec 02**'s budget row for "persisted query" (5 / 15 µs for parse and normalize together) is met the same way a normalized-query cache hit meets it. Its "stage run of a chinook variant that sends them by id" is `persisted.json`. The spec is Paul's to edit, so this ADR does not change it.
- **Spec 02 slices end-to-end latency by "persisted query id".** The harness slices by request name, and the server adds no attribute for the id. If production slicing by id is wanted, that is a new span attribute name, and naming it is Paul's.
- **ADR 0015** gains a third cache and a second key form for the normalized-query cache, with the departure from exact keys argued above. ADR 0015's body is not edited. #90 notes the change in its As-built note under this ADR.
- **CONTEXT.md** has no entry for persisted queries. #90 adds "Persisted query" (a request sent by the SHA-256 of its text, which the engine looks up) and "Persisted-query store".
- The long-text workload is the only one where persisted queries can show a gain on loopback. A future harness that models a slow uplink could judge the real-network case, which this ADR only argues.
- #90 can be built from this ADR alone. It needs #85's tier 1 caches merged first.

## Questions for Paul

1. **Do you want ids registered ahead of time**, shipped with the metadata (a new MokeQL kind) or in a file beside it (a manifest), as well as the automatic registration this ADR builds? If so, what is the kind or file called, and what is the flag or setting that names it? Until you say, only automatic registration is built.
2. **Should production telemetry slice by persisted query id**, as spec 02's "Sliced by" row says? That needs a span attribute whose name is user-facing. Until you say, traces carry the text as they do today, and no id.
3. **If the 64 KiB pair cannot show its gain on loopback, should persisted queries be removed, as this ADR recommends, or kept for clients on real networks** (where a 16 KiB body costs milliseconds of upload, see "What loopback does not show")? Until you say, #90 follows the recommendation.

## Notes as built

- [As built: what a request sent by id saves](0019/as-built/81-what-an-id-saves.md)
- [As built: persisted queries by hash](0019/as-built/90-persisted-queries-built.md)
