//! `cargo xtask brand-check`: the upstream brand name never spreads.
//!
//! It counts, in every file git knows of (tracked files, and untracked ones
//! that are not ignored), the case-insensitive matches of the name below in
//! [`NEEDLE`], and fails when a file outside the allowlist has any, or an
//! allowlisted file has more than its entry allows. Renames only lower
//! counts, so they pass without touching the allowlist; anything that adds
//! the name fails ([`SPEC`], "CI guard"; ADR 0004).
//!
//! The allowlist, [`ALLOWLIST`] at the root of the repository, is a small
//! subset of TOML: groups that each give a reason and the most matches each
//! of their files may have, by path or glob.
//!
//! ```toml
//! [[allow]]
//! reason = "Test fixtures, renamed in phase B"
//!
//! [allow.files]
//! "crates/engine/tests/execution/session.json" = 4  # a path
//! "docs/adr/**/*.md" = 10                           # a glob: each file at most 10
//! ```
//!
//! A file is held to its own path's entry if there is one, else to the first
//! glob that matches it, in file order. Globs: `*` is any run of characters
//! within one path segment, `?` one character other than `/`, and a `**`
//! segment any number of segments (none included).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::patches::{repository_files, repository_root};

/// The allowlist, at the root of the repository.
pub const ALLOWLIST: &str = "brand-allowlist.toml";

/// Where the guard is specified.
const SPEC: &str = "docs/spec/08-rebranding.md";

/// What is counted, compared ignoring ASCII case.
const NEEDLE: &[u8] = b"hasura";

/// Files never counted, with the reason.
const NOT_COUNTED: &[(&str, &str)] = &[
    (
        ALLOWLIST,
        "it lists the files that may have the name, some by paths that contain it",
    ),
    (
        "MOKEQL_PATCHES.md",
        "generated from the notices in the files it lists, which are counted themselves; \
         the name reaches it only through their paths",
    ),
];

/// How many matching lines a problem shows.
const SHOWN_LINES: usize = 5;

/// Runs `cargo xtask brand-check` in the git working tree of the current
/// directory. The error lists every problem.
pub fn run() -> Result<(), String> {
    let start = Instant::now();
    let root = repository_root()?;
    let allowlist_text = fs::read_to_string(root.join(ALLOWLIST))
        .map_err(|err| format!("{ALLOWLIST}: could not read: {err}"))?;
    let allowlist = Allowlist::parse(&allowlist_text)?;
    let files = repository_files(&root)?;

    let mut counts = BTreeMap::new();
    for file in &files {
        if NOT_COUNTED.iter().any(|(path, _)| path == file) {
            continue;
        }
        let bytes =
            fs::read(root.join(file)).map_err(|err| format!("`{file}`: could not read: {err}"))?;
        let found = count(&bytes);
        if found > 0 {
            counts.insert(file.clone(), found);
        }
    }

    let outcome = check(&counts, &allowlist);
    let took = start.elapsed();
    if outcome.problems.is_empty() {
        eprintln!(
            "xtask: brand-check: {} files checked in {} ms; {} have the name, none over \
             {ALLOWLIST}",
            files.len(),
            took.as_millis(),
            counts.len(),
        );
        if outcome.headroom > 0 {
            eprintln!(
                "xtask: brand-check: {} entries of {ALLOWLIST} allow more than their files \
                 have today (renames lowered them: lower or drop those lines, the counts are frozen)",
                outcome.headroom
            );
        }
        Ok(())
    } else {
        let mut report = String::new();
        for problem in &outcome.problems {
            let _ = write!(report, "\n- {}", problem.describe(&root));
        }
        Err(format!(
            "cargo xtask brand-check found {} problem(s) in {} files ({} ms):{report}\n\
             No user-facing upstream branding ({SPEC}): rename, or allowlist only what must \
             stay, with its reason.",
            outcome.problems.len(),
            files.len(),
            took.as_millis(),
        ))
    }
}

/// The case-insensitive matches of [`NEEDLE`] in `bytes`. (They cannot
/// overlap: no proper prefix of it is also a suffix.)
///
/// A plain loop that tests one byte before comparing the rest: `cargo xtask`
/// runs a debug build, where this is several times faster than comparing
/// every window.
fn count(bytes: &[u8]) -> usize {
    let starts = bytes.len().saturating_sub(NEEDLE.len() - 1);
    let mut found = 0;
    let mut at = 0;
    while at < starts {
        if (bytes[at] | 0x20) == NEEDLE[0]
            && bytes[at..at + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE)
        {
            found += 1;
            at += NEEDLE.len();
        } else {
            at += 1;
        }
    }
    found
}

/// The numbers of the lines of `text` that have a match, at most `limit`.
fn matching_lines(text: &[u8], limit: usize) -> Vec<usize> {
    text.split(|byte| *byte == b'\n')
        .enumerate()
        .filter(|(_, line)| count(line) > 0)
        .map(|(index, _)| index + 1)
        .take(limit)
        .collect()
}

/// One path or glob of the allowlist.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    pattern: String,
    /// The most matches each file it applies to may have.
    max: usize,
    /// The reason of its group.
    reason: String,
}

impl Entry {
    fn is_glob(&self) -> bool {
        self.pattern.contains(['*', '?'])
    }
}

/// The parsed allowlist, entries in file order.
#[derive(Debug)]
struct Allowlist {
    entries: Vec<Entry>,
}

/// An `[[allow]]` group while it is parsed.
struct Group {
    reason: Option<String>,
    /// The line its `[[allow]]` is on.
    line: usize,
    /// How many files it lists.
    files: usize,
}

/// Where the parser is in the allowlist.
enum Section {
    Top,
    Group,
    Files,
}

impl Allowlist {
    /// Parses the TOML subset described in the module documentation. Anything
    /// outside it is an error, so the file never means more than this reads.
    fn parse(text: &str) -> Result<Self, String> {
        let mut entries: Vec<Entry> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut section = Section::Top;
        let mut group: Option<Group> = None;
        let mut groups = Vec::new();

        for (index, raw) in text.lines().enumerate() {
            let number = index + 1;
            let at = |message: String| format!("{ALLOWLIST}:{number}: {message}");
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                match without_comment(line) {
                    "[[allow]]" => {
                        groups.extend(group.take());
                        group = Some(Group {
                            reason: None,
                            line: number,
                            files: 0,
                        });
                        section = Section::Group;
                    }
                    "[allow.files]" => match (&section, &group) {
                        (Section::Group, Some(_)) => section = Section::Files,
                        _ => {
                            return Err(at(
                                "`[allow.files]` must follow the reason of an `[[allow]]` group"
                                    .to_string(),
                            ));
                        }
                    },
                    other => {
                        return Err(at(format!(
                            "unknown table `{other}`: only `[[allow]]` and `[allow.files]`"
                        )));
                    }
                }
                continue;
            }
            let (key, value) = parse_pair(line).map_err(at)?;
            match (&section, &mut group) {
                (Section::Group, Some(Group { reason, .. })) => match (key.as_str(), value) {
                    ("reason", Value::Text(text)) if reason.is_none() => {
                        if text.trim().is_empty() {
                            return Err(at("the reason is empty".to_string()));
                        }
                        *reason = Some(text);
                    }
                    ("reason", Value::Text(_)) => {
                        return Err(at("the group has two reasons".to_string()));
                    }
                    ("reason", Value::Count(_)) => {
                        return Err(at("the reason must be a string".to_string()));
                    }
                    (other, _) => {
                        return Err(at(format!(
                            "unknown key `{other}`: a group has a `reason`, then `[allow.files]`"
                        )));
                    }
                },
                (Section::Files, Some(Group { reason, files, .. })) => {
                    let Value::Count(max) = value else {
                        return Err(at(format!(
                            "`{key}` must be given a whole number, the most matches allowed"
                        )));
                    };
                    let Some(reason) = reason else {
                        return Err(at("the group has no reason".to_string()));
                    };
                    check_pattern(&key).map_err(at)?;
                    if let Some(first) = seen.insert(key.clone(), number) {
                        return Err(at(format!(
                            "`{key}` is listed twice (first on line {first})"
                        )));
                    }
                    *files += 1;
                    entries.push(Entry {
                        pattern: key,
                        max,
                        reason: reason.clone(),
                    });
                }
                _ => {
                    return Err(at(
                        "keys go in an `[[allow]]` group or its `[allow.files]` table".to_string(),
                    ));
                }
            }
        }
        groups.extend(group);
        for Group {
            reason,
            line,
            files,
        } in groups
        {
            if reason.is_none() {
                return Err(format!(
                    "{ALLOWLIST}:{line}: the `[[allow]]` group gives no reason"
                ));
            }
            if files == 0 {
                return Err(format!(
                    "{ALLOWLIST}:{line}: the `[[allow]]` group lists no files"
                ));
            }
        }
        Ok(Allowlist { entries })
    }

    /// The entry `path` is held to: its own path's, else the first glob that
    /// matches it.
    fn entry_for(&self, path: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| !entry.is_glob() && entry.pattern == path)
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|entry| entry.is_glob() && glob_matches(&entry.pattern, path))
            })
    }
}

/// A value of the allowlist.
#[derive(Debug, PartialEq, Eq)]
enum Value {
    Text(String),
    Count(usize),
}

/// `key = value`, with an optional trailing comment. Keys are bare
/// (`reason`) or quoted; values are basic strings without escapes, or whole
/// numbers.
fn parse_pair(line: &str) -> Result<(String, Value), String> {
    let (key, rest) = if line.starts_with('"') {
        parse_string(line)?
    } else {
        let end = line
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(line.len());
        if end == 0 {
            return Err(format!("expected `key = value`, found `{line}`"));
        }
        (line[..end].to_string(), &line[end..])
    };
    let rest = rest
        .trim_start()
        .strip_prefix('=')
        .ok_or_else(|| format!("expected `=` after `{key}`"))?
        .trim_start();
    let (value, rest) = if rest.starts_with('"') {
        let (text, rest) = parse_string(rest)?;
        (Value::Text(text), rest)
    } else {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if end > 1 && rest.starts_with('0') {
            return Err(format!("the value of `{key}` has a leading zero"));
        }
        let number = rest[..end].parse::<usize>().map_err(|_| {
            format!("the value of `{key}` must be a quoted string or a whole number")
        })?;
        (Value::Count(number), &rest[end..])
    };
    expect_end(rest)?;
    Ok((key, value))
}

/// A `"..."` string at the start of `text` and what follows it.
fn parse_string(text: &str) -> Result<(String, &str), String> {
    let body = &text[1..];
    let end = body
        .find('"')
        .ok_or_else(|| format!("unterminated string in `{text}`"))?;
    let value = &body[..end];
    if value.contains('\\') {
        return Err(format!(
            "`{value}`: escapes are not supported (paths need none)"
        ));
    }
    Ok((value.to_string(), &body[end + 1..]))
}

/// A table header without its trailing `# comment`.
fn without_comment(line: &str) -> &str {
    line.split_once('#')
        .map_or(line, |(before, _)| before)
        .trim()
}

/// What follows a value: nothing, or a `# comment`.
fn expect_end(rest: &str) -> Result<(), String> {
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with('#') {
        Ok(())
    } else {
        Err(format!("unexpected `{rest}` after the value"))
    }
}

/// A path or glob must be relative, with `/` separators, and `**` only as a
/// whole segment.
fn check_pattern(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() || pattern.starts_with('/') || pattern.contains('\\') {
        return Err(format!(
            "`{pattern}`: give a path relative to the root of the repository, with `/`"
        ));
    }
    if pattern
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(format!("`{pattern}`: empty, `.` or `..` path segment"));
    }
    if pattern
        .split('/')
        .any(|segment| segment.contains("**") && segment != "**")
    {
        return Err(format!(
            "`{pattern}`: `**` must be a whole path segment, as in `docs/**/*.md`"
        ));
    }
    Ok(())
}

/// Whether `path` matches `pattern` (see the module documentation).
fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    segments_match(&pattern, &path)
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => path.split_first().is_some_and(|(segment, path)| {
            segment_matches(
                &first.chars().collect::<Vec<_>>(),
                &segment.chars().collect::<Vec<_>>(),
            ) && segments_match(rest, path)
        }),
    }
}

fn segment_matches(pattern: &[char], segment: &[char]) -> bool {
    match pattern.split_first() {
        None => segment.is_empty(),
        Some(('*', rest)) => {
            (0..=segment.len()).any(|skip| segment_matches(rest, &segment[skip..]))
        }
        Some(('?', rest)) => !segment.is_empty() && segment_matches(rest, &segment[1..]),
        Some((wanted, rest)) => {
            segment.first() == Some(wanted) && segment_matches(rest, &segment[1..])
        }
    }
}

/// A file that breaks the rule.
#[derive(Debug, PartialEq, Eq)]
enum Problem {
    /// It has matches, and no entry applies to it.
    Unlisted { file: String, found: usize },
    /// It has more matches than its entry allows.
    Over {
        file: String,
        found: usize,
        max: usize,
        pattern: String,
        reason: String,
    },
}

impl Problem {
    fn describe(&self, root: &Path) -> String {
        match self {
            Problem::Unlisted { file, found } => format!(
                "`{file}`: {found} match(es) (lines {}), and no entry of {ALLOWLIST} applies to \
                 it. Rename them; or, only if the name must stay, add the file to the \
                 `[[allow]]` group whose reason fits:\n    \"{file}\" = {found}",
                first_matching_lines(root, file)
            ),
            Problem::Over {
                file,
                found,
                max,
                pattern,
                reason,
            } => format!(
                "`{file}`: {found} match(es) (lines {}), over the {max} its entry `{pattern}` \
                 allows ({reason}). Rename the new ones; or, only if they must stay, raise the \
                 entry in the same pull request and say why there.",
                first_matching_lines(root, file)
            ),
        }
    }
}

/// The first matching lines of `file`, for a report.
fn first_matching_lines(root: &Path, file: &str) -> String {
    let text = fs::read(root.join(file)).unwrap_or_default();
    let shown = matching_lines(&text, SHOWN_LINES + 1);
    let mut list = shown
        .iter()
        .take(SHOWN_LINES)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if shown.len() > SHOWN_LINES {
        list.push_str(", ...");
    }
    list
}

/// What [`check`] found.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    problems: Vec<Problem>,
    /// Path entries that allow more than their file has today.
    headroom: usize,
}

/// Holds each file with matches (`counts`: path to matches, files without
/// any left out) to the allowlist.
fn check(counts: &BTreeMap<String, usize>, allowlist: &Allowlist) -> Outcome {
    let mut problems = Vec::new();
    for (file, &found) in counts {
        match allowlist.entry_for(file) {
            None => problems.push(Problem::Unlisted {
                file: file.clone(),
                found,
            }),
            Some(entry) if found > entry.max => problems.push(Problem::Over {
                file: file.clone(),
                found,
                max: entry.max,
                pattern: entry.pattern.clone(),
                reason: entry.reason.clone(),
            }),
            Some(_) => {}
        }
    }
    let headroom = allowlist
        .entries
        .iter()
        .filter(|entry| !entry.is_glob())
        .filter(|entry| counts.get(&entry.pattern).copied().unwrap_or(0) < entry.max)
        .count();
    Outcome { problems, headroom }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name as a fixture writes it.
    const NAME: &str = "Hasura";

    fn counts(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
        pairs
            .iter()
            .map(|(file, found)| ((*file).to_string(), *found))
            .collect()
    }

    fn allowlist(text: &str) -> Allowlist {
        Allowlist::parse(text).unwrap()
    }

    const SAMPLE: &str = r#"
# The allowlist.
[[allow]]
reason = "Attribution"

[allow.files]
"NOTICE" = 3  # credits the engine

[[allow]]
reason = "Design docs"
[allow.files]
"docs/adr/0004-rebrand.md" = 6
"docs/adr/**/*.md" = 2
"docs/**" = 1
"#;

    #[test]
    fn counts_every_match_ignoring_case() {
        let upper = NAME.to_uppercase();
        let lower = NAME.to_lowercase();
        let text = format!("{NAME} {upper}\nx-{lower}-role {NAME}{NAME}\nnone here");
        assert_eq!(count(text.as_bytes()), 5);
        assert_eq!(count(b"has ura, h-a-s-u-r-a"), 0);
        assert_eq!(count(b""), 0);
        assert_eq!(matching_lines(text.as_bytes(), 10), vec![1, 2]);
        assert_eq!(matching_lines(text.as_bytes(), 1), vec![1]);
    }

    #[test]
    fn a_file_outside_the_allowlist_with_the_name_fails() {
        let outcome = check(
            &counts(&[("NOTICE", 3), ("src/new.rs", 1)]),
            &allowlist(SAMPLE),
        );
        assert_eq!(
            outcome.problems,
            vec![Problem::Unlisted {
                file: "src/new.rs".to_string(),
                found: 1
            }]
        );
    }

    #[test]
    fn an_allowlisted_file_over_its_count_fails_and_at_or_under_it_passes() {
        let list = allowlist(SAMPLE);
        assert_eq!(
            check(&counts(&[("NOTICE", 4)]), &list).problems,
            vec![Problem::Over {
                file: "NOTICE".to_string(),
                found: 4,
                max: 3,
                pattern: "NOTICE".to_string(),
                reason: "Attribution".to_string(),
            }]
        );
        assert!(check(&counts(&[("NOTICE", 3)]), &list).problems.is_empty());
        assert!(check(&counts(&[("NOTICE", 1)]), &list).problems.is_empty());
    }

    #[test]
    fn a_path_entry_beats_a_glob_and_the_first_glob_wins() {
        let list = allowlist(SAMPLE);
        // Its own entry allows 6, though the glob allows 2.
        assert!(
            check(&counts(&[("docs/adr/0004-rebrand.md", 6)]), &list)
                .problems
                .is_empty()
        );
        // A new ADR is held to the first glob that matches it: 2, not 1.
        assert!(
            check(&counts(&[("docs/adr/0005/as-built/5-x.md", 2)]), &list)
                .problems
                .is_empty()
        );
        let over = check(&counts(&[("docs/adr/0014-new.md", 3)]), &list);
        assert!(matches!(
            over.problems.as_slice(),
            [Problem::Over { max: 2, pattern, .. }] if pattern == "docs/adr/**/*.md"
        ));
        // Other docs fall to the next glob.
        let other = check(&counts(&[("docs/spec/README.md", 2)]), &list);
        assert!(matches!(
            other.problems.as_slice(),
            [Problem::Over { max: 1, pattern, .. }] if pattern == "docs/**"
        ));
    }

    #[test]
    fn path_entries_with_room_to_spare_are_counted_not_failed() {
        let outcome = check(&counts(&[("NOTICE", 2)]), &allowlist(SAMPLE));
        assert!(outcome.problems.is_empty());
        // NOTICE (2 of 3) and the ADR (0 of 6, no matches left).
        assert_eq!(outcome.headroom, 2);
    }

    #[test]
    fn globs_match_within_and_across_segments() {
        assert!(glob_matches("NOTICE", "NOTICE"));
        assert!(!glob_matches("NOTICE", "crates/NOTICE"));
        assert!(glob_matches(
            "crates/auth/x-*/**",
            "crates/auth/x-authn/src/lib.rs"
        ));
        assert!(glob_matches(
            "crates/auth/x-*/**",
            "crates/auth/x-authn/Cargo.toml"
        ));
        assert!(!glob_matches(
            "crates/auth/x-*/**",
            "crates/auth/rules/src/lib.rs"
        ));
        assert!(glob_matches("**/tests/**", "crates/engine/tests/a/b.json"));
        assert!(glob_matches("**/*.snap", "a.snap"));
        assert!(glob_matches("**/*.snap", "crates/x/snapshots/a.snap"));
        assert!(!glob_matches("*.snap", "crates/a.snap"));
        assert!(glob_matches("docs/**/*.md", "docs/a.md"));
        assert!(glob_matches("src/?.rs", "src/a.rs"));
        assert!(!glob_matches("src/?.rs", "src/ab.rs"));
        assert!(glob_matches("src/?.rs", "src/\u{e9}.rs"));
        assert!(!glob_matches("src/*", "src/a/b.rs"));
    }

    #[test]
    fn parses_groups_in_file_order() {
        let list = allowlist(SAMPLE);
        let patterns: Vec<(&str, usize, &str)> = list
            .entries
            .iter()
            .map(|entry| (entry.pattern.as_str(), entry.max, entry.reason.as_str()))
            .collect();
        assert_eq!(
            patterns,
            vec![
                ("NOTICE", 3, "Attribution"),
                ("docs/adr/0004-rebrand.md", 6, "Design docs"),
                ("docs/adr/**/*.md", 2, "Design docs"),
                ("docs/**", 1, "Design docs"),
            ]
        );
    }

    #[test]
    fn rejects_what_the_subset_does_not_cover() {
        let error = |text: &str| Allowlist::parse(text).unwrap_err();
        let group = "[[allow]]\nreason = \"r\"\n[allow.files]\n";
        assert!(error(&format!("{group}\"a\" = 1\n\"a\" = 2\n")).contains("listed twice"));
        assert!(error(&format!("{group}\"a\" = \"one\"\n")).contains("whole number"));
        assert!(error(&format!("{group}\"a\" = -1\n")).contains("whole number"));
        assert!(error(&format!("{group}\"a\" = 01\n")).contains("leading zero"));
        assert!(error(&format!("{group}\"a\" = 1 2\n")).contains("unexpected"));
        assert!(error(&format!("{group}\"/a\" = 1\n")).contains("relative"));
        assert!(error(&format!("{group}\"a/../b\" = 1\n")).contains("segment"));
        assert!(error(&format!("{group}\"a**/b\" = 1\n")).contains("whole path segment"));
        assert!(error(&format!("{group}\"a\\\\b\" = 1\n")).contains("escapes"));
        assert!(error("[[allow]]\n[allow.files]\n\"a\" = 1\n").contains("no reason"));
        assert!(error("[[allow]]\nreason = \"r\"\n").contains("lists no files"));
        assert!(error("[[allow]]\nreason = \"\"\n[allow.files]\n\"a\" = 1\n").contains("empty"));
        assert!(error("[[allow]]\nreason = \"r\"\nmax = 1\n").contains("unknown key"));
        assert!(error("\"a\" = 1\n").contains("group"));
        assert!(error("[allow.files]\n\"a\" = 1\n").contains("must follow"));
        assert!(error("[other]\n").contains("unknown table"));
        // Errors name the line.
        assert!(error(&format!("{group}\"a\" = x\n")).starts_with("brand-allowlist.toml:4:"));
    }

    #[test]
    fn the_checker_never_counts_the_allowlist_itself() {
        assert!(NOT_COUNTED.iter().any(|(path, _)| *path == ALLOWLIST));
    }
}
