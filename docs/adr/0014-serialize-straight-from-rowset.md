---
status: proposed
---

# Responses are written straight from `RowSet` to bytes by a shared writer, in two steps, buffered, with serde_json until a benchmark says otherwise

A response leaves the engine through one module, `crates/rowset-writer` (new, MokeQL's own), that walks the connector's `ndc_models::RowSet`s against an **output shape** compiled by the frontend and writes JSON bytes in one pass. The GraphQL frontend and the MCP frontend each compile their own output shape and share the writer. It lands in two steps. Step 1 changes the frontends, `lang-graphql` and one serde_json feature flag: no `IndexMap<Alias, serde_json::Value>` tree, no `serde_json::from_value` round trips, and `execute` is left as it is. Step 2 decodes connector bytes with raw leaves (each leaf the byte range of its value in the buffered connector body), so most column values pass from the connector's bytes to the response's bytes untouched. It changes `execute`, and it waits for a benchmark to show it pays. The body stays buffered, with a `Content-Length`; streaming waits for the conditions below. serde_json stays the JSON library; sonic-rs or simd-json come in only through the benchmark named below. A technical decision made on ticket [#26](https://github.com/pyowell/mokeql/issues/26) (Dec 6, 2026); Paul can overrule it.

Spec: [03 Request pipeline](../spec/03-request-pipeline.md) (stages 6, 8 and 9), [10 MCP frontend design](../spec/10-mcp-frontend.md) ("Design for speed", item 4), [02 North-star metric and latency budget](../spec/02-north-star-and-latency-budget.md) ("Assemble and serialize", 20 µs / 80 µs, proposed), [14 Benchmarking plan](../spec/14-benchmarking-plan.md).

## What happens today

Read on the code at `1cd7a2c2e`. A query result takes these forms on its way out:

1. **Connector bytes.** `execute/src/ndc/client.rs` buffers the whole body and decodes it with `response.json()` or `serde_json::from_slice` (lines 688, 746, 773) into `ndc_models::QueryResponse`.
2. **`ndc_models::RowSet`.** Its rows are `IndexMap<FieldName, RowFieldValue>`, and `RowFieldValue` is a `serde_json::Value`. A nested relationship's rows sit inside that `Value` as an untyped `{"rows": [...], "aggregates": ...}` object.
3. **Remote joins** (`execute/src/execute/remote_joins/join.rs`) put the right-hand `RowSet`s into the left-hand rows by `serde_json::to_value` (line 183) and, for joins below the top level, a `from_value` / `to_value` round trip of the enclosing `RowSet` or rows per row (lines 228 to 277).
4. **An `IndexMap<Alias, serde_json::Value>` tree.** `graphql/frontend/src/process_response.rs` builds one map per row through `as_object_selection_set` (`lang-graphql/src/normalized_ast.rs` line 360). On the way it parses nested values back into typed rows (`from_value` at lines 184, 209, 293, 313, 419, 431) and turns them back into `Value`s (`to_value` at lines 298, 315, 425, 439, 511, 531, 540). `json_ext::alias_map_to_value` is upstream's own workaround for the cost of that last step.
5. **Bytes.** `RootFieldResult` holds a `Value` per root field, `to_graphql_response` puts them in `lang_graphql::http::Response.data` (`IndexMap<Alias, Value>`, line 85), and `axum::Json` writes it (line 204) into a buffer that starts at 128 bytes and grows as it goes.

Then `plugins_middleware` (`engine/src/middleware.rs` line 209) collects the whole response body into one `Bytes` again, whether or not a pre-response plugin is configured. Subscriptions run the same `process_response` (`graphql-ws/src/protocol/subscribe.rs` line 455).

What the frontend adds to the connector's values is small. `__typename` is a constant per object type. A global ID is base64 of JSON made from several columns. A relationship's rows are taken out of their `RowSet` wrapper, and the first row is used for an object relationship. Aggregates are regrouped into the selection's nesting. A command's value, and its forwarded headers, are taken out of the row's `__value` column. Output keys are GraphQL aliases, which are also the field names the engine sends to the connector, in the selection's order. Everything else is copied.

## The module: `crates/rowset-writer`

**Interface.** In outline (the build ticket settles the exact names):

```rust
/// Built once per request from the normalized query (later cached with the plan).
pub struct OutputShape { /* opaque */ }

impl OutputShape {
    pub fn object(fields: Vec<(OutputKey, FieldSource)>) -> Self;
}

pub enum FieldSource {
    Column(ndc_models::FieldName),                            // copy the value
    Constant(Box<RawValue>),                                  // __typename
    GlobalId { typename: String, columns: Vec<FieldName> },   // base64 of the global ID JSON
    Nested { column: FieldName, shape: OutputShape },         // a nested object or array field with a selection set
    Relationship { column: FieldName, shape: OutputShape, cardinality: Cardinality },
    Aggregates { column: FieldName, tree: AggregateTree },
    CommandValue { shape: Option<OutputShape>, cardinality: Cardinality, nullable: bool },
}

pub fn write(
    out: &mut Vec<u8>,
    rowsets: &[ndc_models::RowSet],
    root: &RootShape,
) -> Result<Written, WriteError>;
```

`RootShape` is an `OutputShape` plus how the root reads its `RowSet` (as many rows, the first row or null, its aggregates, or a command's value), which is today's `ProcessResponseAs`. `Written` carries the response headers a command forwards, if any.

What a caller must know beyond the signature:

- Keys are written in the shape's order, never the connector's. Output keys are escaped once, when the shape is built, not once per row.
- `WriteError` carries the summaries `process_response` returns today ("missing field: …", "Unable to parse RowSet: …" and the rest). The GraphQL frontend maps it to `execute::NDCUnexpectedError::BadNDCResponse`, so error responses keep their text.
- On error, `out` holds a partial value and the caller throws it away. That is why each root field is written into a buffer of its own (below).
- Nothing is allocated per row beyond the growth of `out`. Relationship rows nested inside a `RowFieldValue` are read where they are, through `Value::as_object`, never parsed into a `RowSet` and back.

**Depth.** The interface is one function, one shape type and one error type. Behind it sit the row walk, the relationship unwrapping, the aggregate regrouping, the global-ID encoding, command values and forwarded headers. Those are the 735 lines of `process_response.rs` today, and later the raw decode of step 2. Delete the module and every frontend writes its own copy of them. That is the leverage: GraphQL, subscriptions and MCP each get the whole walk by compiling a shape. It is also the locality: a change to how rows become bytes (step 2, a faster escaper, a different JSON library) is made and measured in one crate.

**Seam.** The output shape is the seam. The GraphQL frontend compiles it from the normalized selection set and its annotations (`OutputAnnotation::Field`, `GlobalIDField`, `RelayNodeInterfaceID`, `RelationshipToModel`, `RelationshipToModelAggregate`, `RelationshipToCommand`) plus `ProcessResponseAs`. The MCP frontend compiles it from the tool's selection (`fields`, `include`) or, in compact mode, from the `open_dds::query::QueryRequest` it plans. That is two adapters at one seam, so the seam is real. The JSON:API frontend can be a third later, but it is left alone here, because JSON:API is not on the north star's path.

**Placement.** It is a new crate beside the frontends. It depends on `ndc-models`, `serde_json`, `base64` and `http` (for forwarded headers) only: no `lang-graphql`, no `graphql-schema`, no `execute`. So `crates/mcp` can use it without taking GraphQL in, and it adds no line to an upstream file. `FieldSource::GlobalId` writes the same bytes as `graphql_schema::GlobalID`; a test in the GraphQL frontend pins the two together, since the format belongs to GraphQL and MCP never uses it. An output shape is a pure function of the normalized query and the role's metadata, so the plan cache of phase 1 ([03](../spec/03-request-pipeline.md), stage 4) can keep it next to the plan.

**Tests at the seam.** Offline unit tests in the crate write recorded `RowSet`s (from the engine's existing test fixtures) through hand-built shapes and compare the bytes. While step 1 is built, a differential test runs the old `process_response` and the writer on the same inputs and requires equal JSON. The engine's execution golden files (which need the Docker services) check the whole path unchanged.

## Step 1: no `Value` tree, no change in `execute`

- **`crates/rowset-writer`** (new).
- **`graphql/frontend/src/process_response.rs`** (upstream): becomes the GraphQL compiler of output shapes plus calls to `write`. `ProcessedResponse.response` becomes `Box<RawValue>`.
- **`graphql/frontend/src/execute/types.rs`** (upstream): `RootFieldResult.result` becomes `Result<Box<RawValue>, FieldError>`. Each root field is written into its own buffer, so a field error still becomes `null` plus an `errors` entry (nullable fields) or a `data: null` response (non-nullable), as now. Introspection and `_service` keep building a `Value` and turn it into a `RawValue` once with `serde_json::value::to_raw_value`. They are not on the hot path.
- **`graphql/frontend/src/execute.rs`** (upstream): follows the type change. `_entities` (lines 182 to 191) writes its entities' raw values into one JSON array, with no parse back to `Value`.
- **`graphql/lang-graphql/src/http.rs`** (upstream): `Response.data` becomes `Option<IndexMap<Alias, Box<RawValue>>>`. `IntoResponse` writes with `serde_json::to_writer` into a `Vec` sized from the root fields' lengths, not through `axum::Json`'s 128-byte start. The `Serialize` derive still works, because `RawValue` serializes its bytes verbatim.
- **`graphql/graphql-ws/src/protocol/subscribe.rs`** (upstream): follows the type change; its response hash (`serde_json::to_vec(&response.data)`) works unchanged.
- **Workspace `Cargo.toml`** (upstream): serde_json gets the `raw_value` feature. That is a feature of a dependency already in the build, not a new crate.
- **`crates/mcp`** (MokeQL's own, phase 2): writes `structuredContent` with the same `write`, inside its JSON-RPC envelope, from the `Vec<RowSet>` that `execute::resolve_ndc_query_execution` returns.

Every upstream file edited gets its notice ([ADR 0012](0012-patch-list-generated-from-notices-in-files.md)).

**Output.** The bytes stay the same as today's: the same `Value`s written by the same serializer, in the same key order. No golden file should change.

**Measured with:** the end-to-end benchmark below (p50 and p99, per [ADR 0005](0005-north-star-is-client-observed-end-to-end-latency.md)), plus an `iai_rowset_write` bench target that joins the instruction-count gate (`cargo xtask bench-gate`), so later changes cannot quietly slow the writer.

## Step 2: `RawValue` passthrough, a change to `execute`, after a benchmark

Step 1 still decodes every scalar into a `serde_json::Value` (an allocation per string, a parse to `f64` or `i64` per number) only to write it straight back. Step 2 decodes the connector's query response into rows whose values are raw: the bytes of each value, validated but not parsed. Each leaf is a byte range into the buffered connector body, which is kept alive as `Bytes` until the response is written (a borrowed `&RawValue`, or an offset and length), not an owned `Box<RawValue>`, which would still allocate once per value. `Box<RawValue>` is the fallback only if the borrow cannot be carried through `execute`, and the benchmark measures it as its own variant.

A relationship's value is itself a leaf: `execute` does not know which columns are relationships, and should not. The writer, which does (from the shape), decodes a relationship's raw bytes into the same raw row type when it reaches them, one more validation pass over those bytes and no `Value`. So nested rows' column values pass through too.

**What may pass through as `RawValue`:**

- A column value (`FieldSource::Column`), which in GraphQL means an `OutputAnnotation::Field` with an empty selection set: scalars, custom scalars and JSON values.
- An aggregate function's value.
- A command's value when it has no selection set and no forwarded-headers config.

**What may not:**

- `__typename` and global IDs, which the engine computes.
- A nested object or array field with a selection set, because the output must follow the selection's key order, not the connector's, and may add `__typename`.
- A relationship, because its rows are unwrapped from the `RowSet`.
- A command value with forwarded headers, because the headers field is taken out.
- A remote-join key column, which the join reads as a `Value` (`remote_joins/collect`). It is parsed from its raw bytes on demand.
- A global ID's input columns. They are parsed to `Value` before they are encoded, so that a global ID stays the same bytes whatever number or escape form the connector writes (`12.50` and `12.5` must give one ID). The test that pins the global-ID format runs on raw input too.
- Anything a pre-NDC-response plugin changes. That plugin gets and returns a typed `NdcQueryResponse` (`execute/src/ndc/plugins.rs`), so with such a plugin configured the decode falls back to step 1's types.

**Upstream diff:**

- `execute/src/ndc/client.rs` and `execute/src/ndc/types.rs` (decode into a row type with raw leaves, not `ndc_models::QueryResponse`).
- `execute/src/execute.rs` (the return type of `resolve_ndc_query_execution`).
- `execute/src/execute/remote_joins/` (read join keys from raw leaves). The join itself stops writing right-hand `RowSet`s into left-hand rows through `to_value`. Instead it hands them to the writer as a side table keyed by join location and variable set, which removes the round trips at `join.rs` lines 183 to 277.
- `execute/src/execute/remote_predicates.rs` (same as the join keys).

Every caller of `resolve_ndc_query_execution` follows the type change (JSON:API through a conversion).

**Output changes.** Numbers and string escapes pass through as the connector wrote them. A decimal such as `12.50` is no longer rewritten to `12.5`, and an integer beyond 64 bits is no longer rounded through `f64`. The JSON is equal, but the bytes can differ from stock v3. The PR that builds step 2 lists every golden file this changes, as an expectation change.

**When it goes ahead:** when the benchmark below shows a p50 and p99 drop on the reference query or the 1,000-row query, with no regression on the others.

## Streamed, chunked bodies: not now

The body stays buffered and is sent with a `Content-Length`. A streamed body does not pay off yet, for four reasons:

- **The north star is the last byte.** Every `RowSet` is fully in memory before writing starts (the connector body is buffered and decoded whole). So streaming can only overlap writing with sending. It does not shorten the work, and on the reference query (50 rows, a few kilobytes, one write) chunk framing is pure overhead.
- **`plugins_middleware` collects every response body** into `Bytes` (`engine/src/middleware.rs` line 209), so a streamed body would be buffered again. It would first have to pass bodies through untouched when no pre-response plugin is configured, an upstream diff.
- **GraphQL errors.** A field that fails part-way must become `null` plus an error, or `data: null`, and that cannot be undone once its first bytes are sent. So the smallest safe unit to send is a whole root field. That gains nothing for a single large root field, and an MCP tool call is always one.
- **Streaming inside a field** would turn a connector fault found part-way into an aborted body instead of an error response. That trade is not taken here.

**Revisit when** a benchmark workload has response bodies of a megabyte or more and the run measures a lower last-byte p99, or a lower peak RSS that matters, with the middleware pass-through in place. The `wide_10000` request below is the first candidate. Compression above a size threshold ([03](../spec/03-request-pipeline.md), stage 9) is a separate decision.

## sonic-rs and simd-json: only through this benchmark

Both are Rust and both offer serde-compatible decoding, so [ADR 0002](0002-rust-only.md) allows them. They would act in two places: decoding connector bytes (stage 6) and escaping strings while writing (stage 9). Neither comes in on reputation.

There is also a tension with step 2. serde_json's `RawValue` works only with serde_json's own deserializer. With sonic-rs, passthrough means its `LazyValue` type, and with simd-json its tape. So the choice of library and the choice of passthrough type are one decision, made on the same numbers.

**The benchmark that would justify either one:**

1. **A recorded-response micro bench**, `crates/rowset-writer/benches/rowset_write.rs` (criterion) and its `iai_rowset_write` twin. It decodes and writes connector responses recorded from ndc-postgres on the benchmark workload (Postgres, the Chinook data of `docker-compose.yaml`):
   - the reference query (50 rows with one same-connector relationship),
   - 1,000 `Track` rows,
   - 10,000 rows as wide as `Track`, generated (`Track` has 3,503 rows).

   Each runs as: serde_json decode plus the writer (step 1), serde_json with `RawValue` (step 2), sonic-rs decode, and simd-json decode. It reports time per response (criterion, on boat, pinned to one core) and allocations (dhat). Instruction counts do not decide between libraries, because SIMD instructions do more work each; they only guard against regressions.
2. **An end-to-end run** of the latency harness ([ADR 0013](0013-latency-harness-is-our-own-rust-load-generator.md)): `cargo xtask bench` with a new workload, `crates/latency-harness/workloads/serialize.json`. It sends the same three queries over `/graphql` (`reference_50`, `track_1000`, `wide_10000`), plus their MCP twins once `/mcp` exists, on the one-core and all-cores profiles, at least five runs per variant, since one earlier all-cores smoke run spread 22 % ([As built: the client-side end-to-end latency harness](0005/as-built/5-client-side-latency-harness.md)).

**A library is adopted when** the end-to-end p50 and p99 of `reference_50` or `track_1000` drop by more than the run-to-run spread, nothing regresses beyond it, and the micro bench shows the same direction. It is then adopted only at the stage where the gain was measured (decode or write). The same benchmark decides when step 2 goes ahead.

## Considered options

- **The writer inside `graphql/frontend`.** The MCP frontend would then depend on the GraphQL crates, and the shape compiler and the writer would share one upstream file that MokeQL edits on every sync.
- **The writer inside `execute`.** That is a larger upstream diff on the most synced crate. `execute` also has no notion of output keys or `__typename`, and should not have one ("should not contain frontend-specific logic", `execute.rs` line 2).
- **Serializing `ndc_models::RowSet` through serde with a custom `Serialize` wrapper per selection.** It is the same walk with less control over buffer sizing and key escaping, and a `Serialize` impl can only fail with a `serde_json::Error`, so today's typed `FieldError`s would need a side channel.
- **Connector-bytes passthrough of whole rows or whole responses.** Key order and `__typename` rule it out for GraphQL. It stays [15 Roadmap](../spec/15-roadmap.md) phase 7, benchmark-gated, as the spec has it.

## Consequences

- "Output shape" becomes a term once step 1 is built. The build ticket adds it to `CONTEXT.md`.
- The two steps and the benchmark become phase 1 build tickets when phase 1 is sliced. Step 1 comes first. The benchmark's micro half comes with step 1, because step 1 needs the bench target for the gate anyway. Step 2 waits for the benchmark.
- Step 1's upstream diff is five Rust files and the workspace `Cargo.toml`. Step 2 adds about five files in `execute`.

## Notes as built

- [As built: crates/rowset-writer, the writer and its micro bench](0014/as-built/77-rowset-writer.md)
- [As built: step 2 and the JSON libraries, measured on the rowset_write bench](0014/as-built/83-step-2-and-json-libraries.md)
- [As built: GraphQL responses written through rowset-writer from compiled output shapes](0014/as-built/82-graphql-output-shapes.md)
- [As built: connector responses decoded with raw leaves, column values passed straight through](0014/as-built/88-raw-leaf-passthrough.md)
- [As built: remote-join results handed to the writer as a side table](0014/as-built/89-remote-join-side-table.md)
- [As built: the groups root case, added with aggregate_<model> (ADR 0016)](0016/as-built/99-aggregate-tool.md)
- [As built: each row value checked once, its bytes found as it is (serde_json 1.0.157)](0014/as-built/152-one-pass-value-scan.md)
