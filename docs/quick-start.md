# Quick starts

Use the same [Notes model](learn.md#models-and-commands) in each example.
The sample connector address is a placeholder. These checks need no database.

## Install

Use a private Linux amd64 host with Git, Bash, curl, jq, rustup and the
[build dependencies](self-hosting.md#build-from-source). In a fresh shell,
build [`mokeql`](reference/cli.md#mokeql) from the same checkout as the fixtures.
Run the remaining commands in that directory and shell.

```bash
git clone --depth 1 https://github.com/pyowell/mokeql.git
cd mokeql
cargo build --locked --release --bin mokeql
bin=./target/release/mokeql
metadata=crates/engine/tests/mokeql_names/metadata.json
auth=crates/engine/tests/mcp_stdio/user.json
"$bin" --version
```

For [stdio](#mcp-over-stdio), [conversion](#metadata-converter) or
[release review](#release-review), skip the server.

## Start HTTP

The [sample auth file](../crates/engine/tests/mcp_stdio/user.json) gives
every caller the [role](learn.md#roles-and-session-variables) `user`.
Keep the [server](reference/cli.md#mokeql) private. Leave port 3000 free.
Wait for [`/health`](reference/http.md#health) to return 200.

```bash
base=http://127.0.0.1:3000
"$bin" --host 127.0.0.1 --port 3000 --metadata-path "$metadata" \
  --authn-config-path "$auth" &
pid=$!
curl -fsS --retry 15 --retry-all-errors --retry-delay 1 \
  -o /dev/null -w '%{http_code}\n' "$base/health"
```

## GraphQL

[Start HTTP](#start-http). Ask [`/graphql`](reference/http.md#graphql)
for the [schema](learn.md#schema) and check that the only query field is `notes`.

```bash
curl -fsS "$base/graphql" -H 'Content-Type: application/json' \
  -d '{"query":"{ __schema { queryType { fields { name } } } }"}' |
  jq -e '.errors == null and [.data.__schema.queryType.fields[].name] == ["notes"]'
```

Expect `true`. [Stop HTTP](#stop-http) or try the next request.

## GraphQL over WebSocket

[Start HTTP](#start-http). In a WebSocket client, connect to
[`ws://127.0.0.1:3000/graphql`](reference/http.md#graphql) with subprotocol
`graphql-transport-ws`. Send this text frame.

```json
{"type":"connection_init"}
```

Wait for `connection_ack`, then ask for the [schema](learn.md#schema)
root type in a second frame.

```json
{"type":"subscribe","id":"one","payload":{"query":"{ __typename }"}}
```

Expect a `next` message for `one` with `payload.data.__typename`.
Close the socket and [stop HTTP](#stop-http).

## JSON:API

[Start HTTP](#start-http). Read the [OpenAPI schema](learn.md#schema) from
[`/v1/jsonapi/__schema`](reference/http.md#__schema).
Expect [`/v1/rest/default/Notes`](reference/http.md#v1rest).

```bash
curl -fsS "$base/v1/jsonapi/__schema" |
  jq -er '.paths | keys[] | select(. == "/v1/rest/default/Notes")'
```

[Stop HTTP](#stop-http) or try the next request.

## MCP over HTTP

[Start HTTP](#start-http). Send [`tools/list`](reference/mcp.md#toolslist)
to [`/mcp`](reference/http.md#mcp). Expect one [tool](learn.md#tools),
[`query_notes`](reference/mcp.md#query_model).

```bash
curl -fsS "$base/mcp" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'MCP-Protocol-Version: 2026-07-28' -H 'Mcp-Method: tools/list' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{
    "io.modelcontextprotocol/protocolVersion":"2026-07-28",
    "io.modelcontextprotocol/clientCapabilities":{}}}}' |
  jq -er '.result.tools | map(.name) | select(. == ["query_notes"])[]'
```

[Stop HTTP](#stop-http). To call a tool with live data, use the
[Chinook example](self-hosting.md#discover-tools-call-one-and-read-a-model-card).

## Stop HTTP

If no trace collector is running, shutdown can log a connection error from
the [trace exporter](reference/cli.md#--otlp-endpoint). The server can
still exit successfully. Check the exit status of `wait`.

```bash
kill -TERM "$pid"
wait "$pid"
```

## MCP over stdio

After [install](#install), pipe one [`tools/list`](reference/mcp.md#toolslist)
request into [`mcp-stdio`](reference/cli.md#mcp-stdio).
Keep the JSON on one line. Expect [`query_notes`](reference/mcp.md#query_model)
and the [child process](learn.md#transports) to exit.

```bash
"$bin" mcp-stdio --metadata-path "$metadata" --authn-config-path "$auth" --role user <<'RPC' |
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
RPC
  jq -er '.result.tools | map(.name) | select(. == ["query_notes"])[]'
```

## Metadata converter

After [install](#install), check the sample auth file with
[`migrate`](reference/cli.md#migrate). The [metadata converter](learn.md#metadata-converter)
should find no names to review. Expect exit status zero.

```bash
"$bin" migrate "$auth" && echo 'Check passed'
```

## Release review

After [install](#install), use [`release diff`](reference/cli.md#diff)
to check a [permission change](learn.md#release-review-and-preview).
Remove the editor's access to Articles in a temporary copy only.

```bash
candidate=$(mktemp)
jq 'del(.subgraphs[].objects[] | select(.kind == "ModelPermissions" and
  .definition.modelName == "Articles"))' \
  "$metadata" > "$candidate"
"$bin" release diff "$metadata" "$candidate"
rm -- "$candidate"
```

Look for a removed model permission for `editor` on `default:Articles`.
The active server is unchanged.
