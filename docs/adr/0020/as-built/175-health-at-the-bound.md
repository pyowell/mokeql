# As built: /health answers 503 at the connection bound, and ADR 0020's open questions 4 and 5 resolved (#175)

Under [ADR 0020: session and cache model for high concurrency](../../0020-session-and-cache-model-for-high-concurrency.md), sections 4 and 7 and open questions 4 and 5. Ticket [#175](https://github.com/pyowell/mokeql/issues/175), Paul's decision on [#165](https://github.com/pyowell/mokeql/issues/165) (Dec 9, 2026): `/health` reports that the node is full once it reaches the connection bound. It builds on #165's bound ([as-built note](165-connection-bound.md)) and #164's `503` ([as-built note](164-admission-control.md)).

## What was built

| Part | Where | What it does |
|---|---|---|
| The check | `ConnectionBound::full` in `crates/admission/src/connections.rs` | `open >= max`: one relaxed load. No lock, no allocation, no new setting. |
| `GET /health` | `crates/engine/src/routes/health.rs` (new, MokeQL's own), routed from `routes.rs` in place of upstream's handler | `503` with `Retry-After: 1` and `x-mokeql-overload-reason: connection_bound`, and no body, when the node is full or when the request came on a connection past the bound (the `admission::ConnectionRefused` mark, which the server closes after the answer). Otherwise `200` with no body, as before. It reads the node's bound through `serve::node_bound()`, the same `OnceLock` `/metrics` reads; before the server has made its bound (a router used without `serve`, as in some tests) it answers `200`. |
| The headers | `admission::insert_overload_headers` in `crates/admission/src/layer.rs` | The two headers of every overload `503`, now written in one place for admission's sheds, the bound's `503` and `/health`. |

So, at the bound:

- **On a connection under the bound** (a balancer's kept-alive check), `/health` answers `503` and the connection stays open.
- **On a connection past the bound**, `/health` answers `503` and the connection is closed, as every refused connection is. Before this change it answered `200`.
- **`/metrics`, `/metadata` and `/metadata-hash`** are still answered on either, so a full node can still be read. They and `/health` still take no admission permit.
- **The health check's own connection counts.** A check that opens a new connection to a node with `max - 1` connections open fills it, and is answered `503`: at that moment the node does refuse the next connection.

### Admission control does not change `/health`

A node shedding with `queue_full` or `wait_timeout` still answers `/health` with `200`. ADR 0020 sheds overload per request; taking a node out of rotation for a burst of requests is not what Paul asked for. Only the connection bound, which turns away whole connections, marks the node full.

## ADR 0020 text changed

The changes the ticket listed, two lines Paul asked for on review, and the index line:

- **Open question 4** struck through and resolved in question 9's style: the reason header `x-mokeql-overload-reason` and `/mcp`'s `-32001` (#164).
- **Open question 5** struck through and resolved: `--max-connections` / `MOKEQL_MAX_CONNECTIONS` (#165), and L, Q and W's `--max-in-flight`, `--max-queued`, `--max-queue-wait-ms` with `MOKEQL_MAX_IN_FLIGHT`, `MOKEQL_MAX_QUEUED`, `MOKEQL_MAX_QUEUE_WAIT_MS` (#173). Its "Until then they are constants" is replaced by the settings as built, and Paul's #173 decisions (Dec 9, 2026) are recorded there: L = 256 stays the default, tuned per deployment with the flags; admitted p99 under overload is judged against the connector's own p99, not single-user p99; no separate run for L = 96 or 128.
- **Section 7 has no line matching "Until then they are constants"**, so nothing there changed. Two such lines elsewhere were changed at Paul's request, with the wording this note first proposed:
  - **The decision summary, "Admission control":** "Proposed: L = 256, Q = 512, W = 10 ms, constants until the load test tunes them" now reads "L = 256, Q = 512, W = 10 ms by default, set with `--max-in-flight`, `--max-queued` and `--max-queue-wait-ms` (open question 5)."
  - **"Consequences", "Settings":** "L, Q, W, the connection bound, the timeouts and P start as constants. Their operator-facing names are Paul's (below), as with ADR 0015's bounds" now reads "L, Q, W and the connection bound are settings (`--max-in-flight`, `--max-queued`, `--max-queue-wait-ms`, `--max-connections` and their `MOKEQL_` environment variables; open question 5). The timeouts and P are constants."
- **Section 4's keep-alive idle timeout** is 600 s, with #167's proposed wording ([as-built note](167-memory-per-session.md)).

## Tests

- `crates/admission/src/connections.rs`: the node is full exactly while `max` connections hold a slot; a refused connection takes none; a closed one frees it.
- `crates/engine/src/routes/health.rs`: `200` below the bound and before a bound is made; `503` with `Retry-After: 1`, `connection_bound` and no body at the bound and on a refused connection.
- `crates/engine/src/admission_control.rs`, through a real `Router` and the real `/health` handler: on a request marked `ConnectionRefused`, `/health` gets the `503` while `/metrics`, `/metadata` and `/metadata-hash` are served; **a node shedding by admission (`queue_full`) still answers `/health` with `200`**, below its bound.
- `crates/engine/src/serve.rs`, through a real listener and the serve loop: past the bound, `/metrics` is served and `/health` gets the `503`, each connection then closed.
- `crates/engine/tests/connection_bound.rs`, the `mokeql` binary with `--max-connections 2`: **`/health` is `200` on the first connection, `503` on both once the second connects (each kept open), and `503` on a third past the bound, which is closed**; **`/metrics` answers at the bound** on a held connection and on one past it; `/health` is `200` again once a connection closes.

No measurement run: the change is behaviour only, and `/health` is off the request path the benchmarks measure.

## Changed expectations

Each follows from Paul's decision; none was weakened.

- `admission_control::tests::a_request_past_the_connection_bound_gets_the_503_of_its_route`: `/health` on a refused connection was `200`, now `503` with `connection_bound`. The test's router now routes the real `/health` handler, and also checks that `/metrics` and the metadata routes are served.
- `serve::tests::an_exempt_path_past_the_bound_is_served_then_closed` is now `past_the_bound_metrics_is_served_and_health_says_full_then_closed`: `/health` past the bound was `200`, now `503`; `/metrics` takes its place as the exempt path that is served. The test routes use the real `/health` handler.
- `connection_bound.rs`, `a_bound_of_one`: with a bound of 1, the first connection fills the node, so its `/health` was `200` and is now `503` with `connection_bound`; the test now waits for any answer instead of a `200`, and checks that the held connection is still answered.

## Proposed wording (spec 02 and the rest of ADR 0020 left as they are)

- **ADR 0020 section 7, "What is exempt":** "The health route, `/metrics` and the metadata routes take no permit and are never shed. The health route answers `503` with `connection_bound` while the node is at its connection bound (section 4), and only then."
- **ADR 0020 section 7, "Observability":** its "Whether the `503` also names its reason in an `x-mokeql-*` response header is a naming question (below), so the build adds none" predates #164; it could read "The `503` names its reason in `x-mokeql-overload-reason` (open question 4)."
- **Spec 02's H6** wording is #176's.
