# As built: `cargo xtask patches` and the first marked files

Under [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md). Ticket [#4](https://github.com/pyowell/mokeql/issues/4).

## What was built

- `xtask/src/patches.rs`: `cargo xtask patches` writes `MOKEQL_PATCHES.md` from the notices; `cargo xtask patches --check` writes nothing and fails on a stale list, a malformed notice, a changed upstream file without a notice, a notice on a file upstream does not have, a deleted upstream file, or a base outside the history of `HEAD`. The xtask crate still has no dependencies: git is called as a program (`ls-files`, `cat-file`, `ls-tree`, `diff`).
- `xtask/upstream-base`: the upstream base, split commit `4e6f996bbe45c0f7e7497c7b13bbe022c456f1d5` (upstream's "security: fix cargo-audit findings ... (#2559)", Aug 19, 2026). It is the head of the split `scripts/sync-upstream.sh` had cached, and the newest upstream commit in `main`.
- `cargo xtask pr` runs `cargo xtask patches --check` first. It runs in-process: its test on this repository took 0.04 s on a sandbox.
- Marked the 13 upstream files `main` already edited against the base, each with its reason: `.cargo/config.toml`, `.gitignore`, `CLAUDE.md`, `CONTRIBUTING.md`, `Cargo.toml`, `README.md`, and, from #48 (merged while this was open), `justfile` and the six Dockerfiles that copy `xtask` into their builds. `Cargo.lock` is the one `NO_NOTICE` rule. Everything else `main` changed is MokeQL's own (`.github/`, `xtask/`, `docs/adr/`, `docs/spec/`, `AGENTS.md`, `CONTEXT.md`, `LICENSE`, `NOTICE`, `CODE_OF_CONDUCT.md`, `scripts/sync-upstream.sh`).
- `.github/workflows/main.yml` checks out the whole history (`fetch-depth: 0`), as `checks.yml` already did, because a push to `main` runs the check too.
- `CLAUDE.md` gained one line pointing at the notice and the generated list; `.github/boat/README.md` lists the new step 0 of `cargo xtask pr`.

## Tests

`xtask/tests/patches.rs`, 15 offline tests that run the built `xtask` binary in throwaway git repositories (an "upstream" commit recorded as the base, then a `main` on it), with git's machine configuration ignored. They need git and nothing else, so `cargo xtask pr` runs them.

- `main` with every edited upstream file noticed passes; a test branch that edits an upstream file without the notice fails, naming the file and the line to add; so does an uncommitted edit.
- The list says at its top that it is generated and not edited by hand; a hand edit, or a new notice without regenerating, fails as stale.
- A notice on a file upstream does not have, a notice with no reason, a notice below the first 10 lines, a deleted upstream file and a base outside the history of `HEAD` each fail. An edited JSON file gets no comment line suggested.
- With no history (a copy like a boat sandbox gets) the list is still checked and the skip is reported; with `GITHUB_ACTIONS=true` the missing base is an error.
- `this_repository_passes_the_check` runs the check on this repository: the list only on a sandbox, all of it on CI.

## Open

- #45 (docs) and #48 merged while this was open; rebased on them, their edits to upstream files kept and noticed.
- No sync has run under this yet. The first one that moves `xtask/upstream-base` shows whether `git merge -s ours` after cherry-picks is the step to keep.
