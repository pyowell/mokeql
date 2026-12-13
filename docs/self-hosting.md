# Self-hosting MokeQL

Run one `mokeql` process with OpenDD metadata, an authentication config and
access to your data connectors. It serves GraphQL, JSON:API and MCP on one
HTTP port. This walkthrough reads the same Chinook album through GraphQL
and read-only MCP, then repeats the MCP requests as a restricted role.

- [Prepare a private Linux host](#prepare-a-private-linux-host)
- [Choose an installation](#choose-an-installation)
- [Try Postgres with the Chinook sample](#try-postgres-with-the-chinook-sample)
- [Check both frontends](#check-both-frontends)
- [Remove the sample](#remove-the-sample)
- [Configure the server](#configure-the-server)
- [Configure authentication](#configure-authentication)
- [Connect an AI client](#connect-an-ai-client)
- [Migrate existing metadata](#migrate-existing-metadata)
- [Operate a node](#operate-a-node)

## Prepare a private Linux host

Use a disposable Linux amd64 host with Bash, Git, curl with
`--retry-all-errors`, jq, GNU coreutils,
tar, gzip and a running Docker Engine with Compose supporting `!override`
and `!reset`. The [verification run](adr/0004/as-built/215-self-host-verification.md)
used Ubuntu 24.04, Docker 29 and Compose 5.3.1. Allow outbound access for
the checkout, images and build dependencies. Leave ports 3000 and 8080 free.

**Keep the host and its Docker network private.** The sample grants every
caller `admin` through `noAuth`. Use only the sample data here. Before
sharing a deployment, [configure authentication](#configure-authentication)
and [terminate TLS at a proxy](#operate-a-node).

Start in an empty directory. The checkout supplies the sample files even
when you run a binary. These commands pin the verified revision. Run the
blocks for your chosen path in one dedicated Bash session or script.
Keep the same working directory after checkout. Bash will exit on a
failed check so a later success cannot hide it.

```bash
set -euo pipefail
git init -q mokeql
cd mokeql
git fetch -q --depth 1 https://github.com/pyowell/mokeql.git e03fa484e9e5a50ee0015d307eeca4801d7a31d9
git checkout -q --detach FETCH_HEAD
git rev-parse HEAD
```

Create a temporary directory and a unique Compose project so the database
starts with a new volume. Keep `work` and `project` for cleanup.

```bash
work=$(mktemp -d)
project=chinook-$(cat /proc/sys/kernel/random/uuid)
base=http://127.0.0.1:3000
mkdir "$work/config"
chmod 755 "$work/config"
```

## Choose an installation

| Path | Steps |
| --- | --- |
| Production image | [Build the image](#build-the-production-image), then [use the container](#run-in-docker). |
| Local Linux archive | [Build the image](#build-the-production-image), [package and verify](#package-and-verify-the-linux-archive), then [use the host](#run-on-the-host). |
| Source fallback | [Build from source](#build-from-source), then [use the host](#run-on-the-host). |

### Build the production image

Build the [production Dockerfile](../docker/production/Dockerfile) at the
checkout revision. The root Dockerfile is for development. This creates
a local image tagged with the short revision.

```bash
version=local-$(git rev-parse --short=12 HEAD)
image=mokeql:$version
docker build --platform linux/amd64 -f docker/production/Dockerfile \
  --build-arg RELEASE_VERSION="$version" -t "$image" .
docker run --rm "$image" --version
```

For the image path, skip to [Run in Docker](#run-in-docker).

### Package and verify the Linux archive

No public release was available for this check. This is **local packaging**
using the [release workflow](../.github/workflows/release.yml) layout.
Copy the executable and attribution files from the image you just built.
The temporary container stays stopped.

```bash
mkdir "$work/bundle" "$work/dist" "$work/unpacked"
container=$(docker create "$image")
docker cp "$container:/usr/local/bin/mokeql" "$work/bundle/"
docker cp "$container:/usr/share/doc/mokeql/." "$work/bundle/"
docker rm "$container"
archive="mokeql-$version-linux-amd64.tar.gz"
tar -czf "$work/dist/$archive" -C "$work/bundle" mokeql LICENSE NOTICE
(cd "$work/dist" && sha256sum "$archive" > SHA256SUMS)
```

Verify the checksum **before** extraction. Expect the archive name followed
by `OK`, two silent comparisons and `mokeql local-e03fa484e9e5`. A checksum
checks integrity. It does not authenticate the publisher.

```bash
(cd "$work/dist" && sha256sum --check SHA256SUMS) &&
  tar -xzf "$work/dist/$archive" -C "$work/unpacked"
cmp LICENSE "$work/unpacked/LICENSE"
cmp NOTICE "$work/unpacked/NOTICE"
bin="$work/unpacked/mokeql"
"$bin" --version
test "$("$bin" --version)" = "mokeql $version"
```

For a published tag, use the [release download instructions](release.md#verify-a-download)
in an empty directory and the matching checkout for the fixtures. Set `bin`
to the absolute path of the verified executable. The public download path
was unverified. Continue with [Run on the host](#run-on-the-host).

### Build from source

On Ubuntu with rustup and sudo, install the build dependencies and use the
[pinned Rust toolchain](../rust-toolchain.toml) (1.94.1). Leave
`RELEASE_VERSION` unset so the release build takes its version from Git.
Disabling rustup self-update also works with a system-managed rustup.

```bash
sudo apt-get update -qq
sudo apt-get install -y build-essential pkg-config libssl-dev protobuf-compiler lld
rustup toolchain install --no-self-update
cargo build --locked --release --bin mokeql
bin=./target/release/mokeql
"$bin" --version
```

### Run on the host

For the archive or source build, define these commands. The binary uses
the connector's published loopback port. The first argument to `start`
names the metadata file and the second names the auth config.

```bash
connector=http://127.0.0.1:8080
start() {
  "$bin" --host 127.0.0.1 --port 3000 \
    --metadata-path "$config/$1" --authn-config-path "$config/$2" \
    > "$work/engine.log" 2>&1 &
  pid=$!
}
stop() {
  kill -TERM "$pid"
  wait "$pid"
}
wait_for_failure() {
  status=0
  wait "$pid" || status=$?
}
```

Skip to [Try Postgres](#try-postgres-with-the-chinook-sample).

### Run in Docker

For the image, define these commands instead. The engine joins the
example's Compose network. Its connector is `http://ndc:8080`, where
`ndc` is the network alias defined below. Loopback inside the container
leads back to the engine. Publish the engine only on host loopback and
mount the config directory read-only.

```bash
connector=http://ndc:8080
start() {
  cid=$(docker run -d --network "${project}_default" -p 127.0.0.1:3000:3000 \
    -v "$config:/config:ro" "$image" \
    --metadata-path "/config/$1" --authn-config-path "/config/$2")
}
stop() {
  docker stop "$cid"
  docker rm "$cid"
}
wait_for_failure() {
  status=$(docker wait "$cid")
  docker logs "$cid" > "$work/engine.log" 2>&1
  docker rm "$cid"
}
```

## Try Postgres with the Chinook sample

All three paths continue here. The override removes the Postgres port
mapping and replaces the connector's mapping. Without it the development
Compose file publishes both ports on all interfaces. The Compose health
check waits for database initialization. Check the seed row and wait for
`ndc-postgres` to advertise query support before starting MokeQL.

```bash
cat > "$work/private.yaml" <<'YAML'
services:
  postgres:
    ports: !reset []
  postgres_connector_ndc_v01:
    ports: !override ["127.0.0.1:8080:8080"]
    networks:
      default:
        aliases: [ndc]
YAML
stack() {
  docker compose -p "$project" -f docker-compose.yaml -f "$work/private.yaml" "$@"
}
stack up --wait --wait-timeout 120 postgres postgres_connector_ndc_v01
stack exec -T postgres psql -U postgres -Atc \
  'SELECT "Title" FROM "Album" WHERE "AlbumId" = 1' |
  grep -Fx 'For Those About To Rock We Salute You'
curl -fsS --retry 15 --retry-all-errors --retry-delay 1 --max-time 3 \
  http://127.0.0.1:8080/capabilities | jq -e '.capabilities.query != null'
```

Expect `For Those About To Rock We Salute You` and `true`. If initialization
fails, inspect `stack logs postgres postgres_connector_ndc_v01` privately.
An existing database volume skips initialization. [Remove this sample](#remove-the-sample)
and use a fresh project for a clean retry.

### Assemble the sample configuration

As in the [Chinook workload](../crates/latency-harness/workloads/chinook.json),
keep the models file's version and flags and append the connector subgraphs.
The `Albums` model maps to the `Album` collection on connector `db`.
Set the `DataConnectorLink` URL for the chosen path and update the Tracks
permission in the generated copy to use `x-mokeql-track-id`.

```bash
config="$work/config"
install -m 644 static/auth/noauth_config_v3.json "$config/admin.json"
jq '.definition.mode.noAuth.role = "user_relationship"' \
  "$config/admin.json" > "$config/restricted.json"

fixtures=crates/engine/tests/execute
jq -s --arg url "$connector" '
  .[1].subgraphs as $links | .[0] | .subgraphs += $links |
  (.subgraphs[].objects[] | select(.kind == "DataConnectorLink" and
    .definition.name == "db").definition.url.singleUrl.value) = $url |
  (.subgraphs[].objects[] | select(.kind == "ModelPermissions" and
    .definition.modelName == "Tracks").definition.permissions[] |
    select(.role == "user").select.filter.fieldComparison.value.sessionVariable)
    = "x-mokeql-track-id"
' "$fixtures/models/select_many/permission_filter/relationships/object/metadata.json" \
  "$fixtures/common_metadata/postgres_connector_ndc_v01_schema.json" \
  > "$config/chinook.json"
chmod 644 "$config/"*.json
```

The image runs as UID 65532. A read-only mount preserves file permissions.
A private file (mode `0600` owned by another user) or a directory the UID
cannot traverse causes `Permission denied` at startup. The sample uses
`0755` for the mounted directory and `0644` for these public fixtures.
For real credentials grant access only to the runtime identity.

### Check failed startup and restart

Deliberately pass the readable auth file as metadata. Expect `Exit 1` and
the startup diagnostic in the log. A different nonzero status, such as a
file permission failure, fails this check.

```bash
start admin.json admin.json
wait_for_failure
echo "Exit $status"
test "$status" = 1
grep -Fq 'Error while starting up the engine:' "$work/engine.log"
```

Restart with the assembled metadata. The first probe can see a refused
connection or a reset while Docker is forwarding to a starting process.
Retry these read-only probes for a bounded time. Expect `Health 200`.
If the retries run out, inspect
`docker logs "$cid"` for the image or `cat "$work/engine.log"` for the host.

```bash
health() {
  local code
  code=$(curl -fs --retry 20 --retry-all-errors --retry-delay 1 --max-time 3 \
    -o /dev/null -w '%{http_code}' "$base/health")
  echo "Health $code"
  test "$code" = 200
}
start chinook.json admin.json
health
```

**Image only.** Check the running UID, the mount's write flag and Docker's
own health probe. Expect `UID 65532`, a silent check for `false` and `healthy`.

```bash
uid=$(docker exec "$cid" id -u)
echo "UID $uid"
test "$uid" = 65532
test "$(docker inspect -f '{{(index .Mounts 0).RW}}' "$cid")" = false
for i in {1..30}; do
  state=$(docker inspect -f '{{.State.Health.Status}}' "$cid")
  if [[ $state == healthy ]]; then break; fi
  sleep 1
done
echo "$state"
test "$state" = healthy
```

## Check both frontends

Health checks the listener's capacity. A wrong connector URL can still give
you a healthy engine and an HTTP 200 GraphQL response containing errors.
Check the body against the seeded row.

```bash
expected='{"AlbumId":1,"Title":"For Those About To Rock We Salute You"}'
curl -fsS "$base/graphql" -H 'Content-Type: application/json' \
  --data '{"query":"query AlbumById { AlbumByID(AlbumId: 1) { AlbumId Title } }"}' |
  jq -e --argjson album "$expected" '
    select(.errors == null and .data.AlbumByID == $album) | .data.AlbumByID'
```

### Discover tools, call one and read a model card

For MCP over Streamable HTTP, mirror the method and the tool name or
resource URI in the headers. Supply the protocol version and client
capabilities on each request. The `result` helper rejects JSON-RPC errors
and tool errors even at HTTP 200.

```bash
rpc() {
  local method=$1 params=$2 name
  name=$(jq -r '.name // .uri // empty' <<< "$params")
  jq -n --arg method "$method" --argjson params "$params" '{
    jsonrpc:"2.0", id:1, method:$method, params:($params + {_meta:{
      "io.modelcontextprotocol/protocolVersion":"2026-07-28",
      "io.modelcontextprotocol/clientCapabilities":{}
    }})
  }' | curl -fsS "$base/mcp" -H 'Content-Type: application/json' \
    -H 'Accept: application/json, text/event-stream' \
    -H 'MCP-Protocol-Version: 2026-07-28' -H "Mcp-Method: $method" \
    -H "Mcp-Name: $name" --data-binary @-
}
result() {
  jq -e 'select(.id == 1 and .error == null and .result.isError != true) | .result'
}

rpc server/discover '{}' | result | jq -e '.supportedVersions | index("2026-07-28") != null'
rpc tools/list '{}' | result | jq -e '.tools[].name | select(. == "get_albums_by_album_id")'

call='{"name":"get_albums_by_album_id","arguments":{"album_id":1,"fields":["AlbumId","Title"]}}'
rpc tools/call "$call" | result | jq -e --argjson album "$expected" '
  .structuredContent.row | select(. == $album)'

card='{"uri":"mokeql://model/Albums"}'
rpc resources/read "$card" | result | jq -e '
  .contents[0].text | startswith("# Albums\n") and contains("`Title`")'
```

Expect `true` for discovery, `"get_albums_by_album_id"` in the tool list,
then the same object as GraphQL and `true` for the Albums card's heading
and Title field. Both lookups must print this row.

```json
{"AlbumId":1,"Title":"For Those About To Rock We Salute You"}
```

### Check a restricted role

Stop the admin instance and restart with the second auth config.
`noAuth` fixes the role in the file. The `user_relationship` per-role
catalog should list only the two Tracks tools. Repeat the same call and
card read to check that neither returns album data.

```bash
stop
start chinook.json restricted.json
health
rpc tools/list '{}' | result | jq -e '
  [.tools[].name] | sort == ["get_tracks_by_track_id_opendd","query_tracks"]'
denied() {
  jq -e 'select(.result == null and .error.code == -32602) | .error.code'
}
rpc tools/call "$call" | denied
rpc resources/read "$card" | denied
```

Expect `Health 200`, `true` and two JSON-RPC errors with code `-32602`.
The errors are expected only for these denied requests.

## Remove the sample

Stop the current instance, remove the example's Compose project including
its database volume, and remove the temporary files. If you stopped early,
run only the steps for resources you started. Skip `stop` if the engine
already exited. For a stopped image container use `docker rm "$cid"`.

```bash
stop
stack down --volumes
rm -r -- "$work"
```

If a check aborted the session, discard the disposable host before retrying.
Normal teardown leaves the checkout and any build outputs. If you built the local
image solely for this run, remove its tag with `docker image rm "$image"`.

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
| `--cache` | `MOKEQL_CACHE` | `on` | Allow [CachePolicy](metadata/cache-policy.md) for MCP reads. Only the exact value `off` disables result caching and its metrics. Models without a policy stay uncached. |
| `--metrics-role-labels` | `MOKEQL_METRICS_ROLE_LABELS` | `off` | Set to `on` to expose configured role names on both result-cache counters. **Enable only when a network allow list or authentication protects `/metrics`.** |
| — | `MOKEQL_AUDIT_LOG` | `off` | Set to `on` for the [HTTP audit log](audit.md) on stdout. Unrecognized values warn and leave auditing off. |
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

Use the [Chinook checks](#discover-tools-call-one-and-read-a-model-card)
for a complete discovery, tool call and resource read over HTTP.

MCP v1 is read-only. Discovery and calls respect the caller's permissions.
Commands backed by functions can be tools. Procedures and mutations are
unavailable. By default, the engine chooses the tool set separately for
each role using these thresholds.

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
function summaries. By default the catalog cuts metadata descriptions to **400
characters**.

## Migrate existing metadata

With the executable on your `PATH`, run `mokeql migrate <PATH>` on an
OpenDD metadata or auth config JSON file.
For a directory it visits `.json` files recursively, skipping names that
start with a dot. The default is report-only. Review the report before
choosing one of the two write modes.

```sh
mokeql migrate --help
mokeql migrate metadata.json
mokeql migrate metadata.json --output converted.json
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
the engine. Use a JWT or webhook config on the engine and require
authentication for both frontends. Forward `Authorization`, `x-mokeql-role`,
`Origin`, `Accept`, `Content-Type`, `MCP-Protocol-Version`, `Mcp-Method` and
`Mcp-Name`. Preserve `x-mokeql-auth-mode` when using alternative modes.
Expose only the routes clients need. Restrict access to `/metrics`,
`/health` and the optional metadata routes, which have no engine
authentication.

### Distinguish a full node from a busy one

| Signal | What it means |
| --- | --- |
| `GET /health` | HTTP 200 below the connection bound. At the bound it returns an empty 503, even on an existing connection. The probe's own connection counts. A full admission queue alone leaves health at 200. |
| `GET /metrics` | Prometheus text for connections, admission, the verified-token cache and, when enabled, coalescing. Available even on a full node. |
| `mokeql_result_cache_total{model,event}` | GraphQL and MCP hits, misses, bypasses and coalesced calls for models with a policy. Counts sum across roles by default and reset on reload. |
| `mokeql_result_cache_evictions_total{model,cause}` | Evictions due to expiry, size pressure or local writes. Counts sum across roles by default and reset on reload. |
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
