# Build and configure the single-node Postgres connector

The connector runs ordinary NDC queries with leases off. Working-set
storage is available for qualification only. See the
[working set deployment limits](learn.md#working-sets).

## Build a local image

From the repository root on a Linux build host with Docker, use the
vendored workspace as the build context. The image contains the server
and license. Its default user is UID 10001.

```sh
docker build --iidfile /tmp/mokeql-postgres.iid connectors/postgres
docker run --rm "$(cat /tmp/mokeql-postgres.iid)" serve --help
```

Mount a connector configuration directory at `/etc/connector` read-only.
Use a static connection URI from the runtime environment. For example,
if the configuration references `CONNECTION_URI`, inject that variable
from your runtime secret manager. Keep credentials out of the build context.
The [configuration CLI](../connectors/postgres/crates/cli/readme.md)
can initialize and introspect a configuration.

```sh
docker run --rm -p 127.0.0.1:8080:8080 \
  -v "$CONFIG_DIR:/etc/connector:ro" -e CONNECTION_URI \
  "$(cat /tmp/mokeql-postgres.iid)"
```

The image supplies `serve --configuration /etc/connector`. To use a
different directory, override the command with `serve` and set
`MOKEQL_CONFIGURATION_DIRECTORY`. Other optional settings are
`MOKEQL_CONNECTOR_HOST`, `MOKEQL_CONNECTOR_PORT` (8080),
`MOKEQL_MAX_REQUEST_SIZE` (bytes), and `MOKEQL_SERVICE_TOKEN_SECRET`
for HTTP bearer authentication. The CLI uses `MOKEQL_PLUGIN_CONNECTOR_CONTEXT_PATH`.
The optional protocol version header is `x-mokeql-ndc-version`.

## Opt in to leases

Use one static Postgres source with TEMP privileges and a direct connection.
Keep the HTTP endpoint private. The connector holds one backend and one
open transaction per lease. Long transactions can delay vacuum. Budget
connections and choose short enough lifetimes for your workload.

**Avoid transaction and statement poolers.** They can switch backends or
reset transaction state. The connector generates a fresh random hexadecimal
suffix for each `pg_temp.mokeql_rows_<hex>` table and checks the backend
PID. A mismatch or missing table ends the lease. The engine cannot resume
the snapshot. A transaction pooler that pins a backend for the transaction
would tie it up for the entire lease.

1. Mount an **exclusive** directory in both processes, owned by their
   shared Unix UID and mode 0700. Use a trusted parent directory. Only
   those two processes should have access. Set `MOKEQL_LEASE_DIR` to its
   absolute path inside the connector. A socket named `leases.sock` grants
   access to private snapshots independently of HTTP authentication.
2. Supply `MOKEQL_LEASE_LIMITS` as one JSON object. These are the tiny
   qualification values. They are unsuitable for production.

   ```json
   {"leases":2,"rows":12,"bytes":128,"total_rows":13,"total_bytes":160,"seconds":4}
   ```

   All fields are required positive integers. `leases` limits concurrent
   sessions. `rows` and `bytes` apply to one snapshot. The two totals
   apply across the connector and must cover one full snapshot. Bytes
   count the compact JSON array, including punctuation. Allow at least
   three bytes. Size memory separately for uploads and page buffers.
   `seconds` (1 through 86400) bounds the time from creation or the
   most recent committed renewal. Set it above the engine's 15-minute
   idle period to avoid earlier lease loss. The test deliberately uses
   a shorter deadline.
3. Restart. Verify that `GET /capabilities` has exactly the four empty
   objects `create`, `ordered_page`, `renew` and `drop` under
   `capabilities.query.working_sets`. The offline schema printer does
   not qualify a running listener. Invalid settings fail startup.

Every lease has a private session temp table. Pages read up to 1,000
consecutive ordinals. The connector refuses excess work without evicting
another lease. It discards the connection on failure, expiry or release.
Disconnect rolls back the table and commit drops it. Postgres also enforces
an idle-in-transaction timeout. A restart loses every snapshot. The startup
sweep removes the previous socket under a directory lock. A periodic
check detects disconnected sessions even without client traffic.

To disable, unset `MOKEQL_LEASE_LIMITS` and restart. No lease listener,
timer or database probe runs. The stock Compose configuration is unchanged.

## Verify on boat

Run `.github/boat/run cargo xtask postgres-connector` from the repository
root after checking starts. The isolated job uses synthetic Chinook
data, throwaway credentials, a digest-pinned v3.1.1 stock control and two
local binaries.
See [the implementation note](adr/0029/as-built/297-vendored-postgres-connector.md)
for the lease protocol, deadlines and outstanding decisions.
