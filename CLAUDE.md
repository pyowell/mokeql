<!-- MokeQL modified this upstream file: adds how to build, test and run CI on boat sandboxes -->
# MokeQL

Before pushing: `.github/boat/run cargo xtask pr`

Editing a file that came from upstream: give it the one-line MokeQL notice; `MOKEQL_PATCHES.md` is generated from the notices, never edited by hand (`cargo xtask patches`, `docs/adr/0012-patch-list-generated-from-notices-in-files.md`).

## Cloud sandboxes (Boat)

Builds, tests and CI run on throwaway [boat](https://docs.boat.dev/llms.txt) sandboxes and boat's GitHub Actions runners, never on this Mac: no `cargo build`/`cargo test`, no `target/`, no Docker here. Limits: run `boat limits`; never quote them from memory. `.github/boat/README.md` has the details.

`.github/boat/run <command>` starts a `large` sandbox, copies this worktree into it (committed or not), installs the toolchain (`.github/boat/setup`), runs the command with `CI=true`, deletes the sandbox and exits with the command's status. Run it from the worktree:

| What | Command |
| --- | --- |
| Offline tests only (extra arguments go to cargo-nextest) | `.github/boat/run cargo xtask offline -p open-dds` |
| One crate's build | `BOAT_TYPE=default .github/boat/run cargo check -p engine --locked` |

- `cargo xtask pr` leaves out the tests that need the Docker services (`NEEDS_SERVICES` in `xtask/src/main.rs`); `just test` and the Docker sections below are upstream's and are not wired to boat yet.
- Instruction counts: on every pull request that changes Rust code, dependencies or the toolchain, Checks runs `cargo xtask bench-gate <base> <head>` after `cargo xtask pr`: every `iai_*` bench target (iai-callgrind) on the pull request's merge base and then on its head, in one job, failing when an instruction count grows by more than 3%. It needs the git history, so it runs in CI, not through `run`. A hot path joins the gate through a bench target named `iai_<name>`; `xtask/src/main.rs` has the details.
- Starts: every sandbox and every CI job takes one of the account's sandbox starts, which are limited (`boat limits`). `run` waits while fewer than `BOAT_MIN_STARTS` remain (default set in the script); `.github/boat/starts-left` prints how many are left.
- For several commands on one sandbox: `id=$(boat new --json --no-env --no-snapshots --type large | jq -r 'select(.event=="ready") | .id')`, `boat push "$id" . --to /home/user/push`, `boat exec "$id" --timeout 0 "..."`, and `boat delete "$id" --yes` when done. Always pass the id.
- No snapshot yet: each run builds from nothing. `.github/boat/README.md`, "A snapshot later", says how to add one.
- CI: Checks (`checks.yml`, every pull request), Main (`main.yml`, every push to main) and Nightly (`nightly.yml`, cargo-audit) each run one job on a boat runner. The repository is public: jobs run only for this repository's own branches, never for forks, and use no secrets.

### Security rules for boat

Follow the six rules in `.github/boat/SECURITY-BOAT.md` (no secrets, `.env` or real data on boat; `--no-env`; delete every sandbox when done and check `boat list`).

---

## Tests

Use `just` to run the tests, on boat like everything else:

| What | Command |
| --- | --- |
| Every test of the workspace, with the Docker services it needs | `.github/boat/run just test` |
| Only the tests that need no services (the test step of `cargo xtask pr`, which CI runs) | `.github/boat/run cargo xtask offline` |

`just test` starts the services of `docker-compose.yaml` that the tests call (`just start-docker-test-deps`, table below), waits until they are up, then runs `cargo nextest run --no-fail-fast` and `cargo test --doc --no-fail-fast` over the workspace. Extra arguments go to both commands. The first start builds the connector and plugin images from this workspace's Dockerfiles, so it takes several minutes.

`.github/boat/run` throws the sandbox away with any files the command changed. To update golden files (`just update-golden-files`, which sets `UPDATE_GOLDENFILES=1`) or insta snapshots (`.snap` files; `cargo insta review` needs `cargo-insta` installed on the sandbox), use a hand-made sandbox as in the boat section above and copy the changed files back before deleting it.

Where the tests are:

| Tests | What they cover | Services |
| --- | --- | --- |
| `crates/engine/tests/` (`execution`, `explain`, `plugins`, `relationship`, `introspection`, `validate_metadata`) | GraphQL execution against Postgres and the custom connector, explain, plugin hooks, introspection, metadata validation | `execution`, `explain`, `plugins` and `relationship` need them |
| `crates/jsonapi/tests/` | The JSON:API frontend (golden files) | `test_get_succeeding_requests` needs the Postgres connector |
| `crates/graphql/graphql-ws/tests/` | GraphQL over WebSocket | Seven tests need the auth webhook |
| `crates/metadata-resolve/tests/`, `crates/plan/tests/`, `crates/graphql/schema/tests/`, `crates/graphql/lang-graphql/tests/` | Metadata resolution, planning, schema snapshots, the GraphQL parser | None |

The exact list of service-dependent tests is `NEEDS_SERVICES` in `xtask/src/main.rs`.

## Docker services (for `just test`)

Defined in `docker-compose.yaml`. All connectors and plugins are Rust; postgis and jaeger are infrastructure images.

| Service | Host port | What |
| --- | --- | --- |
| `postgres` | 5432 | PostgreSQL 16 with PostGIS, seeded from `crates/engine/tests/*.sql` (Chinook) |
| `jaeger` | 4317, 4318 (OTLP), 4002 (UI) | OpenTelemetry trace collector |
| `postgres_connector_ndc_v01` | 8080 | Postgres NDC connector, NDC v0.1 (prebuilt `ndc-postgres` image) |
| `postgres_connector` | 8082 | Postgres NDC connector, NDC v0.2 (prebuilt `ndc-postgres` image) |
| `custom_connector` | 8102 | `crates/custom-connector`, relationships on |
| `custom_connector_no_relationships` | 8103 | `crates/custom-connector`, relationships off |
| `custom_connector_ndc_v01` | 8101 | An older build of the custom connector, NDC v0.1 (prebuilt image) |
| `auth_hook` | 3060 | `crates/auth/dev-auth-webhook` |
| `pre_ndc_request_plugin_example` | 5001 | `crates/plugins/pre-ndc-request-plugin-example` |
| `pre_ndc_response_plugin_example` | 5004 | `crates/plugins/pre-ndc-response-plugin-example` |
| `pre_parse_plugin_example` | 5003 | `crates/plugins/pre-parse-plugin-example` |

The file's `engine` service runs the engine itself (`Dockerfile`) on port 3000; `just test` does not start it.

### Several stacks on one sandbox

`compose.isolated.yaml` is `docker-compose.yaml` with `multi-session-override.yaml` on top: it drops every fixed host port and exposes only the engine and the Jaeger UI, so several stacks can run side by side on one boat sandbox:

```bash
ENGINE_HOST_PORT=3000 JAEGER_HOST_PORT=4002 \
  docker compose -p engine-1 -f compose.isolated.yaml up -d --build
docker compose -p engine-1 -f compose.isolated.yaml down -v
```

Give each stack its own `-p` name and ports (`ENGINE_HOST_PORT` 3000, 3001, ...; `JAEGER_HOST_PORT` 4002, 4003, ...).

## Key code locations

| What | Where |
| --- | --- |
| OpenDD metadata types | `crates/open-dds` (`src/lib.rs`; `src/query.rs` holds the frontend-neutral `QueryRequest`) |
| Metadata resolution | `crates/metadata-resolve/src/stages/` |
| Planning | `crates/plan` (`plan_query_request`) |
| Execution against NDC connectors | `crates/execute` |
| GraphQL frontend | `crates/graphql/` |
| JSON:API frontend | `crates/jsonapi` |
| Authentication | `crates/auth/` |
| Plugins | `crates/plugins/` |
| Engine binary and HTTP routes | `crates/engine` (`bin/engine/main.rs`, `src/routes.rs`, `src/routes/`) |

## Troubleshooting

### Docker image builds are slow

The custom connector, auth webhook and plugin images compile Rust from scratch the first time. Later builds on the same sandbox reuse Docker's layer cache.

### Postgres health check times out

Postgres runs the seed SQL on first start. Check its logs on the sandbox:

```bash
docker compose -f docker-compose.yaml logs postgres
```

### "connection refused" on ports 3060, 5001 to 5004 or 8080 to 8103

The service is down or still starting:

```bash
docker compose -f docker-compose.yaml ps
docker compose -f docker-compose.yaml logs postgres_connector
```

### Golden or snapshot tests fail with unexpected diffs

If the change to the output was intended, update the files as in "Tests" above and review each diff. If it was not, the change broke the output: investigate before accepting.
