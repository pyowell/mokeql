---
status: accepted
---

# The patch list is generated from a one-line notice in each edited upstream file, and upstream's files are those of a recorded split commit

Every upstream file MokeQL edits carries a one-line notice near its top (Apache-2.0 §4(b)), and `MOKEQL_PATCHES.md` is generated from those notices by `cargo xtask patches`, never written by hand, so tickets that edit upstream files side by side never conflict on a shared list ([ADR 0001](0001-standalone-v3-only-repo-from-a-subtree-split.md), [ADR 0004](0004-rebrand-in-two-phases-keeping-apache-attribution.md)). The upstream files are the files of one recorded commit, the split commit `main` is built on, named in `xtask/upstream-base`; `cargo xtask patches --check` compares the working tree with that commit's tree. A technical decision made on ticket [#4](https://github.com/pyowell/mokeql/issues/4) (Dec 6, 2026); Paul can overrule it.

Spec: [06 Repository and upstream sync](../spec/06-repository-and-upstream-sync.md), [08 Rebranding](../spec/08-rebranding.md) ("Legal and attribution").

## The notice

One comment line within a file's first 10 lines (after a `#!` line or front matter if the file needs one first):

```text
<comment opener> MokeQL modified this upstream file: <one-line reason> [<comment closer>]
```

- Openers: `//`, `#`, `<!--`, `/*`, `--`, `;`. Closers `-->` and `*/` are dropped from the reason. For example `# MokeQL modified this upstream file: adds the xtask crate to the workspace` in `Cargo.toml`, and the same text inside `<!-- ... -->` in Markdown, where it shows in the source but not on the rendered page.
- The reason is required, one line, and says why MokeQL edits the file. A file has one notice.
- The text avoids the upstream product name, so `cargo xtask brand-check` ([ADR 0004](0004-rebrand-in-two-phases-keeping-apache-attribution.md)) never counts notices.
- A file that cannot hold a comment line is listed by rule in `NO_NOTICE` (`xtask/src/patches.rs`), with its reason, and may differ from upstream without a notice. Today that is `Cargo.lock` only, which cargo rewrites. JSON files and insta snapshots are not exempt by default: a ticket that must edit one adds a rule, and says why, in its pull request.

## How upstream files are recognized

- **The upstream base** is the newest commit of the split (`git subtree split --prefix=v3` of upstream, as `scripts/sync-upstream.sh` makes it) that `main` contains, recorded as a full commit id in `xtask/upstream-base`. Because `main` was built on the split, that commit is in `main`'s history and in every full clone.
- **Upstream's files** are the files of that commit's tree (`git ls-tree -r`). **Changed** means `git diff --no-renames <base>` against the working tree, committed or not.
- `--check` fails when `MOKEQL_PATCHES.md` differs from what the notices say; when a changed upstream file has no notice (and no `NO_NOTICE` rule); when a file that is not upstream's carries the notice; when an upstream file is deleted (a removal cannot carry a notice and conflicts with every later upstream change to that file, so removals need a decision of their own first); and when a notice is malformed.
- **Without the base** in the checkout, `--check` checks the notices and the list only, and says so on stderr. That is a boat sandbox: `.github/boat/run` copies the worktree into a new repository with no history. On GitHub Actions (`GITHUB_ACTIONS=true`) a missing base is an error instead, so CI never skips the comparison; the Checks workflow checks out the whole history (`fetch-depth: 0`).
- **A sync** that brings in newer upstream commits updates `xtask/upstream-base` in the same pull request, to a split commit in `main`'s history. Merging the split does that. After cherry-picking from it (ADR 0001's method), `git merge -s ours <split head>` puts the split head in the history without changing any file. Otherwise the cherry-picked upstream changes would show as MokeQL edits without a notice. This adds a step to ADR 0001's sync and does not change its decision.
- `cargo xtask pr`, the one pre-push command, runs `cargo xtask patches --check` first; it takes seconds.

## Considered options

- **A hand-maintained `MOKEQL_PATCHES.md`**: a merge conflict in every ticket that edits an upstream file, and it drifts.
- **The merge base with the split, computed at check time**: needs the upstream clone and the split, which take minutes and network on first use and exist only in a developer's cache, not in CI or on a sandbox.
- **A manifest of upstream file hashes**: thousands of lines, rewritten on every sync, and the same question of where the upstream commit comes from.
- **Notices without an upstream comparison**: nothing would catch an edit that forgot its notice.

## Consequences

- The pre-push run on a boat sandbox cannot catch a missing notice, since the sandbox has no history; CI does. A pull request that forgets one fails its Checks job, with the line to add, in the file's comment syntax, in the message.
- `cargo xtask patches` writes the list wherever cargo runs. On a sandbox the written file stays on the sandbox, so `--check` prints the exact expected `MOKEQL_PATCHES.md` when it is stale.
- `MOKEQL_PATCHES.md` shows how many upstream files carry the notice, the number phase B of the rebrand watches (about 50, ADR 0004).

## Notes as built

- [As built: `cargo xtask patches` and the first marked files](0012/as-built/4-xtask-patches.md)
