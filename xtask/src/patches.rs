//! `cargo xtask patches`: the patch list (`MOKEQL_PATCHES.md`) and its check.
//!
//! Every upstream file MokeQL edits carries a one-line notice near its top
//! (Apache-2.0 §4(b)), a comment such as
//!
//! ```text
//! // MokeQL modified this upstream file: <one-line reason>
//! ```
//!
//! `cargo xtask patches` finds those notices and writes `MOKEQL_PATCHES.md`
//! from them, so the list is never edited by hand and parallel branches never
//! conflict on it. `cargo xtask patches --check` writes nothing and fails when:
//!
//! - `MOKEQL_PATCHES.md` differs from what the notices say (stale), or a
//!   notice is malformed;
//! - a file that differs from the upstream base lacks the notice, an upstream
//!   file was deleted, or a file upstream does not have carries the notice.
//!
//! The upstream base is the split commit recorded in `xtask/upstream-base`;
//! upstream's files are the files of that commit's tree. A checkout without
//! that commit (a boat sandbox gets the worktree without history) checks the
//! notices and the patch list only, and says so; on GitHub Actions
//! (`GITHUB_ACTIONS=true`) a missing base is an error, so CI never skips it.
//! Decision and format: `docs/adr/0012-patch-list-generated-from-notices-in-files.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::Command;

/// The generated patch list, at the root of the repository.
pub const PATCH_LIST: &str = "MOKEQL_PATCHES.md";

/// The file recording the upstream split commit `main` is built on.
pub const BASE_FILE: &str = "xtask/upstream-base";

/// What a notice says after its comment opener; the reason follows it.
pub const MARKER: &str = "MokeQL modified this upstream file:";

/// A notice must be within a file's first lines, to be prominent.
const NOTICE_LINES: usize = 10;

/// How much of each file is read when looking for a notice.
const HEAD_BYTES: u64 = 8 * 1024;

/// Line-comment and block-comment openers a notice may start with.
const COMMENT_OPENERS: &[&str] = &["<!--", "//", "/*", "--", "#", ";"];

/// Upstream files that cannot carry a notice, with the reason. They may differ
/// from upstream without one and are listed in `MOKEQL_PATCHES.md` by this
/// rule. Add an entry only for a file that cannot hold a comment line.
const NO_NOTICE: &[(&str, &str)] = &[(
    "Cargo.lock",
    "Cargo writes it and drops comments; adding a workspace crate or dependency edits it.",
)];

/// What `cargo xtask patches` does.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Write `MOKEQL_PATCHES.md`, then run the checks.
    Write,
    /// Write nothing; fail when `MOKEQL_PATCHES.md` is stale.
    Check,
}

/// Runs `cargo xtask patches` (`Mode::Write`) or `--check` in the repository
/// at `root`. The error lists every problem found.
pub fn run(root: &Path, mode: Mode) -> Result<(), String> {
    let base = read_base(root)?;
    let files = repository_files(root)?;
    let (notices, mut problems) = find_notices(root, &files);
    let rendered = render(&base, &notices);

    let path = root.join(PATCH_LIST);
    let current = fs::read_to_string(&path).unwrap_or_default();
    match mode {
        Mode::Write => {
            if current != rendered {
                fs::write(&path, &rendered)
                    .map_err(|err| format!("{PATCH_LIST}: could not write: {err}"))?;
                eprintln!("xtask: wrote {PATCH_LIST} ({} files)", notices.len());
            }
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
        problems.extend(upstream_problems(root, &base, &notices)?);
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
fn repository_files(root: &Path) -> Result<Vec<String>, String> {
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
    let after_opener = COMMENT_OPENERS
        .iter()
        .find_map(|opener| line.strip_prefix(opener))?;
    let reason = after_opener.trim_start().strip_prefix(MARKER)?.trim();
    let reason = reason
        .strip_suffix("-->")
        .or_else(|| reason.strip_suffix("*/"))
        .unwrap_or(reason);
    Some(reason.trim())
}

/// `MOKEQL_PATCHES.md`, from the notices.
fn render(base: &str, notices: &BTreeMap<String, String>) -> String {
    let count = notices.len();
    // Writing to a String cannot fail.
    let mut noticed = String::new();
    for (file, reason) in notices {
        let _ = writeln!(noticed, "| `{file}` | {} |", reason.replace('|', "\\|"));
    }
    let mut exempt = String::new();
    for (file, reason) in NO_NOTICE {
        let _ = writeln!(exempt, "| `{file}` | {reason} |");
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
         notice. Format and rules: \
         [ADR 0012](docs/adr/0012-patch-list-generated-from-notices-in-files.md).\n\n\
         Upstream base: split commit `{base}`, recorded in `{BASE_FILE}`.\n\n\
         Upstream files with the notice: {count}. Phase B of the rebrand starts when this list \
         passes about 50 files (ADR 0004).\n\n\
         | File | Why MokeQL edits it |\n|---|---|\n\
         {noticed}\n\
         ## Upstream files that cannot carry the notice\n\n\
         They may differ from upstream without a notice; the rule is `NO_NOTICE` in \
         `xtask/src/patches.rs`.\n\n\
         | File | Why it has no notice |\n|---|---|\n\
         {exempt}"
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
            problems.push(format!(
                "`{file}`: an upstream file is deleted. The patch list cannot record a \
                 removal, and a removal conflicts with every upstream change to the file: \
                 keep the file, or settle removals in a new ADR first (see ADR 0012)"
            ));
        } else if !notices.contains_key(file) && !NO_NOTICE.iter().any(|(path, _)| path == file) {
            problems.push(format!(
                "`{file}` differs from upstream but lacks the MokeQL notice. {}",
                notice_hint(file)
            ));
        }
    }
    for file in notices.keys() {
        if !upstream.contains(file) {
            problems.push(format!(
                "`{file}` carries the MokeQL notice but is not an upstream file at {base}: \
                 remove the notice (only upstream files carry it)"
            ));
        }
    }
    Ok(problems)
}

/// What to add to an upstream file MokeQL edits, in its comment syntax.
fn notice_hint(file: &str) -> String {
    let name = file.rsplit('/').next().unwrap_or(file);
    let extension = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let line = match extension {
        "rs" | "js" | "ts" | "css" | "proto" | "c" | "h" | "go" => {
            format!("// {MARKER} <one-line reason>")
        }
        "md" | "html" | "xml" | "svg" => format!("<!-- {MARKER} <one-line reason> -->"),
        "sql" => format!("-- {MARKER} <one-line reason>"),
        "json" | "snap" | "lock" => {
            return format!(
                "A `.{extension}` file cannot hold a comment line: keep it as upstream has \
                 it, or add it to `NO_NOTICE` in xtask/src/patches.rs with the reason"
            );
        }
        _ => format!("# {MARKER} <one-line reason>"),
    };
    format!(
        "Add this line within its first {NOTICE_LINES} lines (after a `#!` line if any), \
         then run `cargo xtask patches`:\n    {line}"
    )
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
