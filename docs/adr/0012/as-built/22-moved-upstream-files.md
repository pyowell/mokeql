# As built: an upstream file the spec moves is listed in `MOVED`, not refused as a deletion

Under [ADR 0012: the patch list is generated from notices in files](../../0012-patch-list-generated-from-notices-in-files.md). Ticket [#22](https://github.com/pyowell/mokeql/issues/22), which moves upstream's `changelog.md` to `UPSTREAM-CHANGELOG.md` as [spec 08](../../../spec/08-rebranding.md) ("Phase A", "Docs and examples") asks. The rest of the ticket is in [its ADR 0004 note](../../0004/as-built/22-docs-and-examples.md).

## Why a rule was needed

`cargo xtask patches --check` compares the working tree with the upstream base using `git diff --no-renames`, so a moved file shows as a deleted upstream file, which ADR 0012 refuses until "removals need a decision of their own". The spec is that decision for the changelog, so the check needed a way to accept this one move and keep refusing every other removal.

## What was built

- **`MOVED`** in `xtask/src/patches.rs`: a list of `Move { from, to, why }`, the upstream path, the MokeQL path and the decision that moves the file. Today one entry, `changelog.md` to `UPSTREAM-CHANGELOG.md`, citing spec 08 and #22. The comment above it says only a move the spec or an ADR decides goes there.
- **The deletion rule.** An upstream file missing from the working tree is not reported as a deletion when `MOVED` lists it; `moved_problems` checks the move instead. Any other missing upstream file fails as before, and its message now points at `MOVED` as well as at a new ADR.
- **`moved_problems`**, for each entry whose upstream file is in the base, fails when the file is still at its upstream path (the move was not made, or the file was copied), so the patch list never records a move that did not happen, and when the new path is missing.
- **The moved file keeps upstream's rules at its new path.** When its content differs from the upstream file at the base, it must carry the notice, as an edited upstream file would; it may carry one even though its path is not upstream's. The comparison is of git object ids, `git rev-parse <base>:<upstream path>` against `git hash-object -- <new path>`, so git's line-ending and other conversions apply as they do to the `git diff` used for every other file. A moved file that cannot hold a comment would need `NO_NOTICE` support here too; not built, as the only entry is Markdown.
- **`MOKEQL_PATCHES.md`** gets a third table, "Upstream files moved", generated from `MOVED`: upstream path, MokeQL path and why.

Without the base (a boat sandbox) the rule is skipped with the rest of the upstream comparison, as ADR 0012 describes; CI runs it.

ADR 0012 says removals "need a decision of their own first". This note takes spec 08's "upstream changelog moved to `UPSTREAM-CHANGELOG.md`" as that decision for this one file rather than writing a new ADR, since the rule only lets the check follow a move the spec or an ADR has already decided. Paul can ask for an ADR instead.

## Upstream syncs

Upstream will keep adding to `changelog.md`. A sync that merges or cherry-picks the split carries those additions to `UPSTREAM-CHANGELOG.md` through git's rename detection, as long as git still pairs the two files (the file is large and upstream appends to it, so it should). Each sync then raises the file's brand count, so the sync pull request raises its line in `brand-allowlist.toml`; the file was always going to grow, at either path. If upstream's additions are kept, `UPSTREAM-CHANGELOG.md` stays identical to upstream's file and needs no notice. A sync that re-creates `changelog.md` instead fails the check ("still at its upstream path"), which is the signal to move the additions by hand.

## Tests

In `xtask/tests/patches.rs`, offline, each in a throwaway repository whose upstream commit has a `changelog.md` and whose `main` moves it to `UPSTREAM-CHANGELOG.md`:

- `moving_an_upstream_file_to_its_recorded_path_passes_and_is_listed`: the check passes, and the patch list has the row.
- `moving_an_upstream_file_anywhere_else_fails_naming_its_recorded_path`: moving it on to `HISTORY.md` fails, naming the recorded path as missing.
- `a_recorded_move_that_was_not_made_fails`: a copy back at `changelog.md` fails, and so does `changelog.md` alone.
- `editing_a_moved_upstream_file_needs_the_notice`: an edit at the new path without the notice fails with the line to add; with it, the check passes and the patch list lists the new path with its reason.

Each test was written before the code it checks and seen to fail first, on a boat sandbox. The first three against the old `patches.rs`: 14 passed, 4 failed (the three, and `this_repository_passes_the_check`, as the patch list was not yet regenerated). `a_recorded_move_that_was_not_made_fails`, added after review found that a move never made passed silently, against the first version of the rule: 17 passed, 2 failed (it and the stale-list check). All xtask tests pass in the `cargo xtask pr` run recorded in the pull request.

