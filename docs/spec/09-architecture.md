# 09 Architecture

Part of [MokeQL spec v0.8](README.md).

## Architecture

The architecture as Mermaid (the spec page also draws it as a diagram with the same nodes and edges):

```mermaid
flowchart LR
  subgraph Clients
    GQL[GraphQL client]
    AG[AI agent / IDE<br/>MCP client]
  end
  subgraph Engine["MokeQL engine (crates/engine)"]
    AUTH[authentication_middleware<br/>+ resolve_session]
    GF[graphql frontend]
    JF[jsonapi frontend]
    MF[mcp frontend<br/>NEW crates/mcp]
    PLAN[plan::plan_query_request]
    EXEC[execute]
  end
  MD[(OpenDD metadata<br/>+ MokeQL agent kinds)]
  RES[metadata-resolve]
  NDC[(NDC connectors)]
  GQL --> AUTH --> GF --> EXEC
  AG --> AUTH --> MF --> PLAN --> EXEC
  JF --> PLAN
  EXEC --> NDC
  MD --> RES --> GF
  RES --> JF
  RES --> MF
```

Where it plugs in. Paths are verified and shown as they are today; they lose the `v3/` prefix after promotion.

| Change | File |
|---|---|
| Mount `/mcp` with the same auth and plugin middleware as `/graphql` | `v3/crates/engine/src/routes.rs`, new `src/routes/mcp.rs` modelled on `src/routes/jsonapi.rs` |
| Merge the MCP router into the app | `v3/crates/engine/bin/engine/main.rs`, next to `app.merge(get_jsonapi_route(...))` (line 167) |
| Build `mcp::Catalog` at startup | `v3/crates/engine/src/state.rs` `build_state`, next to `jsonapi::Catalog::new` (line 72) |
| Hold it on `EngineState` | `v3/crates/engine/src/types.rs` line 10 |
| Hot reload | Wrap `EngineState` in `ArcSwap`; today metadata is read once at startup (`v3/crates/engine/bin/engine/main.rs` line 147) |
| Execute queries | Reuse `plan::plan_query_request` and `execute::resolve_ndc_query_execution`, as in `v3/crates/jsonapi/src/handler.rs` (line 115) |
