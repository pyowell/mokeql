# As built: chunked foreach fan-out (#233)

Part of [ADR 0027](../../0027-chunked-foreach-fan-out.md).

## Order and lifetime

The [workspace pins](../../../../Cargo.toml) select the NDC specification tags
v0.1.7 and v0.2.12. In both trees, `specification/src/specification/queries/variables.md`
requires one RowSet per variable set. Version 0.2 states the order explicitly.
In 0.1 the [reference implementation identified by the lockfile](../../../../Cargo.lock)
appends in request order (`ndc-reference/bin/reference/main.rs`, lines 694–710).

At 512 distinct keys or fewer, keep the original hash set and iteration order,
one query and no extra future allocation. Map variables straight to the NDC
version's wire type, avoiding an intermediate map and its clone. The two
versions have separate byte fixtures for a single key. Multiple keys can
already have different iteration orders on main.

After the 513th distinct key, a direct single-column join rereads the left
rows into an insertion-ordered set. It stores the variable name and type once
and gives identical inputs a stable order so they can
[share a flight](../../0018-request-coalescing-at-the-connector-client.md).
Composite keys, local relationship paths and command values keep the original
variable maps. They can still coalesce whenever the serialized requests match.
Both representations split by index. The writer looks up each left row by
its full key, so repeated left rows retain their positions.

The two requests run on the caller's task. In futures 0.3.32,
[`try_join!`](https://docs.rs/futures/0.3.32/futures/macro.try_join.html)
returns a tuple in argument order and exits on the first observed error.
Each half must return its exact RowSet count. Otherwise a missing row could
move a later result to the wrong key. Dropping the join drops both waits.
The last waiter releases the permit. Cancellation cannot undo database work
already received. The existing sibling error order stays intact.

Raw leaves hold offsets into one response body. Splice the two validated JSON
arrays at their outer brackets and index the resulting bytes once. If either
chunk required typed decoding, decode both as typed, as the unchunked client
would. Otherwise an escaped string in one half could keep its original spelling
while the other half emitted the decoded value. Nested joins see all rows
together, so keys repeated across halves are deduplicated once.

## Session and memory bounds

There are no session keys, stored results, background tasks or idle-session
allocations. Key storage scales with distinct keys. The initial set is dropped
before collecting the compact column. Each large location holds two sends
regardless of key count, each with its own query plan and half the variables.
At most 64 sends per connector URL can hold permits on a node, shared across
all requests and sibling locations. An admitted request can still wait for slots.

The NDC client enforces its limit on each body. Before merging, check the combined
array against the same limit. For a typed reply its original bytes are unavailable,
so measure its compact representation one RowSet at a time. Raw replies drop their
old row indexes before the combined decode. Two input bodies and the merged
buffer can overlap briefly. Decoded rows, key storage and HTTP buffers are extra.

At the [spec 02](../../../spec/02-north-star-and-latency-budget.md) floor of
5,000 requests/s per node, if every request made two independent sends to one
URL, 64 slots would allow 6.4 ms mean occupancy per send before saturation,
excluding roots and siblings. Coalescing can reduce demand. The fleet mix has
no large foreach join. The design adds no connection state or affinity.
H1–H6, 500,000-session latency, overload recovery, RSS, kernel memory and
per-session growth remain unmeasured. No fleet or full performance run was made.

## Choosing the split

All trials used a large boat sandbox with one engine core. In four exploratory
rounds with 10,000 keys and one client, median run p50/p99 in ms was
66.19/96.16 on main, 36.37/45.23 for 512-key chunks with four in flight
and 49.81/62.59 for two balanced halves. At eight clients, paired p50/p99
increased 17.2%/2.9% with four in flight and 0.8%/5.0% with two.
Prefer two sends to twenty. At 513 keys in a separate four-round
trial, two sends reduced paired p50 by 16.4% and p99 by 9.2% at one client.
These short trials informed the defaults. They used earlier implementations
and do not measure the final code. Sorting keys to stabilize requests still
cost 18.5% at p50 and 4.6% at p99 with eight clients and 10,000 keys,
motivating the compact column.
