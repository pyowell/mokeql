# As built: top-level argument descriptions for query and aggregate tools

Under [ADR 0016](../../0016-crates-mcp-shape.md), following [Paul's decision on #190](https://github.com/pyowell/mokeql/issues/190) (Dec 11, 2026).

`Catalog::new` writes fixed help text for `where`, `order_by`, `limit` and
`offset` into each role's prebuilt tool entries wherever those options appear.
Both protocol versions serve the same entries. No request handler changed.

- The `where` description sits beside `$ref`. It points to the model card's field operators and names `_and`, `_or` and `_not` when the filter supports them.
- Aggregate tools keep their existing limit descriptions. When grouping is available, the offset help distinguishes skipping groups from skipping input rows.
- mcpfs shows top-level options. The copies inside `include` keep their smaller schemas, and command arguments still get descriptions only from metadata.

The [spec 02](../../../spec/02-north-star-and-latency-budget.md) average
limit rose from 2,048 to 2,560 bytes per tool. The catalog snapshots measure
the `tools/list` result body without the JSON-RPC envelope.

| Fixture and role | Before (bytes) | After (bytes) | Growth (bytes) |
| --- | ---: | ---: | ---: |
| Chinook, `admin` and `user` | 16,384 | 17,196 | 812 |
| Chinook, each of six relationship roles | 2,317 | 2,520 | 203 |
| Relationship-heavy, `admin` | 53,563 | 56,205 | 2,642 |
| Relationship-heavy, `user_1` | 7,942 | 8,754 | 812 |
| Relationship-heavy, `user_2` | 3,751 | 4,157 | 406 |
| Aggregates, `admin` and `australianuser` | 2,712 | 2,853 | 141 |
| Aggregates, `user` | 2,520 | 2,661 | 141 |

`tool_catalog.rs` checks every top-level query and aggregate option for a
nonblank description across all roles in these fixtures. A separate check
uses the Actors fixture for aggregate filtering and grouped offsets.
