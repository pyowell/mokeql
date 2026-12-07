# As built: the context resources of each role, mokeql://schema and the model cards

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md), ticket [#101](https://github.com/pyowell/mokeql/issues/101): spec 10's "Resources and prompts", the part that needs no phase 4 metadata kind. Each role of the metadata lists, and reads from prebuilt bytes, `mokeql://schema` and one `mokeql://model/{name}` card per model it may select from. Context covers business rules, glossary, guardrails, outside docs, relationships and column definitions, not example queries ([#40](https://github.com/pyowell/mokeql/issues/40)); phase 2 fills what OpenDD already holds and leaves named, empty places for the rest.

## What was built

- **`cards.rs`** (MokeQL's own) builds a role's resources from its `RoleView`, the same view its tools come from (`visibility.rs`), so a model, field or relationship the role cannot see is in none of its resources. `model_card(settings, view, model, context, cut_warning) -> String` is the card builder; compact mode's `describe_model` (#102) calls it with the same arguments.
- **`Catalog::new`** now builds every role's view in every tool mode (the resources need it even when the role is in compact mode and lists no per-model tools), then `tools::compile` when the role is in per-model mode, then `cards::build`. `RoleCatalog` gains `resources: ResourceMap`, the `resources/read` results by URI (a `HashMap` with a word-at-a-time hasher, below); `resources/list` and `resources/templates/list` are no longer empty for a role of the metadata. A role the metadata does not know still lists nothing and reads nothing.
- **`resources/read`** looks the URI up in the role's map and answers the prebuilt result around the request id, as the lists are answered, with the `ETag` of its bytes. A URI the role has no resource for (a model it cannot see, an unknown model, `mokeql://glossary/...`, `mokeql://context/...`, anything else) is `-32602` "Resource not found", under `200`. No `mokeql://glossary/...` or `mokeql://context/...` resource exists until phase 4.
- **A `resources/read` result** is `{"resultType":"complete","contents":[{"uri","mimeType":"text/markdown","text"}],"ttlMs","cacheScope":"private","_meta":{serverInfo}}`, written by the same `Prebuilt::result` as the lists.
- **`resources/list`**: `mokeql://schema` first, then one entry per card in metadata order, each with `uri`, `name` (the model's OpenDD name; `schema` for the schema), `title` (`<Model> model card`), `description` (the first line of the model's description, cut to `max_description_chars`, or a generated sentence), `mimeType` and `size` (the text's bytes). One page, no `nextCursor`.
- **`resources/templates/list`**: one template, `mokeql://model/{name}`, with `mimeType` `text/markdown`.
- **Build cost**: a card, its `resources/list` entry and its section of the schema are built once per distinct view of the model (the key the tools already use, `tools::model_key`) and shared, as `Bytes`, by every role with that view.
- **Warnings**: `ResourceNameClash` (two models of different subgraphs with one name: the later one has no card) and `ResourceDescriptionCut` (a description in a card cut to `max_description_chars`, naming the resource and which description).
- **The request path got cheaper for every method** (`handle.rs`), so that a named request stays near a list: the three MCP headers (`MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name`) are found in one pass over the header map instead of one hashed lookup each, keeping each header's first value as before, and the URI map hashes eight bytes at a time (FxHash's mixing) instead of SipHash. The keys are the catalog's own URIs, so a request chooses only what it looks up. Before these changes `resources/read` was 16 to 20 % slower than `tools/list`; see "Measured".

## Choices the ticket left open

- **Markdown, not JSON.** Agents read these resources as files (also through mcpfs), and a card is mostly a table of fields: in Markdown each row states a field's name, type, operators, sortability and description once, where JSON repeats every key on every row. `text/markdown` is the MIME type of every context resource.
- **URIs use the OpenDD model name verbatim** (`mokeql://model/Albums`), the name compact `query`'s `QueryRequest` takes, not the snake_case tool name. OpenDD names are identifiers, so a URI needs no escaping.
- **What a card holds**, in this order: the model's name and description; its subgraph (a `QueryRequest` names a model by subgraph and name); **Fields** (name, type as GraphQL writes it, the operators `where` takes, whether `order_by` sorts it, description); whether `where` takes `_and`, `_or` and `_not`; **Relationships** to models the role can see (name, one row or many, target model, with its subgraph when it is not the model's own, whether `where` can cross it, description); **Unique identifiers** whose fields the role all sees; **Arguments** the role's permissions do not preset; **Guardrails**: the row limits. Relationship field mappings are left out: a mapping can name a field the role cannot see.
- **The operators** are the boolean expression type's operator names (`_eq`, `_ilike`, `_eq_opendd`, ...) plus `_is_null`: the per-model tools' `where` takes them, and `QueryRequest`'s `ComparisonOperator` takes a metadata name through its untagged `Custom` variant; field and relationship names are verbatim, as `fields`, `where`, `order_by` and `include` take them.
- **The phase 4 places** are `CardContext` in `cards.rs`: `agent_context` (AgentContext), `guardrails` (lines after the row limits) and `glossary` (terms and definitions). Phase 2 passes an empty one, and a section is written only when it has something, so no card carries an empty heading. A unit test fills each and checks where it lands.
- **The schema** lists each model the role sees with the first line of its description, its fields with their types, and its visible relationships with their targets and cardinality. Field descriptions, operators and keys are left to the cards, so the schema stays an index.
- **Descriptions** are cut to `max_description_chars` (400) on a character boundary, as for tools. A description in a table cell is written on one line with `|` escaped, so a line break or a pipe in metadata cannot break the table.
- **Functions** are not in the schema or the cards: the ticket names models, and each function is its own tool with its own description.
- **A name clash** (two models of different subgraphs with one name, both visible to a role) leaves the later model without a card and out of the schema, with `ResourceNameClash`, as the tools leave out the later of two tools with one name (`ToolNameClash`). Neither fixture has one.
- **The schema and the `resources/list` description** carry the first line of the model's description, cut to `max_description_chars` without a warning of their own: the card's cut of the same description gives one.

## How a card gives an agent a `where` and an `include`

Chinook's `Albums` card for `admin`, with descriptions added to the model, `Title` and the `Artist` relationship (chinook has none of its own; `crates/mcp/tests/snapshots/context_resources__chinook_admin_albums_card.snap`):

```markdown
# Albums

Albums of every artist.
One row per release.

Model `Albums` of subgraph `default`. Names below are written as `fields`, `where`, `order_by` and `include` take them.

## Fields

| Field | Type | `where` operators | Sortable | Description |
| --- | --- | --- | --- | --- |
| `AlbumId` | `Int` | `_eq_opendd`, `_is_null` | yes |  |
| `Title` | `String` | `_eq`, `_ilike`, `_is_null` | yes | The album's title \| as released on the cover. |
| `ArtistId` | `Int` | `_eq_opendd`, `_is_null` | yes |  |

`where` also takes `_and`, `_or` and `_not`.

## Relationships

Each target's card is `mokeql://model/{name}`. In `where`, a relationship marked filterable takes the target's fields.

| Relationship | Returns | Target model | Filterable | Description |
| --- | --- | --- | --- | --- |
| `Artist` | one row | `Artist` | yes | Who recorded the album. |
| `Tracks` | many rows | `Tracks` | yes |  |

## Unique identifiers

- `AlbumId`

## Guardrails

- Rows per query: 50 unless `limit` says otherwise, at most 1000.
```

From it alone an agent writes, for the per-model tool or for compact `query`'s `QueryRequest`:

- a `where` on any field with an operator in its row (`{"Title": {"_ilike": "%rock%"}}`, `{"AlbumId": {"_eq_opendd": 1}}`), combined with `_and`, `_or` and `_not`, and through a relationship marked filterable into the target's fields, whose own card lists them (`{"Artist": {"Name": {"_eq": "AC/DC"}}}`, `Name` taking `_eq` and `_ilike` on the `Artist` card);
- an `include` of each relationship in the table (`{"Artist": {"fields": ["Name"]}}`), knowing from "one row" or "many rows" whether it may page and sort it;
- `order_by` on the fields marked sortable, a `limit` within the guardrail, and a `get` by a unique identifier.

## Tests

- `crates/mcp/tests/context_resources.rs` (9 tests, offline, at the external seam: a `Catalog` from fixture metadata, then `mcp::handle`):
  - snapshots of every fixture role's resource list, its `mokeql://schema` and its first model card, for chinook (8 roles), the relationship-heavy fixture (3) and the aggregates fixture (1); every listed resource reads, with its listed `size`, `ttlMs`, `cacheScope: private`, `ETag` and `text/markdown`;
  - chinook's `Albums` card and `admin`'s schema with descriptions on the model, a field (with a `|` and a line break) and a relationship, as Markdown snapshots;
  - `user_relationship`, which may select tracks only, lists `mokeql://schema` and `mokeql://model/Tracks`, gets `-32602` for `Artist`, `Albums` and `Genres`, and its `Tracks` card and schema name none of `Album`, `Genre`, `Artist` or `TrackAlbums`; unknown URIs, `mokeql://glossary/...` and `mokeql://context/...` are `-32602`; an unknown role lists and reads nothing;
  - with `Artist.Name` hidden from `user`, `user`'s `Artist` card and schema section do not name `Name`, and `admin`'s do;
  - resources are byte-identical in per-model and compact tool mode;
  - a description cut in a card, with its `ResourceDescriptionCut` warning, and the row limits taken from the settings.
- `crates/mcp/tests/tool_catalog.rs`: each role of the catalog-size snapshots now records the byte size of each resource's `resources/read` body, and `resources/list` and `resources/templates/list` grow.
- `crates/mcp/src/cards.rs`: unit tests of the table-cell escaping, the first-line cut and the phase 4 places.
- `crates/engine/tests/mcp_route.rs`: **rmcp's Discover client** lists chinook's five resources and one template through the route, reads each listed resource (one text content, `text/markdown`, its listed size, `cacheScope: private`), reads the `Albums` card, and gets an error for an unknown card.

- Not covered by its own test: a relationship target of another subgraph (named with its subgraph on the card) and the `ResourceNameClash` warning; no fixture has either.

## Changed expectations

- `request_path.rs`, `the_lists_are_complete_and_private`: `resources/list` and `resources/templates/list` of `admin` are no longer empty.
- `request_path.rs`, `tools_call_and_resources_read_name_nothing_yet` is now `tools_call_names_nothing_yet_and_resources_read_only_known_uris`: `resources/read` of `mokeql://schema` is `200` with the schema; the `-32602` case reads `mokeql://model/NoSuchModel`.
- `tool_catalog.rs`, `descriptions_are_cut_on_a_character_boundary`: the cut model description now also gives `ResourceDescriptionCut` for `mokeql://model/Albums`, beside the tool's `DescriptionCut`.
- The three catalog-size snapshots: larger `resources/list` and `resources/templates/list` bodies, and the new `resources/read` sizes.
- `mcp_route.rs`: the rmcp test (renamed `rmcp_discovers_lists_and_reads_through_the_route`) expects the resources and the template instead of empty lists.

## Measured

On boat `large` (8 vCPU, a shared bare-metal host: run-to-run spread of a few percent).

**`resources/read` against `tools/list` of the same size in `mcp::handle`** (`benches/resources_read.rs`, criterion, mean). The `Tracks` card of `admin` is padded through a field description to the size of `user_relationship`'s `tools/list`, so both replies are 2,351 bytes:

| Run | `resources/read` | `tools/list` | Read over list |
| --- | ---: | ---: | ---: |
| 1 | 511.6 ns | 472.4 ns | +8.3 % |
| 2 | 506.7 ns | 466.6 ns | +8.6 % |
| 3 | 531.0 ns | 478.6 ns | +10.9 % |
| 4 | 531.6 ns | 480.8 ns | +10.6 % |
| 5 | 549.4 ns | 510.2 ns | +7.7 % |
| 6 | 560.9 ns | 525.8 ns | +6.7 % |
| 7 | 553.3 ns | 507.4 ns | +9.0 % |

Median **+8.6 %**; two runs of seven came out just over 10 %. What a read pays beyond a list is protocol work every named request (`tools/call` too) pays: the `Mcp-Name` header checked against `params.uri`, the URI in the body (scanned twice, once as the envelope's raw `params` and once as `params`), and the lookup. Per call under callgrind, before the two request-path changes, the read cost about 1,460 instructions more than the list: about 420 for the third header lookup, 500 for the longer body and its URI, 170 for the SipHash lookup. With three header lookups the read was 568 ns against 474 (+20 %, SipHash, a 1,471-byte card against a 2,351-byte list), then 555 ns against 480 (+15.6 %, an FNV-1a map, equal sizes).

**`iai_mcp_tools_list`** (the gate's count): 9,341 instructions, against 9,926 on main (-5.9 %), from the one-pass header read.

**Catalog build** at 500 models and 10 roles (`catalog_build`, criterion, mean; main built in its own target directory, the same sandbox):

| Preset | `Catalog::new` (`auto`) | on main | `Catalog::new` (`per_model`) | on main | `engine::build_state` |
| --- | ---: | ---: | ---: | ---: | ---: |
| heavy | 8.4 to 8.6 ms | 0.67 to 0.70 ms | 27.0 to 29.7 ms | 20.4 to 22.6 ms | 72.6 to 73.2 ms |
| light | 9.4 to 9.5 ms | 0.66 ms | 29.9 to 32.6 ms | 20.5 to 22.7 ms | not printed |

Under `auto` every role of these presets is in compact mode, which before this ticket only counted its selectable models; it now builds each role's view and its 500 cards and schema, about 8 ms. Both modes stay under ADR 0017's 50 ms and under `build_state` (which includes the default catalog).

**Sizes** (the `resources/read` result bodies, bytes; all per role in the catalog-size snapshots): chinook `admin` schema 952, cards 766 to 1,282; relationship-heavy `admin` 18 cards. The schema of a role grows by roughly 100 to 200 bytes per model it sees.
