<!-- MokeQL modified this upstream file: rewritten as MokeQL's README -->
# MokeQL

MokeQL is a Rust engine that generates a GraphQL API and a read-only MCP
server from the same OpenDD metadata. Define your models, relationships and
permissions once. For example, the same model can give an app an `Album`
GraphQL field and an AI client a `query_albums` tool.

[**Quick starts**](docs/quick-start.md) · [Learn](docs/learn.md) ·
[Guides](docs/README.md#guides) · [Reference](docs/README.md#reference)

Try the [sample APIs without a database](docs/quick-start.md#install)
or [self-host MokeQL with Postgres](docs/self-hosting.md).

## What v3 serves

- **GraphQL and JSON:API.** Send GraphQL requests to `/graphql` or browse
  JSON:API routes under `/v1/rest` and `/v1/jsonapi`. MokeQL sends database
  requests through NDC data connectors.
- **MCP.** Connect over Streamable HTTP at `/mcp` with protocol version
  `2026-07-28` or `2025-11-25`. Each role sees its own tools and resources.
  Small catalogs list tools per model. Above 25 selectable models, compact
  mode lets a client discover models on demand. Read `mokeql://schema` for
  the overview and `mokeql://model/{name}` for a model card.
- **Metadata migration.** Run `mokeql migrate <PATH>` to preview how existing
  v3 metadata and auth configuration map to MokeQL names.

## Latency and overload

MokeQL's benchmarks measure end-to-end latency from the first request byte
sent to the last response byte received by the client. The `Server-Timing` response
header breaks down the work inside the engine.

- Request coalescing shares identical connector queries while they are in
  flight. It saves no results for later requests.
- Admission control bounds concurrent requests and queueing. A full queue
  or an expired wait returns HTTP 503. A separate connection bound limits
  open connections per node.
- CI blocks instruction-count increases above 3% on changes to Rust,
  dependencies or the toolchain. The nightly benchmark compares p50 and
  p99 latency on main with the last passing commit.

See the [architecture](docs/architecture.md) for the code layout and the
[specification](docs/spec/README.md) for the design and roadmap.

## Contributing

Contributions are welcome. Commits need a DCO sign-off (`git commit -s`); there
is no CLA. See [CONTRIBUTING.md](CONTRIBUTING.md) and the
[Code of Conduct](CODE_OF_CONDUCT.md).

## License

Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

## Attribution

MokeQL is derived from Hasura v3
(<https://github.com/hasura/graphql-engine>), Copyright Hasura, Inc., licensed
under the Apache License, Version 2.0. This project's files are modified from
the original; modifications are tracked in the git history. MokeQL is an
independent project and is not affiliated with or endorsed by Hasura, Inc.
