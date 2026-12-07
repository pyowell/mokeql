# As built: `cargo xtask brand-check` and its allowlist

Under [ADR 0004: rebrand in two phases, keep Apache-2.0 attribution](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md). Ticket [#13](https://github.com/pyowell/mokeql/issues/13). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "CI guard", items 1 to 3.

## What runs

`cargo xtask brand-check` (`xtask/src/brand.rs`) lists the files git knows of (tracked ones, and untracked ones that are not ignored), counts the case-insensitive matches of the upstream brand name in each, and fails when:

- a file has matches and no entry of `brand-allowlist.toml` applies to it, or
- a file has more matches than its entry allows.

Each problem names the file, its count, its first matching lines and what to do; for a file outside the allowlist it prints the exact line to add. When it passes it prints the number of files checked, the time it took, and how many path entries allow more than their file has today (renames lowered them).

`cargo xtask pr`, the one pre-push command, runs it right after `cargo xtask patches --check`, so Checks and Main run it on every pull request and every push to `main`.

Two files are never counted: `brand-allowlist.toml`, which names what it allows, and `MOKEQL_PATCHES.md`, which is generated from the notices in the files it lists (counted themselves) and gets the name only through their paths, such as those of the `crates/auth/` crates phase A edits.

## The allowlist

`brand-allowlist.toml` at the root: `[[allow]]` groups, each with a `reason` and an `[allow.files]` table of paths or globs and the most matches each file may have. A file is held to its own path's line if it has one, else to the first glob that matches it. Globs: `*` within a path segment, `?` one character, `**` any number of segments.

Seeded on 2026-12-06 with every file's count that day, as maxima: 697 entries in eight groups (one, for a research note that landed on `main` while this was open, added on rebase).

| Group | Entries | What |
| --- | --- | --- |
| Apache-2.0 attribution | 2 | `NOTICE`, the vendored `nix/docker-entrypoint.sh` |
| Upstream changelog | 2 | `changelog.md`, and `UPSTREAM-CHANGELOG.md` with the same count, so the phase A move needs no edit here |
| Third-party dependencies | 2 | `Cargo.toml` (the git dependencies), `Cargo.lock` |
| Phase B auth crates | 12 | every file of `crates/auth/hasura-*` with matches |
| Upstream code, schemas and config | 122 | phase A sites and phase B names in `crates/`, `static/`, `docker-compose.yaml` |
| Upstream design docs | 5 | `rfcs/`, `docs/roles-and-annotations.md` |
| Test fixtures and snapshots | 525 | files under a `tests/` directory, and `.snap` files |
| MokeQL's own docs and tooling | 27 | the spec, the ADRs, a research note, `AGENTS.md`, `CONTEXT.md`, `README.md`, `CONTRIBUTING.md`, `scripts/sync-upstream.sh`, the latency harness's report, the brand check and its tests; and the one glob, `docs/adr/*/as-built/*.md` = 10 |

`LICENSE` has no matches, so it has no entry. Renames only lower counts, so rename tickets pass without touching the file; freezing the counts at the end of phase A is a later ticket.

## Decisions (technical, an agent's; Paul can overrule)

- **Files are listed by git, not the `ignore` crate.** The spec and the ticket name the `ignore` crate to respect `.gitignore`. `git ls-files --cached --others --exclude-standard` gives the same set (tracked files plus untracked files that are not ignored), is what `cargo xtask patches` already uses, so both checks see the same files, and keeps the xtask crate free of dependencies (its `Cargo.toml` says why: `cargo xtask pr` builds it before anything else, and `Cargo.lock` does not change). A boat sandbox has a git repository (`run` commits the copy), so it works there too.
- **The allowlist is read by a strict TOML subset parser, not the `toml` crate,** for the same reason. The file is valid TOML; anything outside the subset (another table, an escape, a non-integer count, a duplicate path) fails with the line number.
- **Path entries, not globs, for the phase B crates and the fixtures.** The ticket lists `crates/auth/hasura-*` and test fixtures as globs. A glob's number applies to each file it matches, so a glob over 525 fixtures would let every one grow to the largest count. Exact paths keep each file at its own count; a new fixture with the name needs its own line and reason.
- **One glob, for new As-built notes**, `docs/adr/*/as-built/*.md` at 10 per file: notes often say what their ticket renames, and a glob keeps parallel tickets from all editing the allowlist for that. ADR bodies keep exact lines, so an ADR with no matches today cannot gain any without a new line. The three existing notes with no matches can grow to 10 under the glob; they are internal design docs.

## Speed

On the whole tree, in `cargo xtask pr` on a fresh `large` boat sandbox: 2,613 files (36 MB) checked in 1.2 s and, in a second run, 0.75 s; 695 of them have the name. `cargo xtask` runs a debug build; the count is a plain loop that tests one byte before comparing the rest, which took the check from 2.7 s (comparing every 6-byte window, on a `default` sandbox) to 1.2 s. It reads the files one after another, on one thread.

## Tests

`xtask/src/brand.rs` (unit, 9) and `xtask/tests/brand_check.rs` (the binary in throwaway git repositories, 9). Offline, so `cargo xtask pr` runs them.

- A new file containing the name fails, even before it is committed, naming the file, the line and the allowlist line to add; an allowlisted file over its count fails, naming its entry and reason. At or under its count it passes.
- A glob holds each file it matches to its number; an exact path beats a glob; the first matching glob wins.
- A rename that lowers a count passes and is reported as headroom.
- Ignored files, the allowlist and `MOKEQL_PATCHES.md` are not counted.
- A malformed allowlist fails with its line; a missing one fails.
- `this_repository_passes_the_check` runs it on this repository.

## Not in this ticket

Item 4 of the spec's CI guard, the integration test that builds a sample engine and asserts no brand name in the JSON Schema, introspection, `--help`, response headers or error bodies.

## Known limits

- The check judges counts, not lines: two pull requests that each add one match to a file one below its maximum both pass alone and fail together once both merge, and then `main` fails on a file neither touched. The Main workflow runs `cargo xtask pr` on every push to `main`, so that shows at the second merge.
- An entry for a path that no longer exists keeps its allowance for a new file at that path; it is reported as headroom, not as an error.
- The line suggested for an unlisted file is not escaped; a path with `"` or `\` would need one by hand (no such path has the name today).
