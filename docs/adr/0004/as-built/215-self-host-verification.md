# As built: verifying self-hosting on Linux amd64

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md)
for [#215](https://github.com/pyowell/mokeql/issues/215).

The [walkthrough](../../../self-hosting.md) was exercised on fresh, isolated
Ubuntu 24.04 amd64 hosts at `e03fa484e9e5a50ee0015d307eeca4801d7a31d9`.
Each install path used a new Chinook volume. These are manual deployment
checks. They add no Docker, database or download steps to PR checks.

## What was installed

- The [source build](../../../../crates/engine/build.rs) used Rust 1.94.1
  and stamped the binary with the Git revision.
- The [production image](../../../../docker/production/Dockerfile) ran
  as UID 65532 with a read-only configuration mount. Docker reported
  `healthy`. We built it locally with version `local-e03fa484e9e5`.
- No public release was available. We reproduced the
  [release workflow](../../../../.github/workflows/release.yml) archive
  from that image. A corrupted copy failed the checksum. The original
  passed before extraction, the version matched, and `LICENSE` and
  `NOTICE` matched the checkout byte for byte. The
  [public download procedure](../../../release.md#verify-a-download)
  remains unverified.

## What the checks distinguish

The [CLI](../../../../crates/engine/bin/engine/main.rs) exited 1 with
`Error while starting up the engine:` for readable auth JSON supplied as
metadata, as in the [startup regression](../../../../crates/engine/tests/startup_failure.rs).
An unreadable file or an inaccessible mounted directory instead produced
a panic and exit 101. Making the public fixtures readable and the directory
traversable let the unprivileged process start with corrected metadata.

On four of five container starts the first health probe saw a connection
reset while the process was running. A probe one second later succeeded.
Bounded retries covering resets as well as refusals passed five consecutive
starts. Only the readiness GETs use these retries.

[Health](../../../../crates/engine/src/routes/health.rs) returned 200 even
when the container's connector URL pointed at its own loopback. GraphQL
also returned HTTP 200 with `errors`. The walkthrough checks the seed,
connector capabilities and application responses separately. It gives
the [connector link](../../../../crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json)
a network alias for Docker and a loopback port for host processes. It also
updates the [Tracks permission](../../../../crates/engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json#L808)
to `x-mokeql-track-id` in the generated copy only.

The [paired requests](../../../../crates/latency-harness/workloads/mcp_twins.json)
returned the [seeded album](../../../../crates/engine/tests/chinook-postgres.sql#L522)
through both `data.AlbumByID` and `result.structuredContent.row` (ID 1,
`For Those About To Rock We Salute You`). The MCP checks covered
`server/discover`, `tools/list`, `tools/call` and the
[Albums card](../../../../crates/engine/tests/mcp_route.rs#L409-L418).
After restart as `user_relationship`, health returned 200, the
[per-role catalog](../../../../crates/mcp/tests/snapshots/tool_catalog__chinook_catalog_sizes.snap#L120-L136)
exposed only Tracks tools and both album requests returned JSON-RPC
error `-32602`. Project-scoped teardown removed the example volume.
