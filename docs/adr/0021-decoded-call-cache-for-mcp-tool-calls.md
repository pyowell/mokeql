---
status: proposed
---

# A tier 1 decoded-call cache for MCP tool calls, in `crates/mcp`, keyed on the argument bytes

`tools/call` gets a fourth tier 1 cache: a tool call's argument bytes to the `DecodedCall` they decode to. In short:

- **What it holds.** `Arc<DecodedCall>`: the `QueryRequest`, the root output shape and how the result is read. The decode is a pure function of the role's compiled tool and the argument bytes, as the normalized query is of the role and the query text ([ADR 0015](0015-tier-1-caches.md)).
- **Key.** Exact: the role's index in the catalog, the tool's index in the role's tools (4 bytes each), then the `params.arguments` bytes as received. No session variable or header is in the key, because the decode reads none, so the sessions of one role share entries.
- **Edges.** Errors are never cached. Command tools are never cached, as ADR 0015 leaves `Command` out of the plan cache. Arguments above 256 KiB are neither looked up nor admitted (ADR 0015's limit on query text).
- **Bounds.** One cache per catalog, so per metadata version: 32 MiB of weighed bytes, moka's W-TinyLFU, no TTL, a plain `get` and then `insert`. The weight is a fixed part, plus a part per key byte, plus a part per field the tool can select (its model's fields and every include's). It is read from the key's length and the tool's tables, never from the value, and an offline test checks it against the heap bytes an entry really adds.
- **Switch.** Always on, like the other tier 1 caches ([ADR 0008](0008-caching-is-opt-in-and-guarded.md), spec 05). The `tier1-cache/off` build turns it off with them.
- **The read.** The body's one pass ([ADR 0016](0016-crates-mcp-shape.md)) now borrows `params.arguments` as raw bytes and looks them up, instead of decoding them with the tool's seed inside the pass. A miss decodes those bytes with the tool's seed.

This is a technical decision made on ticket [#142](https://github.com/pyowell/mokeql/issues/142) (Dec 8, 2026), and Paul can overrule it. It is built in the same ticket; the numbers are in [As built: the decoded-call cache and the MCP layer's own time](0017/as-built/142-decoded-call-cache.md).

Spec: [05 Caching](../spec/05-caching.md) (tier 1), [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md). Decisions it builds on: [ADR 0015](0015-tier-1-caches.md), [ADR 0016](0016-crates-mcp-shape.md), [ADR 0017](0017-revised-latency-budgets.md) ("MCP layer, its own time": 20 / 60 µs).

## Why a cache

[#104](0017/as-built/104-mcp-twins.md) measured the MCP layer's own time for the reference twin at 35.2 / 89.3 µs (p50 / p99, `one-core-c1`), against a budget of 20 / 60. Its largest part is `mcp_decode`, 20.8 / 53.0 µs: the body's one pass, which decodes the arguments into a `QueryRequest`. ADR 0017 says the workload sends the same text every time, so steady runs hit, and engine-overhead totals assume hits; the GraphQL side already skips parse and normalize on a hit. Trimming the decode itself saved under 10 % of its instructions (22,023 to 20,292). A hit skips it: the whole `decode` span of the reference body goes from 29,326 instructions uncached to 9,961 on a hit.

## Where it departs from ADR 0015 and ADR 0016

Each is a technical choice Paul can overrule.

1. **A fourth cache.** ADR 0015 names three (parse, normalized query, plan). This one is the MCP side of the normalized-query cache: the stage it skips turns request text into the engine's query, for one role.
2. **moka outside `tier1-cache`.** ADR 0015 keeps its cache type private to `tier1-cache`. The decoded-call cache holds an `mcp` type, and `tier1-cache` cannot depend on `mcp` (the engine depends on both), so the cache lives in `crates/mcp/src/decoded_calls.rs`, the one file of the crate that names moka. It uses the same moka pin, the same foldhash hasher and the same rules. `mcp` depends on `tier1-cache` for `tier1_cache::ENABLED` only, so that one build switch turns every tier 1 cache off. That adds no crate to `mcp`'s build: `execute` already depends on `lang-graphql` and `graphql-schema`. ADR 0016's dependency list does not name `tier1-cache`, `moka` or `foldhash`; all three were already in `Cargo.lock`.
3. **The weight.** ADR 0015 weighs an entry by its key and its input's length times a measured ratio. The arguments' length alone underweighs a short call that selects many fields (`{}` selects every field), so the weight also counts the fields the tool can select, read from the tool's tables at insert. It walks no value.
4. **The miss overhead.** ADR 0015 keeps a cache when its miss costs at most 10 % of the stage. The decoded-call cache's miss adds about 2,000 instructions to the read (hashing the key twice, the insert, the key's allocation), plus about 400 of moka's bookkeeping, which a later call does: about 12 % of the argument decode, and 8 % of the `decode` span it sits in. The steady workload hits, and a hit saves about two thirds of the span, so it is kept. The iai gate counts the miss path (`read_call::miss`), so that it cannot grow unseen.
5. **The one pass.** ADR 0016 has the body's pass decode the arguments with the tool's seed in the `params.arguments` position, and calls the raw-bytes-then-seed path the fallback, at one extra pass over the arguments. With a cache the raw bytes are the key, so the pass takes them as `&RawValue` and only a miss decodes them: a hit pays one pass over the arguments (the raw scan), a miss two.

## What is unchanged

- The generic path (a body the one pass cannot read, or an `Mcp-Name` the role does not list) decodes uncached, as before.
- Missing or `null` arguments are `{}` on both paths.
- Error results are byte for byte the same: an error is decoded again on every call, from the same bytes, by the same decoder.
