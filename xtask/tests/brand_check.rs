//! `cargo xtask brand-check`, run as the binary in throwaway git
//! repositories, and once on this repository. Offline: they need git,
//! nothing else.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The name the check counts, as a fixture writes it.
const NAME: &str = "Hasura";

const ALLOWLIST: &str = r#"# What may keep the name.
[[allow]]
reason = "Apache-2.0 attribution"

[allow.files]
"NOTICE" = 1

[[allow]]
reason = "Design docs"

[allow.files]
"docs/**/*.md" = 2
"#;

/// A git repository in a temporary directory, removed when dropped.
struct Repo {
    dir: PathBuf,
}

impl Repo {
    /// A repository whose committed files are within the allowlist: NOTICE
    /// names the engine once, a design doc twice, the code never.
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "xtask-brand-{}-{nanos}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let repo = Repo { dir };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.write("brand-allowlist.toml", ALLOWLIST);
        repo.write("NOTICE", &format!("Derived from the {NAME} v3 engine.\n"));
        repo.write(
            "docs/adr/0001-origin.md",
            &format!("# Origin\n\nSplit from {NAME} v3; no {NAME} names.\n"),
        );
        repo.write("src/lib.rs", "pub fn engine() {}\n");
        repo.write(".gitignore", "/target/\n");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "main"]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let output = isolated(Command::new("git"))
            .current_dir(&self.dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn brand_check(&self) -> Output {
        brand_check_in(&self.dir)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A command that ignores the machine's git configuration and any git
/// repository it runs inside of.
fn isolated(mut command: Command) -> Command {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    command
}

fn brand_check_in(dir: &Path) -> Output {
    isolated(Command::new(env!("CARGO_BIN_EXE_xtask")))
        .current_dir(dir)
        .arg("brand-check")
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[track_caller]
fn assert_passes(output: &Output) {
    assert!(
        output.status.success(),
        "expected success:\n{}",
        stderr(output)
    );
}

#[track_caller]
fn assert_fails_with(output: &Output, expected: &[&str]) {
    let err = stderr(output);
    assert!(!output.status.success(), "expected failure:\n{err}");
    for part in expected {
        assert!(err.contains(part), "expected {part:?} in:\n{err}");
    }
}

#[test]
fn passes_when_every_match_is_allowlisted() {
    let repo = Repo::new();
    let output = repo.brand_check();
    assert_passes(&output);
    assert!(
        stderr(&output).contains("2 have the name"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn fails_on_a_new_file_containing_the_name() {
    let repo = Repo::new();
    // Not even committed yet: untracked files are checked too.
    repo.write(
        "src/headers.rs",
        &format!(
            "// headers\npub const ROLE: &str = \"x-{}-role\";\n",
            NAME.to_lowercase()
        ),
    );
    assert_fails_with(
        &repo.brand_check(),
        &[
            "`src/headers.rs`: 1 match(es) (lines 2)",
            "no entry of brand-allowlist.toml applies to it",
            "\"src/headers.rs\" = 1",
        ],
    );
}

#[test]
fn fails_on_an_allowlisted_file_over_its_count() {
    let repo = Repo::new();
    repo.write(
        "NOTICE",
        &format!("Derived from the {NAME} v3 engine.\nCopyright {NAME}.\n"),
    );
    repo.git(&["commit", "-q", "-am", "more"]);
    assert_fails_with(
        &repo.brand_check(),
        &[
            "`NOTICE`: 2 match(es) (lines 1, 2), over the 1 its entry `NOTICE` allows \
             (Apache-2.0 attribution)",
        ],
    );
}

#[test]
fn a_glob_holds_each_file_it_matches_to_its_count() {
    let repo = Repo::new();
    repo.write("docs/adr/0002-next.md", &format!("{NAME} {NAME}\n"));
    assert_passes(&repo.brand_check());
    repo.write("docs/adr/0002-next.md", &format!("{NAME} {NAME} {NAME}\n"));
    assert_fails_with(
        &repo.brand_check(),
        &[
            "`docs/adr/0002-next.md`: 3 match(es)",
            "its entry `docs/**/*.md` allows",
        ],
    );
}

#[test]
fn a_rename_lowers_a_count_and_passes_without_touching_the_allowlist() {
    let repo = Repo::new();
    repo.write("NOTICE", "Derived from the upstream v3 engine.\n");
    let output = repo.brand_check();
    assert_passes(&output);
    assert!(
        stderr(&output).contains("1 entries of brand-allowlist.toml allow more"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn ignored_files_the_allowlist_and_the_patch_list_are_not_counted() {
    let repo = Repo::new();
    repo.write("target/debug/engine", &format!("{NAME}\n"));
    repo.write(
        "brand-allowlist.toml",
        &format!("{ALLOWLIST}# {NAME} is the name counted.\n"),
    );
    repo.write(
        "MOKEQL_PATCHES.md",
        &format!(
            "| `crates/auth/{}-authn/src/lib.rs` | reason |\n",
            NAME.to_lowercase()
        ),
    );
    assert_passes(&repo.brand_check());
}

#[test]
fn a_malformed_allowlist_fails_with_its_line() {
    let repo = Repo::new();
    repo.write(
        "brand-allowlist.toml",
        "[[allow]]\nreason = \"r\"\n[allow.files]\n\"NOTICE\" = one\n",
    );
    assert_fails_with(
        &repo.brand_check(),
        &["brand-allowlist.toml:4:", "whole number"],
    );
}

#[test]
fn a_missing_allowlist_fails() {
    let repo = Repo::new();
    fs::remove_file(repo.dir.join("brand-allowlist.toml")).unwrap();
    assert_fails_with(
        &repo.brand_check(),
        &["brand-allowlist.toml: could not read"],
    );
}

/// The check on this repository: it passes, and says how long it took.
#[test]
#[allow(
    clippy::print_stderr,
    reason = "shows the check's timing line with --no-capture"
)]
fn this_repository_passes_the_check() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(root)
        .arg("brand-check")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert_passes(&output);
    // nextest shows this on failure only; `--no-capture` shows the timing.
    eprintln!("{}", stderr(&output));
}
