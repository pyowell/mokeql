---
status: accepted
---

# MokeQL is a standalone, v3-only repository made by a subtree split, tracking upstream through a sync script and a patch list

MokeQL keeps only the Hasura v3 engine; Hasura v2 (the Haskell server, console, CLI, v2 docs and their Python) is gone for good. The repository is `git subtree split --prefix=v3` of hasura/graphql-engine, which keeps v3's history and authorship with the engine at the root, pushed as `main` of a new, non-fork `pyowell/mokeql` (the old GitHub fork became `pyowell/mokeql-hasura-fork`). A fork would stay tied to Hasura's repository: pull requests default to Hasura, search favors the parent, it carries v2 and about 5 GB of history, and every sync would bring modify/delete conflicts on v2 files. The split is deterministic and ships with git, so re-running it on a newer upstream gives the same old commits plus the new ones (`scripts/sync-upstream.sh`), and upstream v3 fixes are cherry-picked onto `main` while we track upstream. To keep those syncs small, new code goes in new crates, and every edit to an upstream file is listed in `MOKEQL_PATCHES.md` and marked in the file (Apache-2.0 §4(b), [ADR 0004](0004-rebrand-in-two-phases-keeping-apache-attribution.md)). Nothing is ever pushed, filed or commented on hasura/graphql-engine; `upstream` is fetch-only.

Spec: [06 Repository and upstream sync](../spec/06-repository-and-upstream-sync.md).

## Considered options

- **Keep the monorepo and delete v2**: modify/delete conflicts on every sync, and every clone carries the v2 history.
- **git filter-repo**: a Python tool, built for one-off rewrites rather than repeatable syncs.
- **Cherry-pick v3 commits by hand**: easy to miss commits, and paths no longer match after promotion.

## Consequences

- Tracking upstream ends on any phase B trigger ([ADR 0004](0004-rebrand-in-two-phases-keeping-apache-attribution.md)), for example when `MOKEQL_PATCHES.md` passes about 50 upstream files.

## Notes as built

None yet.
