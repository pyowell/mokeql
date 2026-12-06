# 06 Repository and upstream sync

Part of [MokeQL spec v0.8](README.md).

## Where the fork stands

| Property | Value |
|---|---|
| Repo | github.com/pyowell/mokeql, a GitHub fork of hasura/graphql-engine, public |
| Default branch | master |
| Head commit | ef1cd49, identical to upstream master (0 ahead, 0 behind) as of Nov 9, 10:42 PM PT |
| v3 present | Yes, at v3/ |
| v3 license | Apache-2.0 (v3/Cargo.toml package.license); v2 console/CLI pieces are MIT |
| Language | Rust 2024 edition, axum 0.7, workspace version 3.0.0 |
| MCP code today | None. No mcp references in v3 source |
| Python in v3 | None (no .py, pyproject or requirements files) |
| Repo size | 5,279,769 KB per the GitHub API, almost all v2 history |

Verified v3 crates and what they do:

| Crate | Role |
|---|---|
| `crates/open-dds` | OpenDD metadata types. Kinds live in `OpenDdSubgraphObject` and `OpenDdSupergraphObject` in `src/lib.rs`; `src/query.rs` holds the frontend-neutral `QueryRequest` |
| `crates/metadata-resolve` | Validates and resolves metadata in stages (`src/stages/`: models, relationships, model_permissions, roles, plugins...) |
| `crates/plan` | `plan_query_request(query, metadata, session, headers)` turns an OpenDD query into an execution plan, applying permissions |
| `crates/execute` | Runs plans against NDC connectors |
| `crates/graphql/*` | GraphQL language, schema, IR, frontend, websockets |
| `crates/jsonapi` | JSON:API / REST frontend. Our template for MCP |
| `crates/auth/*` | hasura-authn (JWT, webhook, noauth), `resolve_session`, authorization-rules |
| `crates/plugins/*` | pre-parse, pre-route, pre-response, pre-ndc-request/response hooks |
| `crates/engine` | Binary and axum router (`src/routes.rs`, `src/routes/jsonapi.rs`, `bin/engine/main.rs`) |

> **The key finding**: The JSON:API frontend already does what an MCP frontend needs: `jsonapi::Catalog::new` builds a per-role view of the metadata (`state_per_role`), the handler converts a request into `open_dds::query::QueryRequest`, then calls `plan::plan_query_request` and `execute`. MCP can follow the same path, so permissions come for free.

- No SQL frontend crate is in the open-source tree, even though `docs/architecture.md` lists `sql` and the changelog mentions SQL features. It looks like that code moved out of the public repo (unverified).
- `PromptQlConfig` shows up in `v3/changelog.md`, but not in the public `open-dds` source. PromptQL metadata looks closed-source too (unverified).
- `rfcs/multiple-frontends.md` is upstream's own design for adding frontends on top of `open_dds::Query`. MCP fits it directly.

## Strip the fork to v3 only

Every top-level path in the fork, checked against the tree at ef1cd49:

| Path | Verdict | Why |
|---|---|---|
| `v3/` (all of it) | Keep, becomes root | The engine. Self-contained: its only `../` references (`v3/nix/app.nix`, `v3/nix/rust.nix`) stay inside `v3/` |
| `LICENSE` (Apache-2.0) | Keep, copy to root | `v3/` has no LICENSE file of its own |
| `rfcs/v3-descriptions.md`, `rfcs/v3/` | Keep, move to `rfcs/` | v3 design history |
| `.github/ISSUE_TEMPLATE/03_*_v3.md`, `04_*_v3.md` | Keep, adapt | v3 issue templates |
| `SECURITY.md`, `code-of-conduct.md` | Keep, rewrite | Rewrite for MokeQL |
| `server/`, `cabal/`, `cabal.project*`, `.ghcversion`, `.hlint.yaml`, `sample.hie.yaml` | Drop | v2 Haskell server and build. `server/tests-py/` is the Python test suite |
| `console/`, `frontend/`, `translations/`, `yarn.lock`, `.nvmrc`, `.prettierignore` | Drop | v2 console (Node) |
| `cli/`, `cli-ext/`, `packaging/` | Drop | v2 CLI and images. `packaging/cli-migrations/v3` is v2 CLI config v3, not the v3 engine |
| `docs/` (2,201 files), `architecture/`, `assets/`, `rfcs/` (rest), `V2-README.md`, `CHANGELOG.md`, `event-triggers.md`, `remote-schemas.md` | Drop | v2 docs |
| `dc-agents/`, `community/`, `contrib/`, `metadata-api-types/`, `metadata.openapi.json` | Drop | v2 connector agents, boilerplates and v2 metadata types (with generated Python) |
| `install-manifests/`, `docker-compose/`, `docker-compose.yaml`, `releases/`, `scripts/`, `Makefile` | Drop | v2 deployment and dev scripts |
| `nix/`, `flake.nix`, `flake.lock`, `shell.nix`, `.envrc`, `preload-mimalloc/` | Drop | v2 dev env. v3 has `v3/flake.nix` and `v3/nix/`, and uses the `mimalloc` crate (`engine/bin/engine/main.rs` line 14) |
| `.circleci/`, `.github/workflows/`, `.kodiak.toml`, `.devcontainer/`, `.claude/`, `AGENTS.md` | Drop | v2 CI (`hlint.yml`, console `lint.yml`; there is no v3 workflow) and Haskell agent notes |

Inside `v3/`, drop the `postgres_promptql` JDBC connector from `v3/justfile` (lines 53, 64, 205) and `v3/CLAUDE.md`. Its compose file `ci.docker-compose.yaml` is not in the public tree, so `just test` probably needs fixing anyway (unverified).

> **Decision: promote v3 to the root with git subtree split**: `git subtree split --prefix=v3` turns upstream's `v3/` history into a branch rooted at the engine. It is deterministic, so re-running it on a newer upstream gives the same old commits plus the new ones, and `main` can merge it like any branch. It ships with git, so there is no Python tooling.

1. **Fetch upstream.** `git remote add upstream https://github.com/hasura/graphql-engine` then `git fetch upstream master`.
2. **Split v3.** `git subtree split --prefix=v3 upstream/master -b upstream-v3`: a branch with only v3 files and history, v3 at its root.
3. **Create main.** Branch `main` from `upstream-v3` and add LICENSE, NOTICE, the moved RFCs, README and new Rust-only CI in one baseline commit.
4. **Sync with upstream.** A sync script re-runs the split so upstream fixes can be cherry-picked (or merged) from `upstream-v3` into `main` until we stop tracking. Upstream v2 changes never appear, so there are no delete conflicts.
5. **Keep the patch list.** New code in new crates; edits to upstream files listed in `MOKEQL_PATCHES.md` to keep merges small.

- Why not keep the monorepo and delete v2: every sync brings modify/delete conflicts on v2 files, and every clone still carries about 5 GB of history.
- Why not git filter-repo: it is a Python tool, and it is built for one-off rewrites rather than repeatable syncs.
- Why not cherry-pick v3 commits: manual, easy to miss commits, and paths no longer match after promotion.
- Costs: the first split walks the whole history, probably tens of minutes (unverified), so run it in CI and cache it. The new history is unrelated to the GitHub fork, so `main` goes in a fresh standalone repo (decided Dec 5, 2026; see Open-source repository).

## Open-source repository

> **Decision (Dec 5, 2026): a standalone repo, not a GitHub fork**: A fork stays tied to Hasura's huge repo: pull requests default to Hasura, search favors the parent, it carries v2, and it reads as a copy. MokeQL gets its own repository.

1. **Split.** `git subtree split --prefix=v3` keeps v3 history and authorship, with v3 at the root.
2. **Rename the old fork.** The current GitHub fork becomes `pyowell/mokeql-hasura-fork`.
3. **Push to a new standalone repo.** The split branch becomes `main` of a new, non-fork `pyowell/mokeql`.
4. **Track upstream.** The `upstream` remote points at `hasura/graphql-engine`. A sync script re-runs the split so upstream fixes can be cherry-picked until we stop tracking.

| Property | Value |
|---|---|
| License | Apache-2.0: keep LICENSE and NOTICE, add a derived-from attribution, mark modified files, use no Hasura trademarks |
| README | What MokeQL is, quick start, and the public benchmark as the pitch |
| Contributing | CONTRIBUTING with DCO sign-off (no CLA) |
| Code of conduct | Contributor Covenant |
| CI | `cargo check`, `cargo fmt`, `cargo clippy` |
| Benchmark | Public, reproducible results against upstream v3 GraphQL |
| Local checkout | A local clone |
