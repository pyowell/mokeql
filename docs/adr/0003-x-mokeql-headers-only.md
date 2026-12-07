---
status: accepted
---

# MokeQL names are `x-mokeql-*` only, with no `X-Hasura-*` compatibility

Every header, session variable and JWT claim MokeQL reads or sends uses the `x-mokeql-*` form (`x-mokeql-role`, `x-mokeql-default-role`, `x-mokeql-allowed-roles`, `X-MokeQL-Auth-Mode`, `x-mokeql-connector-name`, `x-mokeql-cache`...), and new settings are `MOKEQL_*` environment variables. Old names are not accepted: it is a clean break with no aliases, because nothing critical needs one. JWT auth already lets an operator point at any claim location (`claims_namespace_path`, `claims_mappings`), so anyone migrating Hasura tokens maps them explicitly, and MokeQL carries no compatibility code. The metadata build warns when permissions reference an `x-hasura-*` session variable. Where the spec names `x-hasura-*`, it names upstream's spelling of what is renamed.

Decided Nov 9, 2026 (spec v0.5). Spec: [08 Rebranding](../spec/08-rebranding.md), [05 Caching](../spec/05-caching.md) ("Headers"), [10 MCP frontend design](../spec/10-mcp-frontend.md) ("Auth and roles").

## Consequences

- Clients and metadata written for Hasura do not work unchanged. Existing metadata is converted once by `mokeql migrate` ([ADR 0011](0011-one-time-hasura-metadata-converter.md)); the engine still accepts no old names.
- The JWT claims namespace and the JSON Schema `$id` base need a MokeQL-owned domain. Paul does not own one yet ([#33](https://github.com/pyowell/mokeql/issues/33), open), so they use `mokeql.example`, marked `PLACEHOLDER: domain not chosen, see #33` wherever it is used.

## Notes as built

- [As built: `x-mokeql-role` and the `x-mokeql-*` JWT role claims, through `mokeql-brand`](0003/as-built/14-role-and-jwt-claim-names.md)
- [As built: `X-MokeQL-Auth-Mode` and `x-mokeql-connector-name`, through `mokeql-brand`](0003/as-built/16-auth-mode-and-connector-name-headers.md)
- [As built: the metadata build warns when permissions read an old-prefix session variable](0003/as-built/15-old-session-variable-warning.md)
