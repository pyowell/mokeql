<!-- MokeQL modified this upstream file: rewritten as MokeQL's README -->
# MokeQL

MokeQL is an instant MCP server and GraphQL engine built on Hasura v3. Its
north star is speed: end-to-end latency, from request to response.

## Goals

- **Instant MCP server.** Generate an MCP server from metadata, the same way
  the GraphQL API is generated from metadata today.
- **Metadata stays central.** Keep the existing permissions and relationships
  metadata, and add context metadata that describes data for MCP clients and
  agents.
- **Fast.** Treat request-to-response latency as the main measure of every
  change.
- **Rust only.** The engine and everything around it is Rust.
- **v3 only.** MokeQL is based on the Hasura v3 engine. Hasura v2 is out of
  scope.

## Status

Early. This is a standalone repository made by a `git subtree split` of the
Hasura v3 engine (`v3/` of hasura/graphql-engine), with its git history kept.
No MCP code has landed yet. The engine binary is `mokeql`; crate names are
still the upstream ones. The specification is in
[docs/spec/](docs/spec/README.md).

The engine reads an OpenDD metadata file and serves a GraphQL endpoint; queries
are executed by NDC data connectors running alongside it. See
[CONTRIBUTING.md](CONTRIBUTING.md) for development setup, and
[docs/architecture.md](docs/architecture.md) for an overview of the code.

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
