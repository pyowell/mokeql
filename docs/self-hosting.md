# Self-hosting MokeQL

Run one `mokeql` process with an OpenDD metadata file, an authentication
config and access to your data connectors. The process serves GraphQL,
JSON:API and MCP on one HTTP port.

- [Build from source](#build-from-source)
- [Try Postgres with the Chinook sample](#try-postgres-with-the-chinook-sample)
- [Configure the server](#configure-the-server)
- [Configure authentication](#configure-authentication)
- [Connect an AI client](#connect-an-ai-client)
- [Migrate existing metadata](#migrate-existing-metadata)
- [Operate a node](#operate-a-node)

## Build from source

MokeQL does not yet publish prebuilt release binaries or production Docker
images. The root [Dockerfile](../Dockerfile) and
[docker-compose.yaml](../docker-compose.yaml) are for development.

Build from a Git checkout so the release build can read the commit for its
version stamp. Install Rust **1.94.1** as pinned in
[rust-toolchain.toml](../rust-toolchain.toml) and `protobuf-compiler`.
The Debian-based build also installs `git`, `pkg-config`, `libssl-dev` and
`lld`. From the repository root, run

```sh
cargo build --release --bin mokeql
./target/release/mokeql --help
```

For a deployment, supply your own JSON files. With a reverse proxy on the
same host, bind the engine to loopback.

```sh
./target/release/mokeql --host 127.0.0.1 \
  --metadata-path metadata.json --authn-config-path auth_config.json
```

## Try Postgres with the Chinook sample

MokeQL is connector-agnostic. A `DataConnectorLink` in the metadata gives
the engine a connector URL, schema and capabilities. A model maps to a
collection on that connector. The connector handles database access.
MokeQL speaks NDC v0.1 and v0.2. Only Postgres and the repository's test
connector have been tested so far.

This example follows the [Chinook workload](../crates/latency-harness/workloads/chinook.json).
Use an isolated development host with Docker Compose, `jq` and `curl`.
**Keep this example private.** Compose publishes Postgres and connector
ports, and the sample auth config gives every caller the `admin` role.

1. Start Postgres and the NDC v0.1 `ndc-postgres` service. Use a fresh
   development database so the initialization scripts load Chinook. Wait
   for the capabilities request to return JSON before continuing.

   ```sh
   docker compose -f docker-compose.yaml up --wait postgres postgres_connector_ndc_v01
   curl http://localhost:8080/capabilities
   ```

2. Combine the models and connector into one metadata file. As in the
   [workload loader](../crates/latency-harness/src/metadata.rs), keep the
   first file's version and flags and append the second file's subgraphs.
   The `Albums` model uses collection `Album` on connector `db`, whose URL
   is `http://localhost:8080`.

   ```sh
   jq -s '.[1].subgraphs as $links | .[0] | .subgraphs += $links' \
     crates/engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json \
     crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json \
     > target/chinook.json

   ./target/release/mokeql --host 127.0.0.1 \
     --metadata-path target/chinook.json \
     --authn-config-path static/auth/noauth_config_v3.json
   ```

3. In another terminal, query one album. Check that `data.AlbumByID`
   contains `AlbumId` equal to 1 and a title. This exercises the connector
   and database as well as the HTTP listener.

   ```sh
   curl http://127.0.0.1:3000/graphql -H 'Content-Type: application/json' \
     --data '{"query":"query AlbumById { AlbumByID(AlbumId: 1) { AlbumId Title } }"}'
   ```

Try the [MCP request](#connect-an-ai-client) against the same process.
When finished, stop the engine and run `docker compose -f docker-compose.yaml down`
in the example checkout.

## Configure the server

The server reads these settings at startup. A flag overrides its
environment variable. The two required paths apply only when serving.
Size limits are in bytes.

| Flag | Environment variable | Default | Meaning |
| --- | --- | --- | --- |
| `--metadata-path` | `METADATA_PATH` | Required | OpenDD JSON used to build all three APIs. |
| `--authn-config-path` | `AUTHN_CONFIG_PATH` | Required | Authentication config JSON. |
| `--host` | `HOST` | `::` | IP address to bind. Use `127.0.0.1` for IPv4 loopback. |
| `--port` | `PORT` | `3000` | HTTP listening port. |
| `--introspection-metadata` | `INTROSPECTION_METADATA_FILE` | Unset | Serve this file at `/metadata` and its hash at `/metadata-hash`. |
| `--auth-mode-header` | `AUTH_MODE_HEADER` | `X-MokeQL-Auth-Mode` | Header that selects an alternative auth mode. |
| `--enable-cors` | `ENABLE_CORS` | `false` | Handle CORS preflights and add response headers. |
| `--cors-allow-origin` | `CORS_ALLOW_ORIGIN` | Empty list | Comma-separated origins. Requires `--enable-cors`. See the MCP rule below. |
| `--request-body-limit` | `REQUEST_BODY_LIMIT` | `10485760` (10 MiB) | Maximum request body on base routes and `/mcp`. |
| `--ndc-response-size-limit` | `NDC_RESPONSE_SIZE_LIMIT` | `31457280` (30 MiB) | Maximum response from a data connector. |
| `--coalesce` | `MOKEQL_COALESCE` | `on` | Share identical in-flight connector queries. Only the exact value `off` disables this. |
| `--max-connections` | `MOKEQL_MAX_CONNECTIONS` | `65536` | Open connections per node, including idle ones. |
| `--max-in-flight` | `MOKEQL_MAX_IN_FLIGHT` | `256` | Requests a node can serve concurrently before queueing. |
| `--max-queued` | `MOKEQL_MAX_QUEUED` | `512` | Requests that can wait for admission at once. |
| `--max-queue-wait-ms` | `MOKEQL_MAX_QUEUE_WAIT_MS` | `10` | Maximum time in the admission queue, in milliseconds. |
| `--otlp-endpoint` | `OTLP_ENDPOINT` | Unset (OTLP exporter default) | Collector endpoint for traces over gRPC. |
| `--otel-service-name` | `OTEL_SERVICE_NAME` | `ddn-engine` | Service name in exported traces. |
| `--export-traces-stdout` | `EXPORT_TRACES_STDOUT` | `false` | Also print traces to standard output. |
| `--expose-internal-errors` | `EXPOSE_INTERNAL_ERRORS` | `false` | Show internal error details. Keep disabled outside development. |
| `--unstable-feature` | `UNSTABLE_FEATURES` | Empty list | Comma-separated internal features to enable. |

With CORS enabled, an empty origin list allows all origins at the CORS
layer. **MCP checks `Origin` separately**, even when CORS is off. A request
without `Origin` passes that check. With no list, only HTTP or HTTPS origins
on `localhost`, `127.0.0.1` or `[::1]` pass. With a list, the origin must
match an entry. A rejected origin gets HTTP 403 before authentication.

## Configure authentication

The [example auth configs](../static/auth/) show how to supply an
`AuthConfig`. Use JWT or webhook authentication for a shared deployment.
Reserve `noAuth` for isolated examples. For a JWT configuration that reads
bearer tokens, send `Authorization: Bearer <token>` on each request.

- `x-mokeql-default-role` and `x-mokeql-allowed-roles` are the JWT role
  claims. Set `x-mokeql-role` to request an allowed role, or omit it to
  use the default. Use the same session variable names in permissions and
  auth configuration, for example `x-mokeql-user-id`.
- With alternative modes configured in a v4 auth config, send the mode's
  identifier in `X-MokeQL-Auth-Mode`. A missing or unrecognized identifier
  selects the configured primary mode.

## Connect an AI client

Choose **Streamable HTTP** and enter `http://127.0.0.1:3000/mcp` for the
local example. Use the proxy's HTTPS URL for a remote server. The endpoint
accepts stateless JSON-RPC requests via POST. Clients using `2026-07-28`
start with `server/discover`. Clients using `2025-11-25` use `initialize`.

To check discovery directly against the Chinook example, send a
`2026-07-28` request. Look for `query_albums` and `get_albums_by_album_id`
in `result.tools`.

```sh
curl http://127.0.0.1:3000/mcp \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Content-Type: application/json' \
  -H 'MCP-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/list' \
  --data '{
    "jsonrpc": "2.0", "id": 1, "method": "tools/list",
    "params": {"_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {}
    }}
  }'
```

MCP v1 is read-only. Discovery and calls respect the caller's permissions.
Commands backed by functions can be tools. Procedures and mutations are
unavailable. The engine chooses the tool set separately for each role.

- **Up to 25 selectable models** — `tools/list` offers `query_<model>`,
  `get_<model>_by_<key>` for available unique keys, `aggregate_<model>`
  where supported, and permitted functions by name.
- **More than 25** — compact mode offers `list_models`, `describe_model`
  and `query`, plus `call_command` when the role has functions. Start with
  `list_models`, then use `describe_model` to see fields and operators.

Use `resources/list` and `resources/read` to browse `mokeql://schema` and
`mokeql://model/{name}`, for example `mokeql://model/Albums`. The schema
summarizes visible models. Each Markdown card describes one model, its
fields, relationships and arguments. Compact mode's `describe_model`
returns that same card. MokeQL has been tested with mcpfs over Streamable
HTTP in both modes, with tools as commands and resources as files.

Write OpenDD `description` text where it belongs. In per-model mode, model
and command descriptions appear on query and function tools in `tools/list`.
Argument descriptions appear in their input schemas. Field and relationship
descriptions appear on the model card alongside model and argument
descriptions. Compact mode's `list_models` includes one-line model and
function summaries. The catalog cuts metadata descriptions to **400
characters**. The threshold and description limit are built-in defaults.

## Migrate existing metadata

Run `mokeql migrate <PATH>` on an OpenDD metadata or auth config JSON file.
For a directory it visits `.json` files recursively, skipping names that
start with a dot. The default is report-only. Review the report before
choosing one of the two write modes.

```sh
./target/release/mokeql migrate --help
./target/release/mokeql migrate metadata.json
./target/release/mokeql migrate metadata.json --output converted.json
```

Use `--output` (`-o`) for a copy. For directory input, choose an output
directory outside the input tree. Alternatively, after backing up the
original, use `--in-place` to rewrite only files with changes.

The converter updates session variable names, forwarded headers, JWT
claim mapping keys, the old default claims namespace, metadata schema
URLs in `$schema`, `$id` and `$ref`, and the plugin example's auth header.
Update the receiving plugin to accept the new name. Review any remaining
old names in literals, JWT claim paths, other services' headers or keys
that would collide. The converter leaves those unchanged.

Exit status `0` means no old names were left for review, `1` means some
remain even if files were written, and `2` means an error. Running the
converter again on converted files makes no further changes.

## Operate a node

Terminate TLS at a reverse proxy and forward requests over private HTTP to
the engine. Preserve authentication, role, origin and MCP headers. Expose
only the routes clients need. Restrict access to `/metrics`, `/health` and
the optional metadata routes, which have no engine authentication.

### Distinguish a full node from a busy one

| Signal | What it means |
| --- | --- |
| `GET /health` | HTTP 200 below the connection bound. At the bound it returns an empty 503, even on an existing connection. The probe's own connection counts. A full admission queue alone leaves health at 200. |
| `GET /metrics` | Prometheus text for connections, admission, the verified-token cache and, when enabled, coalescing. Available even on a full node. |
| `Server-Timing` | Stage durations in milliseconds, including `admission_wait` when queued. `total` ends before writing the response body. Measure end-to-end latency at the client. |

Overload responses carry HTTP 503, `Retry-After: 1` and
`x-mokeql-overload-reason`. On `/mcp` the body is a JSON-RPC error with
code `-32001` and a null ID. GraphQL and JSON:API use a GraphQL error body.

| Reason | What to check |
| --- | --- |
| `connection_bound` | A new connection past the bound gets one response and closes. Compare `mokeql_connections_open` with `mokeql_connections_max`. Allow for proxy pools, idle connections and probes. Leave file descriptors for connectors and other work when sizing `MOKEQL_MAX_CONNECTIONS`. |
| `queue_full` | All waiting slots are taken. Check `mokeql_admission_in_flight` and `mokeql_admission_waiting`. Size concurrency for what the node and its connectors can sustain. Size the queue for short bursts. |
| `wait_timeout` | A request waited too long for admission. Keep the wait below the client's latency budget. A larger queue alone cannot make the connector finish sooner. |

All four connection and admission limits must be positive. Start with the
defaults and compare p50, p99 and rejection counts under representative
traffic before changing them.

For distributed traces, set `OTLP_ENDPOINT` to your collector's OTLP gRPC
endpoint and choose an `OTEL_SERVICE_NAME` that identifies this deployment.
The exporter uses its own default endpoint when none is supplied.
