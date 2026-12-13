---
status: proposed
---

# Split large remote joins into two concurrent foreach requests

At one remote join location, a **foreach batch** contains one variable set per distinct left-side key. A **chunk** is a contiguous part of that batch, sent as an ordinary NDC query. A **fan-out limit** bounds how many chunks one location can send at once. It is separate from the [per-connector limit](0020/as-built/213-connector-limits.md) shared across requests.

Keep a single request through 512 distinct keys. Above that threshold, send two balanced halves concurrently and reassemble the RowSets in variable-set order before collecting any nested keys. Two halves bound the total number of extra sends to one per large location, including when the batch grows much larger than the threshold. The [measurements](0027/as-built/233-chunked-fan-out.md) compare this with sending fixed-size chunks four at a time. Both constants are internal and Paul can overrule them.

Each chunk uses the existing plugins, [flight key](0018-request-coalescing-at-the-connector-client.md), connector permits and response limit. A connector or decoding error fails the whole join. A cancelled join drops both waits. A flight with another waiter continues. There is no retry, partial result, result cache or session state.

Two calls can observe different database snapshots during concurrent writes. Like sibling requests, they have no cross-request transaction. Plugins see two requests and must preserve foreach semantics. A connector that cannot run requests concurrently may pay the extra round trip without a latency gain.

[Request pipeline](../spec/03-request-pipeline.md) · [Roadmap](../spec/15-roadmap.md) · [Phase 5 scope](https://github.com/pyowell/mokeql/issues/1) · [Chunk large foreach batches in remote joins](https://github.com/pyowell/mokeql/issues/233)

## Notes as built

- [As built: chunked foreach fan-out](0027/as-built/233-chunked-fan-out.md)
