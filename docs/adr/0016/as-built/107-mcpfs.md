# As built: the mcpfs compatibility test, /mcp mounted as files for two roles in each tool mode

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md), ticket [#107](https://github.com/pyowell/mokeql/issues/107): spec 14's item 5, the last item of phase 2. mcpfs mounts `/mcp` over Streamable HTTP with a bearer JWT, and an agent reading the mount sees what rmcp's client sees through MCP.

## How to run it

```sh
.github/boat/run bash -c '.github/boat/setup --mcpfs && cargo xtask mcpfs'
```

- **`.github/boat/setup --mcpfs`** installs `fuse3` (for `fusermount3`, which mounts without root) and loads the `fuse` module if `/dev/fuse` is missing.
- **`cargo xtask mcpfs`** (`xtask/src/main.rs`) checks for Linux, `/dev/fuse` and `fusermount3` first, so a machine without FUSE fails in seconds; clones mcpfs into `target/mcpfs/src`, checks out the pinned commit and builds `mcpfs-fusefs` in release (`--locked`, its own target directory) with Rust 1.100.1, which it installs through rustup: mcpfs uses `if let` match guards, which the workspace's 1.94.1 rejects (the first run on boat stopped there); starts `postgres`, `postgres_connector_ndc_v01` and `custom_connector` with `docker compose up --wait`; and runs the test with `cargo nextest run -p engine --test mcpfs --run-ignored only --no-capture`, `MCPFS_FUSEFS` naming the binary.
- **The test** is `crates/engine/tests/mcpfs.rs`, two `#[ignore]`d tests. `cargo xtask pr` (and `just test`) build it but never run it, since nextest skips ignored tests, so neither needs FUSE or mcpfs. It is not in `NEEDS_SERVICES`, which lists tests that `just test` does run.

## The client

- **mcpfs** at `48b359f59fb58b7d679594d42dadaa205fd2e62c` (<https://github.com/openai/mcpfs>, "Initial public release", 2026-12-01), the only commit when this was built. It depends on `rmcp =3.6.0` (`client`, `reqwest-native-tls`, `transport-streamable-http-client-reqwest`, `transport-async-rw`), not the `=3.12.1` the engine's own tests use.
- **The token.** For a single unnamed server, mcpfs reads the bearer token from `MCPFS_BEARER_TOKEN` (`vfs/src/session.rs`, `LEGACY_TOKEN_ENV`; README, "Mount with FUSE"); a named server (`--server NAME URI`) takes `--bearer-token-env VAR` instead. The test mounts one unnamed server, `mcpfs-fusefs mount http://127.0.0.1:<port>/mcp <dir>`, with a test-only HS256 JWT in `MCPFS_BEARER_TOKEN`, from a fixed key in the test's own JWT config (the pattern of the other `/mcp` engine tests). Over `http://` mcpfs sends the token in the clear; the engine listens on loopback only.
- **The protocol era.** mcpfs connects with `ClientLifecycleMode::Auto { preferred_versions: [2026-07-28], legacy_version: Some(2025-11-25) }` (`vfs/src/mcp.rs`, `connect`): it sends `server/discover` first and falls back to a 2025-11-25 `initialize` only when that fails. **Against `/mcp` it speaks 2026-07-28 throughout**: every request the recording layer saw, from all four mounts, carried `MCP-Protocol-Version: 2026-07-28` and `Mcp-Method`, plus `Mcp-Name` on `tools/call` and `resources/read`. The first was `server/discover`, and none was an `initialize`, so the legacy era of [#106](https://github.com/pyowell/mokeql/issues/106) is never used. rmcp 3.6.0's 2026-07-28 headers and `_meta` (`protocolVersion`, `clientCapabilities`) are the ones `/mcp` checks, so no request was refused.

- **What mcpfs reads.** Discovery takes `tools/list`, `resources/list` (and `skills/list` only when the server declares the skills extension, which `/mcp` does not), following `nextCursor`; it opens a `subscriptions/listen` stream only for a server that declares `resources.listChanged` or `subscribe`, which `/mcp` does not. A tool script prints `structuredContent` when there is one, else a single unannotated text block verbatim. A resource file holds the text of `resources/read`, its size from the listing until opened, its freshness from `ttlMs`. Each tool call or read is cancelled after five seconds without a response.

## What the test checks

Two engines in process, as the other `/mcp` engine tests start them (`get_base_routes` with `get_mcp_route`, JWT auth, the MCP settings' defaults, so `tool_mode: auto` with a threshold of 25), each behind a layer that records every request to `/mcp`:

| Mode | Metadata | Roles |
| --- | --- | --- |
| per-model | the chinook workload's (4 models, below the threshold) | `admin` (8 tools), `user_nested_relationship` (2 tools, a row filter through two relationships) |
| compact | the 50-model, 10-role light synthetic preset (above the threshold) | `admin`, `role01` (no `name` or `title` field, one movie's rows) |

For each role, first through rmcp's 2026-07-28 client, then through a fresh mount with the same token:

- `tools/list` gives exactly the role's expected tools, listed in the test (8 and 2 per-model; `list_models`, `describe_model` and `query` compact), and `tools/` holds exactly those names;
- every tool's `--help` shows the tool's description and, for every top-level argument, its option line with `(required)` or `(optional)` and its type (through a local `$ref`), and in that option's own block (the lines indented under it) its description, its `default` and its allowed values (`enum`, also of array `items`), in mcpfs's layout (`vfs/src/tool/help.rs`). Reading each option's own block keeps a nested argument's `default  50` (under `--include`) from standing in for a top-level one; a unit test in the same file, which `cargo xtask pr` runs, pins that;
- calls with named options print what `tools/call` returns: per-model, `query_albums --artist_id 1 --limit 3 --fields '[...]' --order_by '[...]'` for `admin` and `query_tracks --album_id 3 --limit 5 --fields '[...]'` for `user_nested_relationship` (flat arguments); compact, `list_models` with no options, `describe_model --model Actors0000` and `query --request '<QueryRequest>'`. Each row result has rows, so the comparison is not vacuous;
- every listed resource (`mokeql://schema` and each `mokeql://model/{name}` card) reads as `resources/mokeql/...` with the bytes of `resources/read`, and the files under `resources/` are exactly those paths;
- the second role's mounted view (tool names and resource texts) differs from `admin`'s, and its tools are a subset of `admin`'s;
- every POST mcpfs sent was answered below `400`, and every one in the 2026-07-28 era (`MCP-Protocol-Version: 2026-07-28` with `Mcp-Method`); the requests are printed.

Every check runs and is printed before a test fails, so one run shows all of them.

## Result

Run on a boat large sandbox with the command above, followed on the same sandbox by `cargo xtask pr` (which passed): **both tests pass**, 161 checks (128 compact, 33 per-model) and none failed, in 5m51s for `cargo xtask mcpfs`. The two tests took 0.7 s (compact) and 0.5 s (per-model); building mcpfs took 27 s, starting the services 3m50s (the custom connector's image is built from source) and building the engine's test binary most of the rest (1m17s for the nextest step). An earlier run with the same result, before the checks were tightened (exact tool lists, each option's own `--help` block, the set of resource files, the 2026-07-28 era), took 8m55s. FUSE was there as is: `/dev/fuse` (`crw-rw-rw-`) on the sandbox's kernel, `fusermount3` 3.14.0 from Ubuntu's `fuse3`, no module to load. Each mount appeared about 100 ms after mcpfs started.

| Mode, role | Tools (mounted = listed) | `--help` checked | Calls (mcpfs = `tools/call`) | Resources read as files | POSTs, all `200`, 2026-07-28 |
| --- | --- | --- | --- | --- | --- |
| compact, `admin` | 3 | 3 | `list_models` (4,663 bytes), `describe_model` (1,153), `query` (230) | 51 of 51 | 57 |
| compact, `role01` | 3 | 3 | `list_models` (4,663), `describe_model` (1,079), `query` (64) | 51 of 51 | 57 |
| per-model, `admin` | 8 | 8 | `query_albums` with `--artist_id` and three more named options (115 bytes) | 5 of 5 | 9 |
| per-model, `user_nested_relationship` | 2 | 2 | `query_tracks` with `--album_id` (156 bytes) | 2 of 2 | 6 |

In each mode the second role's view differs from `admin`'s and its tools are a subset of `admin`'s. In compact mode both roles list the same three tools, but `role01`'s cards, schema and rows are its own (no `name` field, one movie's actors).

The first of three runs on boat stopped before the test, while building mcpfs: the workspace's Rust 1.94.1 rejects mcpfs's `if let` match guards. `cargo xtask mcpfs` now builds mcpfs with a pinned Rust 1.100.1. Before the second run, mcpfs's platform-independent crates were checked with 1.95.0 and 1.100.1 on a developer machine (the FUSE crate builds only on Linux).

## Findings

mcpfs needed nothing that `/mcp` does not do: no protocol version, method or argument shape is missing, so this ticket files no issue for mcpfs's sake.

- **Arguments without a description ([#190](https://github.com/pyowell/mokeql/issues/190)).** The test prints a `note:` for every top-level argument whose schema has no description. There are 20, all in per-model mode: `where`, `order_by`, `limit` and `offset` of every `query_<model>` tool. mcpfs still shows their type, default and bounds, so the `--help` check passes, but spec 10 says every argument has a description "so generated `--help` text is useful". `where`'s help shows only `$ref "#/$defs/where"` (mcpfs prints the `$defs` at the end of the page). The compact tools describe all their arguments.
- **`where` and `include` are JSON options.** mcpfs takes them as `--where '<json>'` or `--include '<json>'`, the "nested `where` ... passes as JSON input" of spec 10. The flat arguments, `limit`, `offset`, `fields` and `order_by` are named options.
- **Text results.** `list_models` and `describe_model` have no `structuredContent`, so mcpfs prints their one text block verbatim, the Markdown an agent reads.

## Choices the ticket left open

Technical, each an agent's, Paul can overrule:

- **An ignored test run by an xtask subcommand**, not a `NEEDS_SERVICES` entry: `NEEDS_SERVICES` tests run in `just test`, which would then need FUSE and mcpfs too.
- **mcpfs is built from source at a pinned commit** by the xtask, since it publishes no release binaries; `fuse3` is a system package, so it is in `setup`, as valgrind is for `--bench`.
- **The engine runs in the test's process**, not as the `mokeql` binary: the request log needs a layer in front of the routes, and the 50-model preset is generated in the test (`synthetic-supergraph` becomes a dev-dependency of `engine`, one line in an upstream file that already carries the notice).
- **Compact mode through `auto`**, on a real preset above the threshold, not through `ToolMode::Compact` set in process: that is how a large graph gets it.
- **`--help` is checked against mcpfs's layout** (the option line `--<name> (optional)  <type>`, `default  <value>`, enum values as JSON). A later mcpfs that changes its layout fails the check; the pin keeps that from happening unannounced.
- **A text result may end with one newline more** than the text block: mcpfs prints it verbatim, and the test accepts the block with or without a trailing newline.

## Proposed wording (for Paul; the spec is not edited here)

- Spec 14, item 5, at the end: "`cargo xtask mcpfs` runs it on boat (after `.github/boat/setup --mcpfs`), with mcpfs at a pinned commit, for two roles in per-model mode (chinook) and in compact mode (the 50-model preset); `cargo xtask pr` does not run it."
- Spec 01, mcpfs table, "Auth" row: "Bearer token from `MCPFS_BEARER_TOKEN` (one unnamed server), or `--bearer-token-env VAR` per named server". Also add a row "Protocol: 2026-07-28 (`server/discover`), falling back to 2025-11-25 `initialize`; against `/mcp`, 2026-07-28".
