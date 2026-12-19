# Command reference

[Documentation](../README.md) · [Quick starts](../quick-start.md) · [Parser](../../crates/engine/bin/engine/main.rs)

Signatures use capitals for values and brackets for optional arguments.
Use `--help` after any command for its usage and `mokeql --version` for
the build version. A command-line value overrides its environment variable.
Invalid arguments exit with status 2.

## mokeql

`mokeql --metadata-path FILE --authn-config-path FILE [OPTIONS]`
starts the [HTTP server](../learn.md#transports). It loads both files before
listening. A startup error stops the process. On Unix, [reload](../metadata-reload.md)
rereads metadata. Restart for changes to startup options.

## mcp-stdio

`mokeql mcp-stdio --metadata-path FILE --authn-config-path FILE --role ROLE`
serves one [trusted child process](../learn.md#transports). The same path
variables work here. The child writes one JSON-RPC reply per request to
stdout. EOF ends the process. [Configuration errors](../mcp-stdio.md)
and oversized messages exit with status 1.

### --role

`--role ROLE` must match the fixed [role](../learn.md#roles-and-session-variables)
in the local v3 or v4 noAuth file. Required for stdio only.

## migrate

`mokeql migrate PATH [--output PATH | --in-place]` runs the
[metadata converter](../learn.md#metadata-converter) on a file or directory.
It prints a report by default. See [conversion rules and exit codes](../self-hosting.md#migrate-existing-metadata).

### --output

`-o PATH` or `--output PATH` writes a [converted copy](../learn.md#metadata-converter).
Choose a destination outside the source tree for directory input.

### --in-place

`--in-place` replaces changed files during [conversion](../learn.md#metadata-converter).
Back up the input first. Conflicts with `--output`.

## release

`mokeql release SUBCOMMAND` runs a [permissions review](../learn.md#release-review-and-preview).
Success prints a report. A failed review prints the failure class and exits 1.
None of these commands publishes changes.

### diff

`mokeql release diff BASE CANDIDATE` compares two metadata paths offline.
Read the [digest and permission changes](../metadata/release-review.md#inspect-the-change-offline)
before approving a [metadata version](../learn.md#metadata-version).

### grant-diff

`mokeql release grant-diff BASE CANDIDATE` validates two operator grant files
and reports changes in [preview access](../learn.md#release-review-and-preview).
See [grant review](../operator-grants.md#review-offline).

### validate

`mokeql release validate METADATA --authn-config-path FILE --probes FILE`
checks the candidate against startup authentication and the live
[entitlement provider](../learn.md#principals-and-entitlements).
A mismatch fails review. Both flags are required.

#### release validate --authn-config-path

`--authn-config-path FILE` reads the startup [authentication](../learn.md#roles-and-session-variables)
JSON to validate against the candidate. Pass the path explicitly.

#### --probes

`--probes FILE` reads private JSON with test subjects and expected rows for
[release review](../learn.md#release-review-and-preview). Include
[narrow, empty and missing cases](../metadata/release-review.md#validate-the-reviewed-candidate).

## preview

`mokeql preview --endpoint URL --ca FILE --identity FILE --token-file FILE --request FILE [--protocol-version VERSION]`
runs one [private preview](../learn.md#release-review-and-preview).
Requires a Unix build with `private-preview`. All flags except
[`--protocol-version`](#--protocol-version) are required. Success prints the reply.
Denial or transport failure exits 1 with `preview unavailable or denied`.

### --endpoint

`--endpoint URL` selects the [private listener](../learn.md#release-review-and-preview).
Use HTTPS with the exact path `/graphql` or `/mcp`. Omit credentials, query and fragment.

### --ca

`--ca FILE` supplies the PEM certificate for the server CA. The
[preview client](../learn.md#release-review-and-preview) disables built-in roots.

### --identity

`--identity FILE` supplies the client certificate chain and private key
in one PEM file for the [preview connection](../learn.md#release-review-and-preview).

### --token-file

`--token-file FILE` reads the operator's [preview](../learn.md#release-review-and-preview)
bearer token. Supply only the token. The client trims trailing whitespace.

### --request

`--request FILE` sends the complete private [JSON request](../preview-listener.md#run-one-preview)
for a GraphQL read or MCP [tool list](../learn.md#per-role-catalog).

### --protocol-version

`--protocol-version VERSION` selects the [protocol era](../learn.md#transports)
for MCP discovery. Accepts `2026-07-28` (default) or `2025-11-25`.
The GraphQL request ignores this setting.

## Startup options

### --metadata-path

`METADATA_PATH` supplies the required [OpenDD file](../learn.md#opendd-metadata).
Relative entitlement file paths resolve from its directory.

### --authn-config-path

`AUTHN_CONFIG_PATH` supplies the required [authentication](../learn.md#roles-and-session-variables)
JSON file. See [shared deployments](../self-hosting.md#configure-authentication).

### --host

`HOST` sets the [listener](../learn.md#transports) IP. Default `::`.
Use `127.0.0.1` for IPv4 loopback.

### --port

`PORT` sets the [HTTP](../learn.md#transports) port. Default 3000.

### --introspection-metadata

`INTROSPECTION_METADATA_FILE` optionally publishes a separate file through
[unauthenticated routes](http.md#metadata). It stays fixed across
[metadata versions](../learn.md#metadata-version).

### --auth-mode-header

`AUTH_MODE_HEADER` names the [authentication](../learn.md#roles-and-session-variables)
mode selector. Default `X-MokeQL-Auth-Mode`.

### --enable-cors

`ENABLE_CORS` enables browser preflight handling and CORS response headers
for [HTTP](../learn.md#transports). Off by default.

### --cors-allow-origin

`CORS_ALLOW_ORIGIN` accepts comma-separated origins with CORS enabled.
The empty default permits all origins at the CORS layer.

[HTTP MCP](../learn.md#transports) checks `Origin` before authentication
even when CORS is off. Requests without `Origin` pass this check. With an
empty list, only HTTP or HTTPS origins on `localhost`, `127.0.0.1` or
`[::1]` pass. Otherwise the origin must match a configured entry.
A rejected origin returns HTTP 403.

### --request-body-limit

`--request-body-limit BYTES` or `REQUEST_BODY_LIMIT` sets the limit on
base routes and HTTP MCP. [Stdio](../learn.md#transports) accepts only
the environment variable and applies it per message. Default 10485760 bytes.

### --ndc-response-size-limit

`NDC_RESPONSE_SIZE_LIMIT` bounds a [connector](../learn.md#data-connectors)
response in bytes. Default 31457280.

### --coalesce

`MOKEQL_COALESCE` defaults to `on`. Only `off` disables
[request coalescing](../learn.md#request-coalescing). Check the
[no-epoch bypass](../metadata/cache-policy.md#runtime) before disabling it.

### --cache

`MOKEQL_CACHE` defaults to `on`, allowing model policies.
Only `off` disables the [result cache](../learn.md#result-cache)
and its counters. [Policy validation](../metadata/cache-policy.md#runtime) still runs.

### --metrics-role-labels

`MOKEQL_METRICS_ROLE_LABELS` accepts `off` (default) or `on`.
Protect [metrics](http.md#metrics) before exposing [role](../learn.md#roles-and-session-variables)
names on result-cache counters.

### --max-connections

`MOKEQL_MAX_CONNECTIONS` bounds open connections per node, including idle ones.
Default 65536. All four [capacity limits](../learn.md#admission-control) must be positive.

### --max-in-flight

`MOKEQL_MAX_IN_FLIGHT` limits [active requests](../learn.md#admission-control)
per node. Default 256.

### --max-queued

`MOKEQL_MAX_QUEUED` limits requests [waiting for admission](../learn.md#admission-control).
Default 512.

### --max-queue-wait-ms

`MOKEQL_MAX_QUEUE_WAIT_MS` bounds [queue time](../learn.md#admission-control)
in milliseconds. Default 10.

### --otlp-endpoint

`OTLP_ENDPOINT` sets the OTLP gRPC collector URL for
[stage traces](../learn.md#end-to-end-latency). Unset uses the exporter default.

### --otel-service-name

`OTEL_SERVICE_NAME` labels [traces](../learn.md#end-to-end-latency).
Default `ddn-engine`.

### --export-traces-stdout

`EXPORT_TRACES_STDOUT` also prints traces to stdout. Off by default.
Keep off when collecting [audit records](../learn.md#audit-records).

### --expose-internal-errors

`EXPOSE_INTERNAL_ERRORS` includes internal details in [client](../learn.md#transports)
errors. Off by default. Keep disabled outside development.

### --unstable-feature

`UNSTABLE_FEATURES` accepts comma-separated internal feature names.
Default empty. [Entitlement providers](../learn.md#principals-and-entitlements)
need no unstable feature.

### --rollback-decision-ms

Pass the UTC Unix millisecond timestamp of the decision together with
`--rollback-probes` for an [emergency restart](../metadata/release-review.md#emergency-rollback)
of a reviewed [metadata version](../learn.md#metadata-version).

### --rollback-probes

Path to the restored [provider's](../learn.md#principals-and-entitlements)
private validation cases. Requires `--rollback-decision-ms`.

## Environment only

### MOKEQL_MCP_OAUTH_RESOURCE

Set the public HTTPS resource URL to enable [OAuth protection](../mcp-oauth.md#enable-protection)
for [HTTP MCP](../learn.md#transports). If auth v4 also sets the resource,
both values must agree.

### MOKEQL_APPROVED_RELEASE_FILE

Path to the independent [release approval](../metadata/release-review.md#publish-the-reviewed-bytes).
A mismatch blocks [publication](../learn.md#metadata-version).

### MOKEQL_PREVIEW_CONFIG

Path to the [private listener settings](../preview-listener.md#start-and-verify)
for [preview](../learn.md#release-review-and-preview). Disabled by default.

### MOKEQL_AUDIT_LOG

Set to `on` to emit [HTTP audit records](../learn.md#audit-records) on stdout.
See [accepted values and failure behavior](../audit.md#http-audit-log).

### MOKEQL_WRITE_JOURNAL

JSON Lines path for the [write journal](../audit.md#durable-mcp-write-journal).
This [audit](../learn.md#audit-records) setting cannot enable MCP writes.

### MOKEQL_WRITE_CHECKPOINT

Binary checkpoint path paired with the [journal](../learn.md#audit-records).
See [recovery](../audit.md#recovery-after-an-interrupted-append).
