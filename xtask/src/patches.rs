//! `cargo xtask patches`: the patch list (`MOKEQL_PATCHES.md`) and its check.
//!
//! Every upstream file MokeQL edits carries a one-line notice near its top
//! (Apache-2.0 §4(b)), a comment such as
//!
//! ```text
//! // MokeQL modified this upstream file: <one-line reason>
//! ```
//!
//! `cargo xtask patches` writes `MOKEQL_PATCHES.md` from those notices;
//! `--check` writes nothing and fails when the list is stale or a file that
//! differs from the upstream base (`xtask/upstream-base`) breaks a rule. The
//! notice format, how upstream files are recognized, every rule and what
//! happens without the base: [`ADR`].

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

mod docs_and_examples;
mod domain_names;
mod old_session_variables;
mod plugin_auth_header;
mod role_names;
mod sqlserver;
mod titles;

/// The decision this module implements.
const ADR: &str = "docs/adr/0012-patch-list-generated-from-notices-in-files.md";

/// The generated patch list, at the root of the repository.
const PATCH_LIST: &str = "MOKEQL_PATCHES.md";

/// The file recording the upstream split commit `main` is built on.
const BASE_FILE: &str = "xtask/upstream-base";

/// What a notice says after its comment opener; the reason follows it.
const MARKER: &str = "MokeQL modified this upstream file:";

/// A notice must be within a file's first lines, to be prominent.
const NOTICE_LINES: usize = 10;

/// How much of each file is read when looking for a notice.
const HEAD_BYTES: u64 = 8 * 1024;

/// The comment a notice is written in, by file extension (or by name, for a
/// file without one): opener and closer. Covers the kinds of file upstream
/// has that hold a comment line; a kind missing here gets no suggested line.
const COMMENT_SYNTAX: &[(&[&str], &str, &str)] = &[
    (&["rs"], "//", ""),
    (&["md", "html"], "<!--", " -->"),
    (&["sql"], "--", ""),
    (
        &[
            "toml",
            "yaml",
            "yml",
            "nix",
            "sh",
            "gql",
            "graphql",
            "gitignore",
            "dockerignore",
            "prettierignore",
            "envrc",
            "Dockerfile",
            "justfile",
        ],
        "#",
        "",
    ),
];

/// Upstream files that cannot carry a notice, in groups that share a reason.
/// They may differ from upstream without one and are listed in
/// `MOKEQL_PATCHES.md` by this rule. Add a file only if it cannot hold a
/// comment line. A ticket that edits many such files keeps its list in a
/// module of its own (`patches/<name>.rs`), so tickets do not edit one list.
const NO_NOTICE: &[(&[&str], &str)] = &[
    (
        &["Cargo.lock"],
        "Cargo writes it and drops comments; adding a workspace crate or dependency edits it.",
    ),
    (role_names::FILES, role_names::REASON),
    (old_session_variables::FILES, old_session_variables::REASON),
    (domain_names::FILES, domain_names::REASON),
    (docs_and_examples::FILES, docs_and_examples::REASON),
    (plugin_auth_header::FILES, plugin_auth_header::REASON),
    (titles::FILES, titles::REASON),
];

/// An upstream file MokeQL moves to another path.
struct Move {
    /// Its path upstream.
    from: &'static str,
    /// Its path in MokeQL.
    to: &'static str,
    /// The decision that moves it.
    why: &'static str,
}

/// Upstream files MokeQL moves to another path. Only a move the spec or an
/// ADR decides goes here; any other removal of an upstream file fails the
/// check ([`ADR`]). The file at the new path stands for the upstream file: it
/// may carry the notice, and must once its content differs from upstream's.
/// A sync brings upstream's later edits to the new path through git's rename
/// detection.
const MOVED: &[Move] = &[Move {
    from: "changelog.md",
    to: "UPSTREAM-CHANGELOG.md",
    why: "Upstream's changelog, kept unchanged as history under a name that says whose it is \
          (docs/spec/08-rebranding.md, phase A, docs and examples; #22).",
}];

/// What `cargo xtask patches` does.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Write `MOKEQL_PATCHES.md`, then run the checks.
    Write,
    /// Write nothing; fail when `MOKEQL_PATCHES.md` is stale.
    Check,
}

/// Runs `cargo xtask patches` (`Mode::Write`) or `--check` in the git
/// working tree of the current directory. The error lists every problem.
pub fn run(mode: Mode) -> Result<(), String> {
    let root = repository_root()?;
    let root = root.as_path();
    let base = read_base(root)?;
    let files = repository_files(root)?;
    let (notices, mut problems) = find_notices(root, &files);
    if root.join("connectors/sqlserver").is_dir() {
        for &file in sqlserver::FILES {
            if !notices.contains_key(file) {
                problems.push(format!(
                    "`{file}`: missing SQL Server import or modification notice"
                ));
            }
        }
    }
    let mut rendered = render(&base, &notices);
    postgres_notices(root, &files, &mut rendered)?;

    let path = root.join(PATCH_LIST);
    let current = fs::read_to_string(&path).unwrap_or_default();
    match mode {
        Mode::Write => {
            if current != rendered {
                fs::write(&path, &rendered)
                    .map_err(|err| format!("{PATCH_LIST}: could not write: {err}"))?;
                eprintln!("xtask: wrote {PATCH_LIST}");
            }
            eprintln!(
                "xtask: {} upstream files carry the notice (phase B of the rebrand starts at \
                 about 50, ADR 0004)",
                notices.len()
            );
        }
        Mode::Check => {
            if current != rendered {
                problems.push(format!(
                    "{PATCH_LIST} is stale: run `cargo xtask patches`, or replace it with \
                     exactly this:\n-----8<-----\n{rendered}-----8<-----"
                ));
            }
        }
    }

    if has_commit(root, &base) {
        if git(root, &["merge-base", "--is-ancestor", &base, "HEAD"]).is_ok() {
            problems.extend(upstream_problems(root, &base, &notices)?);
        } else {
            problems.push(format!(
                "the upstream base {base} ({BASE_FILE}) is not in the history of HEAD: record \
                 a split commit that main contains ({ADR})"
            ));
        }
    } else if env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true") {
        problems.push(format!(
            "the upstream base {base} ({BASE_FILE}) is not in this checkout: CI must check out \
             the whole history (actions/checkout with fetch-depth: 0)"
        ));
    } else {
        eprintln!(
            "xtask: the upstream base {base} ({BASE_FILE}) is not in this checkout (a boat \
             sandbox has no history), so only the notices and {PATCH_LIST} were checked; \
             CI runs the whole check"
        );
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "cargo xtask patches found {} problem(s):\n- {}",
            problems.len(),
            problems.join("\n- ")
        ))
    }
}

// This is a separate source import. Keep its notices out of the engine
// split-base comparison, including the check for spurious engine notices.
fn postgres_notices(root: &Path, files: &[String], out: &mut String) -> Result<(), String> {
    const PREFIX: &str = "connectors/postgres/";
    const MANIFEST: &str = "xtask/postgres-v3.1.1";
    const MODIFIED: &str = "Modified by MokeQL contributors:";
    let paths: Vec<_> = files
        .iter()
        .filter(|p| p.starts_with(PREFIX))
        .map(String::as_str)
        .collect();
    if paths.is_empty() && !root.join(MANIFEST).exists() {
        return Ok(());
    }

    // Git blob ID and upstream path, optionally followed by " -> destination"
    // for a rename or " -> -" for an intentional omission. No network access.
    let manifest =
        fs::read_to_string(root.join(MANIFEST)).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let mut originals = BTreeMap::new();
    for line in manifest.lines() {
        let (blob, source) = line
            .split_once(' ')
            .ok_or_else(|| format!("invalid entry in {MANIFEST}"))?;
        let path = source.split_once(" -> ").map_or(source, |(_, to)| to);
        if path != "-" && originals.insert(format!("{PREFIX}{path}"), blob).is_some() {
            return Err(format!("{MANIFEST}: duplicate path {path}"));
        }
    }

    out.push_str("\n## Vendored Postgres connector\n\n\
        [The v3.1.1 manifest](xtask/postgres-v3.1.1) records every upstream Git blob, \
        marking the rename with an arrow and 77 omissions with `-> -`. \
        These are upstream deployment, release, monitoring, benchmark and development tooling \
        (including `static/yugabyte/start.sh`), plus `docs/` (all nine files, including \
        `security.md` and `code-of-conduct.md`), `readme.md` and `changelog.md`. \
        MokeQL adds `Dockerfile` and `crates/connectors/ndc-postgres/bin/leases.rs` \
        for private, backend-bound transaction temp tables. \
        The Rust qualification task, engine transport and service tests live outside the import.\n\n\
        | File | Change |\n|---|---|\n");
    // Batch file names to stay below the OS argument limit.
    for chunk in paths.chunks(128) {
        let mut args = vec!["hash-object", "--no-filters", "--"];
        args.extend_from_slice(chunk);
        let hashes = String::from_utf8(git(root, &args)?).map_err(|e| e.to_string())?;
        for (&path, hash) in chunk.iter().zip(hashes.lines()) {
            let Some(original) = originals.remove(path) else {
                if matches!(
                    path,
                    "connectors/postgres/Dockerfile"
                        | "connectors/postgres/crates/connectors/ndc-postgres/bin/leases.rs"
                ) {
                    continue;
                }
                return Err(format!(
                    "{path}: unrecorded addition to the Postgres import"
                ));
            };
            if hash == original {
                continue;
            }
            let head = read_head(&root.join(path)).unwrap_or_default();
            let reason = head
                .lines()
                .take(NOTICE_LINES)
                .find_map(|line| line.split_once(MODIFIED))
                .map(|(_, reason)| reason.trim_end_matches("-->").trim())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!("{path}: differs from v3.1.1 without a modification notice")
                })?;
            let _ = writeln!(out, "| `{path}` | {} |", reason.replace('|', "\\|"));
        }
    }
    if let Some(path) = originals.keys().next() {
        return Err(format!("{path}: missing from the Postgres import"));
    }
    Ok(())
}

/// The commit recorded in `xtask/upstream-base`: its first line that is not
/// blank or a `#` comment.
fn read_base(root: &Path) -> Result<String, String> {
    let text = fs::read_to_string(root.join(BASE_FILE))
        .map_err(|err| format!("{BASE_FILE}: could not read: {err}"))?;
    let base = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .ok_or_else(|| format!("{BASE_FILE}: names no commit"))?;
    if base.len() == 40 && base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(base.to_ascii_lowercase())
    } else {
        Err(format!(
            "{BASE_FILE}: `{base}` is not a full 40-character commit id"
        ))
    }
}

/// The files of the working tree git knows of: tracked ones still on disk and
/// untracked ones that are not ignored.
pub(crate) fn repository_files(root: &Path) -> Result<Vec<String>, String> {
    let listed = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let files: BTreeSet<String> = split_nul(&listed)
        .into_iter()
        .filter(|file| root.join(file).is_file())
        .collect();
    Ok(files.into_iter().collect())
}

/// The notice of every file that has one, path to reason, and the problems
/// with malformed notices.
fn find_notices(root: &Path, files: &[String]) -> (BTreeMap<String, String>, Vec<String>) {
    let mut notices = BTreeMap::new();
    let mut problems = Vec::new();
    for file in files {
        let Some(head) = read_head(&root.join(file)) else {
            continue;
        };
        let reasons: Vec<&str> = head
            .lines()
            .take(NOTICE_LINES)
            .filter_map(parse_notice)
            .collect();
        match reasons.as_slice() {
            [] => {}
            [""] => problems.push(format!(
                "`{file}`: the MokeQL notice gives no reason; write one line on why MokeQL \
                 edits this file after `{MARKER}`"
            )),
            [reason] => {
                notices.insert(file.clone(), (*reason).to_string());
            }
            _ => problems.push(format!(
                "`{file}`: has {} MokeQL notices; keep one",
                reasons.len()
            )),
        }
    }
    (notices, problems)
}

/// The first bytes of a file, or `None` when it cannot be read.
fn read_head(path: &Path) -> Option<String> {
    let mut head = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    Some(String::from_utf8_lossy(&head).into_owned())
}

/// The reason in a notice line (possibly empty), or `None` when the line is
/// not a notice: a comment opener, the marker, the reason, and for a block
/// comment its closer.
fn parse_notice(line: &str) -> Option<&str> {
    let line = line.trim();
    COMMENT_SYNTAX.iter().find_map(|(_, opener, closer)| {
        let reason = line
            .strip_prefix(opener)?
            .trim_start()
            .strip_prefix(MARKER)?
            .trim();
        let reason = reason.strip_suffix(closer.trim()).unwrap_or(reason);
        Some(reason.trim())
    })
}

/// `MOKEQL_PATCHES.md`, from the notices. It carries no count, so branches
/// that each add a notice touch only their own rows.
fn render(base: &str, notices: &BTreeMap<String, String>) -> String {
    // Writing to a String cannot fail.
    let mut noticed = String::new();
    for (file, reason) in notices {
        let _ = writeln!(noticed, "| `{file}` | {} |", reason.replace('|', "\\|"));
    }
    let mut exempt = String::new();
    for (files, reason) in NO_NOTICE {
        for file in *files {
            let _ = writeln!(exempt, "| `{file}` | {reason} |");
        }
    }
    let mut moved = String::new();
    for Move { from, to, why } in MOVED {
        let _ = writeln!(moved, "| `{from}` | `{to}` | {why} |");
    }
    format!(
        "<!-- Generated by `cargo xtask patches`. Do not edit by hand: change the notice in \
         the file, then run it. -->\n\n\
         # MokeQL patches\n\n\
         This file is generated by `cargo xtask patches` and never edited by hand. It lists \
         every upstream file MokeQL edits: each one carries a one-line notice near its top \
         (`MokeQL modified this upstream file:` and a reason, in a comment), as Apache-2.0 \
         §4(b) asks, and this list is made from those notices. `cargo xtask patches --check` \
         fails when this list is stale or when a file that differs from upstream lacks the \
         notice. Format and rules: [ADR 0012]({ADR}).\n\n\
         Upstream base: split commit `{base}`, recorded in `{BASE_FILE}`.\n\n\
         Phase B of the rebrand starts when this table passes about 50 files (ADR 0004).\n\n\
         | File | Why MokeQL edits it |\n|---|---|\n\
         {noticed}\n\
         ## Upstream files that cannot carry the notice\n\n\
         They may differ from upstream without a notice; the rule is `NO_NOTICE` in \
         `xtask/src/patches.rs`.\n\n\
         | File | Why it has no notice |\n|---|---|\n\
         {exempt}\n\
         ## Upstream files moved\n\n\
         They live at a new path; the rule is `MOVED` in `xtask/src/patches.rs`. A moved file \
         that differs from upstream's carries the notice too, and is listed above.\n\n\
         | Upstream path | Path in MokeQL | Why it moved |\n|---|---|---|\n\
         {moved}"
    )
}

/// Whether `commit` is in the repository at `root`.
fn has_commit(root: &Path, commit: &str) -> bool {
    git(root, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_ok()
}

/// The problems found by comparing the working tree with the upstream base.
fn upstream_problems(
    root: &Path,
    base: &str,
    notices: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let upstream: BTreeSet<String> =
        split_nul(&git(root, &["ls-tree", "-r", "-z", "--name-only", base])?)
            .into_iter()
            .collect();
    let diff = split_nul(&git(
        root,
        &["diff", "--no-renames", "--name-status", "-z", base, "--"],
    )?);

    let mut problems = Vec::new();
    for pair in diff.chunks(2) {
        let [status, file] = pair else {
            return Err(format!(
                "git diff --name-status gave an odd entry: {pair:?}"
            ));
        };
        if !upstream.contains(file) {
            continue; // MokeQL's own file
        }
        if status.starts_with('D') {
            // A recorded move is checked by `moved_problems`.
            if !MOVED.iter().any(|Move { from, .. }| from == file) {
                problems.push(format!(
                    "`{file}`: an upstream file is deleted. The patch list cannot record a \
                     removal, and a removal conflicts with every upstream change to the \
                     file: keep the file, or record a move the spec or an ADR decides in \
                     `MOVED` in xtask/src/patches.rs ({ADR})"
                ));
            }
        } else if !notices.contains_key(file)
            && !NO_NOTICE
                .iter()
                .any(|(files, _)| files.contains(&file.as_str()))
        {
            problems.push(format!(
                "`{file}` differs from upstream but lacks the MokeQL notice. {}",
                notice_hint(file)
            ));
        }
    }
    let (moved, moved_to) = moved_problems(root, base, &upstream, notices)?;
    problems.extend(moved);
    for file in notices.keys() {
        if !upstream.contains(file)
            && !moved_to.contains(file.as_str())
            && !sqlserver::FILES.contains(&file.as_str())
        {
            problems.push(format!(
                "`{file}` carries the MokeQL notice but is not an upstream file at {base}: \
                 remove the notice (only upstream files carry it)"
            ));
        }
    }
    Ok(problems)
}

/// The problems with the moves `MOVED` records whose upstream file is in the
/// base, and the new paths of those moves. A moved file, at its new path,
/// holds to the rules of the upstream file it stands for.
fn moved_problems(
    root: &Path,
    base: &str,
    upstream: &BTreeSet<String>,
    notices: &BTreeMap<String, String>,
) -> Result<(Vec<String>, BTreeSet<&'static str>), String> {
    let mut problems = Vec::new();
    let mut moved_to = BTreeSet::new();
    for Move { from, to, .. } in MOVED {
        if !upstream.contains(*from) {
            continue;
        }
        moved_to.insert(*to);
        let recorded = format!("`{from}` is moved to `{to}` by `MOVED` in xtask/src/patches.rs");
        if root.join(from).is_file() {
            problems.push(format!(
                "{recorded}, but is still at its upstream path: move it (`git mv {from} {to}`) \
                 or remove its entry from `MOVED` ({ADR})"
            ));
        } else if !root.join(to).is_file() {
            problems.push(format!(
                "{recorded}, but `{to}` is missing: move the file there, or keep it where \
                 upstream has it ({ADR})"
            ));
        } else {
            // Both object ids through git, so its line-ending and other
            // conversions apply as they do to `git diff` for other files.
            let then = git(root, &["rev-parse", &format!("{base}:{from}")])?;
            let now = git(root, &["hash-object", "--", *to])?;
            if now != then && !notices.contains_key(*to) {
                problems.push(format!(
                    "`{to}` differs from upstream's `{from}` but lacks the MokeQL notice. {}",
                    notice_hint(to)
                ));
            }
        }
    }
    Ok((problems, moved_to))
}

/// What to add to an upstream file MokeQL edits, in its comment syntax.
fn notice_hint(file: &str) -> String {
    let name = file.rsplit('/').next().unwrap_or(file);
    let kind = name
        .rsplit_once('.')
        .map_or(name, |(_, extension)| extension);
    let syntax = COMMENT_SYNTAX
        .iter()
        .find(|(kinds, _, _)| kinds.contains(&kind));
    match syntax {
        Some((_, opener, closer)) => format!(
            "Add this line within its first {NOTICE_LINES} lines (after a `#!` line or front \
             matter if any), then run `cargo xtask patches`:\n    \
             {opener} {MARKER} <one-line reason>{closer}"
        ),
        None => format!(
            "xtask knows no comment syntax for `{name}` (JSON, snapshots and plain-text \
             fixtures cannot hold one): keep the file as upstream has it, or add a rule with \
             the reason to `COMMENT_SYNTAX` or `NO_NOTICE` in xtask/src/patches.rs ({ADR})"
        ),
    }
}

/// The top of the git working tree of the current directory.
pub(crate) fn repository_root() -> Result<PathBuf, String> {
    let top = git(Path::new("."), &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(String::from_utf8_lossy(&top).trim_end()))
}

/// Runs git in `root`, returning its standard output.
fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|err| format!("git {}: could not start: {err}", args.join(" ")))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Splits git's `-z` output into its fields.
fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8_lossy(field).into_owned())
        .collect()
}
