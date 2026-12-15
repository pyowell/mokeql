# Deploy the MokeQL SQL Server connector

Build from a checkout on a Linux Docker host. The connector is a separate
process. The engine needs its URL, schema and capabilities in OpenDD.
There is no published image for this import.
Review the [open maintenance concerns](adr/0024-defer-sql-server-verification.md)
before considering production use. The pinned version is for qualification.

## Build an untagged image

From the repository root, keep the returned image ID for the next steps.

```sh
image=$(docker build --quiet -f connectors/sqlserver/Dockerfile .)
docker run --rm "$image" serve --help
```

## Initialize and introspect

Use a new empty directory and a SQL Server account with the minimum rights
for your models and native operations. Supply `CONNECTION_URI` through
your deployment environment. It takes an ADO.NET string, for example
`Server=tcp:db.example.com,1433;Database=Music;User Id=APP_USER;Password=VALUE;Encrypt=true;TrustServerCertificate=false`.
The server must be reachable from the container. Keep the real value out
of the checkout, shell history and image.

```sh
config=$(mktemp -d)
printf '[]\n' > "$config/platforms.yaml"
mkdir "$config/db"
configure_sqlserver() {
  docker run --rm --user "$(id -u):$(id -g)" \
    --mount "type=bind,src=$config,dst=/work" \
    --env CONNECTION_URI --entrypoint mokeql-sqlserver-cli \
    "$image" --context /work/db "$@"
}
configure_sqlserver initialize --binary-cli-manifest /work/platforms.yaml
configure_sqlserver update
```

The CLI requires a platform list even without plugin packaging. The empty
list keeps this local. `configuration.json` refers to the environment variable.
Review it before use. Repeat `update` when the database schema changes.
The optional `--with-metadata` output assumes a local image name and is
unnecessary when running by image ID.

## Start and link

This example runs the engine on the Docker host. Set a nonempty random
`MOKEQL_SERVICE_TOKEN_SECRET` in the deployment environment and configure
the same bearer token on the engine's connector link. Keep the connector
on a private network. The unconfigured SDK allows unauthenticated requests.
The example uses the current UID to read the mounted directory and sets
`RUST_LOG=warn`. The connector omits request bodies, generated SQL and
arguments from its info logs. Treat database and driver logs as sensitive.

```sh
: "${CONNECTION_URI:?required}" "${MOKEQL_SERVICE_TOKEN_SECRET:?required}"
docker run --rm --user "$(id -u):$(id -g)" \
  --mount "type=bind,src=$config/db,dst=/etc/connector,readonly" \
  --publish 127.0.0.1:8080:8080 --env CONNECTION_URI \
  --env MOKEQL_SERVICE_TOKEN_SECRET --env RUST_LOG=warn \
  "$image" serve --host 0.0.0.0
```

Check `GET /health`. Fetch `GET /schema` and `GET /capabilities` with
`Authorization: Bearer <token>`. On a v1 `DataConnectorLink`, set
`url.singleUrl.value` to `http://127.0.0.1:8080`, `schema.version` to
`v0.1`, and `schema.schema` and `schema.capabilities` to the two full
responses. Set the link's Authorization header to the bearer value through
your deployment's secret injection. For a containerized engine, use the
connector's private network address instead of loopback.

Define scalar representations, object mappings, models and role permissions.
Expose only the native procedures you intend to authorize via Commands.
The [test metadata](../connectors/sqlserver/crates/ndc-sqlserver/tests/engine/metadata.json)
and [live link setup](../connectors/sqlserver/crates/ndc-sqlserver/tests/mokeql.rs)
show the pieces. The test's fixed identity and sample database are for tests
only. Restart with updated configuration and refresh the link after changes.

## Verify on boat

Run `.github/boat/starts-left` first. From the repository root run
`.github/boat/run cargo xtask sqlserver-connector`. This runs format, strict
Clippy, builds, the upstream suite and GraphQL compatibility tests.
Only the harness accepts the SQL Server Developer image EULA, using a
disposable database and generated credentials. See the
[import record](adr/0029/as-built/311-sqlserver.md) for pins and defaults.
