# As built: McpConfig v1

[ADR 0023](../../0023-load-mokeql-kinds-alongside-opendd.md) · [#205](https://github.com/pyowell/mokeql/issues/205) · [Format and example](../../../metadata/mokeql-kinds.md)

`EngineState::from_metadata` calls `mokeql_metadata::parse` before OpenDD resolution and `Extensions::resolve` afterwards. The loader handles supergraph placement, versioning, reference checks and inheritance. The MCP catalog receives qualified exclusions and effective settings. The GraphQL schema still uses the original resolved OpenDD metadata.

Tools and model cards share a key. Two roles selecting only `Notes.id` on the same model used to share a default of 7 even when the second role set 2. Each explicit role override now has a unique index within the catalog build. Including it in both keys trades reuse between explicitly configured roles for isolation. Roles using common settings retain their existing keys. Compact mode checks relationship operands against the per-role catalog when models are excluded.

The loader tests compare CBOR bytes of resolved OpenDD fixtures with the original parser. The engine tests exercise startup, tool discovery, cards, call rejection and decoded row limits. Paul can overrule the supergraph wrapper for v1 and v3, strict matching of glob selectors and the choice of role overrides for limits.
