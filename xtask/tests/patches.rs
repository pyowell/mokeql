//! `cargo xtask patches` and `--check`, run as the binary in throwaway git
//! repositories: an "upstream" commit recorded as the upstream base, a
//! `main` built on it, and test branches that break a rule. Offline: they
//! need git, nothing else. The last test runs the check on this repository.
//!
//! (Notice lines in this file stay below its first lines, so the check never
//! mistakes this file for a noticed upstream file.)
//!
//! Fixture paths: `src/lib.rs`, `README.md`, `Cargo.toml`, `Cargo.lock`, and
//! `changelog.md` for the moved-file rule.
//!

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const NOTICE_RS: &str = "// MokeQL modified this upstream file: adds g for the MCP frontend";
const NOTICE_MD: &str = "<!-- MokeQL modified this upstream file: MokeQL's own README -->";

/// A git repository in a temporary directory, removed when dropped.
struct Repo {
    dir: PathBuf,
}

impl Repo {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "xtask-patches-{}-{nanos}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let repo = Repo { dir };
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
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
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.dir.join(path)).unwrap()
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs `xtask <args>` here, as outside GitHub Actions.
    fn xtask(&self, args: &[&str]) -> Output {
        self.xtask_with(args, &[])
    }

    fn xtask_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = isolated(Command::new(env!("CARGO_BIN_EXE_xtask")));
        command
            .current_dir(&self.dir)
            .args(args)
            .env_remove("GITHUB_ACTIONS");
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().unwrap()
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
fn assert_fails_with(output: &Output, needles: &[&str]) {
    let err = stderr(output);
    assert!(!output.status.success(), "expected failure:\n{err}");
    for needle in needles {
        assert!(err.contains(needle), "expected {needle:?} in:\n{err}");
    }
}

/// An upstream commit, then `main`: one upstream file edited with the notice,
/// `Cargo.lock` edited (it cannot carry one), a file of MokeQL's own, the
/// recorded base and the generated patch list.
fn main_built_on_upstream() -> Repo {
    main_built_on_upstream_with(&[], &[])
}

/// `main_built_on_upstream`, with more files in the upstream commit, and
/// `main` moving some of them (`git mv from to`).
fn main_built_on_upstream_with(upstream_files: &[(&str, &str)], moves: &[(&str, &str)]) -> Repo {
    let repo = Repo::new();
    for (path, content) in upstream_files {
        repo.write(path, content);
    }
    repo.write("Cargo.toml", "[workspace]\nmembers = [\"src\"]\n");
    repo.write("Cargo.lock", "# generated\nversion = 4\n");
    repo.write("README.md", "# Engine\n\nUpstream's README.\n");
    repo.write("src/lib.rs", "pub fn f() {}\n");
    repo.write("tests/request.json", "{\"query\": \"{ albums { id } }\"}\n");
    let base = repo.commit("upstream");

    repo.write(
        "xtask/upstream-base",
        &format!("# the upstream split commit main is built on\n{base}\n"),
    );
    repo.write(
        "src/lib.rs",
        &format!("{NOTICE_RS}\npub fn f() {{}}\npub fn g() {{}}\n"),
    );
    repo.write("Cargo.lock", "# generated\nversion = 4\n[[package]]\n");
    repo.write("crates/mcp/src/lib.rs", "pub fn serve() {}\n");
    for (from, to) in moves {
        repo.git(&["mv", from, to]);
    }
    assert_passes(&repo.xtask(&["patches"]));
    repo.commit("MokeQL on top of upstream");
    repo
}

#[test]
fn main_with_every_edited_upstream_file_noticed_passes_the_check() {
    let repo = main_built_on_upstream();
    assert_passes(&repo.xtask(&["patches", "--check"]));
}

#[test]
fn sqlserver_notices_are_required_only_for_the_import_and_only_at_recorded_paths() {
    let repo = main_built_on_upstream();
    let path = "connectors/sqlserver/crates/cli/src/main.rs";
    let sdk = "connectors/sqlserver/crates/ndc-sqlserver/bin/cli.rs";
    let notice = "// Modified by MokeQL contributors: rename command\nfn main() {}\n";
    repo.write(path, "fn main() {}");
    repo.write(sdk, notice);
    let license = "connectors/sqlserver/LICENSE.txt";
    for file in [
        license,
        "connectors/sqlserver/Dockerfile",
        "connectors/sqlserver/Dockerfile.dockerignore",
        "connectors/sqlserver/crates/cli/tests/command.rs",
        "connectors/sqlserver/crates/ndc-sqlserver/tests/command.rs",
        "connectors/sqlserver/crates/ndc-sqlserver/tests/engine/auth.json",
        "connectors/sqlserver/crates/ndc-sqlserver/tests/engine/metadata.json",
        "connectors/sqlserver/crates/ndc-sqlserver/tests/mokeql.rs",
    ] {
        repo.write(file, "");
    }
    let original = repo.git(&["hash-object", path]);
    repo.write(
        "xtask/sqlserver-v2.0.2",
        &format!("{original} crates/cli/src/main.rs\n"),
    );
    assert_passes(&repo.xtask(&["patches"]));
    assert_passes(&repo.xtask(&["patches", "--check"]));

    repo.write(path, "fn main() { run() }");
    assert_fails_with(&repo.xtask(&["patches", "--check"]), &[path, "notice"]);
    repo.write(path, notice);
    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &["MOKEQL_PATCHES.md is stale"],
    );
    assert_passes(&repo.xtask(&["patches"]));
    let list = repo.read("MOKEQL_PATCHES.md");
    let section = list
        .split_once("## Vendored SQL Server connector")
        .unwrap()
        .1;
    assert!(section.contains(path) && section.contains(sdk));
    assert_passes(&repo.xtask(&["patches", "--check"]));

    let own = "connectors/sqlserver/other.rs";
    repo.write(own, notice);
    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[own, "unrecorded addition"],
    );
    fs::remove_file(repo.dir.join(own)).unwrap();
    repo.write(sdk, NOTICE_RS);
    assert_fails_with(&repo.xtask(&["patches", "--check"]), &[sdk, "notice"]);
    repo.write(sdk, notice);
    fs::remove_file(repo.dir.join(license)).unwrap();
    assert_fails_with(&repo.xtask(&["patches", "--check"]), &[license, "missing"]);
    repo.write(license, "");
    fs::remove_file(repo.dir.join(path)).unwrap();
    assert_fails_with(&repo.xtask(&["patches", "--check"]), &[path, "missing"]);
}

#[test]
fn the_patch_list_is_generated_from_the_notices_and_says_so_at_its_top() {
    let repo = main_built_on_upstream();
    let list = repo.read("MOKEQL_PATCHES.md");
    let first_line = list.lines().next().unwrap();
    assert!(
        first_line.contains("Generated by `cargo xtask patches`")
            && first_line.contains("Do not edit by hand"),
        "{first_line}"
    );
    assert!(
        list.contains("| `src/lib.rs` | adds g for the MCP frontend |\n"),
        "{list}"
    );
    assert!(list.contains("| `Cargo.lock` |"), "{list}");
    assert!(!list.contains("crates/mcp"), "{list}");
}

#[test]
fn a_branch_editing_an_upstream_file_without_the_notice_fails_the_check() {
    let repo = main_built_on_upstream();
    repo.git(&["switch", "-q", "-c", "test-branch"]);
    repo.write("README.md", "# MokeQL\n\nOur README.\n");
    repo.commit("edit an upstream file without the notice");

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[
            "`README.md` differs from upstream but lacks the MokeQL notice",
            "<!-- MokeQL modified this upstream file: <one-line reason> -->",
        ],
    );
}

#[test]
fn an_uncommitted_edit_without_the_notice_fails_the_check_too() {
    let repo = main_built_on_upstream();
    repo.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"src\", \"xtask\"]\n",
    );

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[
            "`Cargo.toml` differs from upstream",
            "# MokeQL modified this upstream file: <one-line reason>",
        ],
    );
}

#[test]
fn a_new_notice_without_regenerating_the_list_fails_until_it_is_regenerated() {
    let repo = main_built_on_upstream();
    repo.write(
        "README.md",
        &format!("{NOTICE_MD}\n# MokeQL\n\nOur README.\n"),
    );

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[
            "MOKEQL_PATCHES.md is stale",
            "| `README.md` | MokeQL's own README |",
        ],
    );
    assert_passes(&repo.xtask(&["patches"]));
    assert_passes(&repo.xtask(&["patches", "--check"]));
}

#[test]
fn a_hand_edited_patch_list_fails_the_check() {
    let repo = main_built_on_upstream();
    let list = repo.read("MOKEQL_PATCHES.md");
    repo.write("MOKEQL_PATCHES.md", &list.replace("adds g", "adds h"));

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &["MOKEQL_PATCHES.md is stale"],
    );
}

#[test]
fn a_notice_on_a_file_upstream_does_not_have_fails() {
    let repo = main_built_on_upstream();
    repo.write(
        "crates/mcp/src/lib.rs",
        &format!("{NOTICE_RS}\npub fn serve() {{}}\n"),
    );

    assert_fails_with(
        &repo.xtask(&["patches"]),
        &["`crates/mcp/src/lib.rs` carries the MokeQL notice but is not an upstream file"],
    );
}

#[test]
fn a_notice_without_a_reason_fails() {
    let repo = main_built_on_upstream();
    repo.write(
        "README.md",
        "<!-- MokeQL modified this upstream file: -->\n# MokeQL\n",
    );

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &["`README.md`: the MokeQL notice gives no reason"],
    );
}

#[test]
fn a_notice_below_the_first_lines_does_not_count() {
    let repo = main_built_on_upstream();
    let filler = "\n".repeat(12);
    repo.write("README.md", &format!("# MokeQL\n{filler}{NOTICE_MD}\n"));

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &["`README.md` differs from upstream but lacks the MokeQL notice"],
    );
}

#[test]
fn an_edited_file_that_cannot_hold_a_comment_gets_no_comment_line_suggested() {
    let repo = main_built_on_upstream();
    repo.write(
        "tests/request.json",
        "{\"query\": \"{ artists { id } }\"}\n",
    );

    let output = repo.xtask(&["patches", "--check"]);
    assert_fails_with(
        &output,
        &[
            "`tests/request.json` differs from upstream but lacks the MokeQL notice",
            "xtask knows no comment syntax for `request.json`",
        ],
    );
    assert!(
        !stderr(&output).contains("# MokeQL modified"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn an_upstream_base_outside_the_history_of_head_fails() {
    let repo = main_built_on_upstream();
    repo.git(&["switch", "-q", "-c", "elsewhere"]);
    repo.write("other.txt", "not on main\n");
    let elsewhere = repo.commit("a commit main does not contain");
    repo.git(&["switch", "-q", "main"]);
    repo.write("xtask/upstream-base", &format!("{elsewhere}\n"));

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[&format!(
            "the upstream base {elsewhere} (xtask/upstream-base) is not in the history of HEAD"
        )],
    );
}

#[test]
fn deleting_an_upstream_file_fails() {
    let repo = main_built_on_upstream();
    repo.git(&["rm", "-q", "README.md"]);
    repo.commit("delete an upstream file");

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &["`README.md`: an upstream file is deleted"],
    );
}

/// `main_built_on_upstream`, but upstream also has `changelog.md`, which
/// `main` moves to `UPSTREAM-CHANGELOG.md`, as `MOVED` in
/// xtask/src/patches.rs records (spec 08).
fn main_with_upstream_changelog() -> Repo {
    main_built_on_upstream_with(
        &[("changelog.md", "# Changelog\n\n## v1\n\n- First release.\n")],
        &[("changelog.md", "UPSTREAM-CHANGELOG.md")],
    )
}

#[test]
fn moving_an_upstream_file_to_its_recorded_path_passes_and_is_listed() {
    let repo = main_with_upstream_changelog();

    assert_passes(&repo.xtask(&["patches", "--check"]));
    let list = repo.read("MOKEQL_PATCHES.md");
    assert!(
        list.contains("| `changelog.md` | `UPSTREAM-CHANGELOG.md` |"),
        "{list}"
    );
}

#[test]
fn moving_an_upstream_file_anywhere_else_fails_naming_its_recorded_path() {
    let repo = main_with_upstream_changelog();
    repo.git(&["mv", "UPSTREAM-CHANGELOG.md", "HISTORY.md"]);
    repo.commit("move the upstream changelog elsewhere");

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[
            "`changelog.md` is moved to `UPSTREAM-CHANGELOG.md` by `MOVED`",
            "`UPSTREAM-CHANGELOG.md` is missing",
        ],
    );
}

/// Otherwise the patch list would record a move that never happened.
#[test]
fn a_recorded_move_that_was_not_made_fails() {
    let repo = main_with_upstream_changelog();
    let still_there = "`changelog.md` is moved to `UPSTREAM-CHANGELOG.md` by `MOVED` in \
                       xtask/src/patches.rs, but is still at its upstream path";

    repo.write("changelog.md", &repo.read("UPSTREAM-CHANGELOG.md"));
    assert_fails_with(&repo.xtask(&["patches", "--check"]), &[still_there]);

    repo.git(&["rm", "-q", "UPSTREAM-CHANGELOG.md"]);
    assert_fails_with(&repo.xtask(&["patches", "--check"]), &[still_there]);
}

#[test]
fn editing_a_moved_upstream_file_needs_the_notice() {
    let repo = main_with_upstream_changelog();
    repo.write(
        "UPSTREAM-CHANGELOG.md",
        "# Changelog\n\n## v1\n\n- First release, renamed.\n",
    );
    repo.commit("edit the moved upstream changelog");

    assert_fails_with(
        &repo.xtask(&["patches", "--check"]),
        &[
            "`UPSTREAM-CHANGELOG.md` differs from upstream's `changelog.md` but lacks the MokeQL notice",
            "<!-- MokeQL modified this upstream file: <one-line reason> -->",
        ],
    );

    let notice = "<!-- MokeQL modified this upstream file: renames the first release -->";
    repo.write(
        "UPSTREAM-CHANGELOG.md",
        &format!("{notice}\n# Changelog\n\n## v1\n\n- First release, renamed.\n"),
    );
    assert_passes(&repo.xtask(&["patches"]));
    assert_passes(&repo.xtask(&["patches", "--check"]));
    let list = repo.read("MOKEQL_PATCHES.md");
    assert!(
        list.contains("| `UPSTREAM-CHANGELOG.md` | renames the first release |"),
        "{list}"
    );
}

/// What a boat sandbox gets: the same files in a new repository with one
/// commit and no history, so the upstream base is not there.
fn copy_without_history(from: &Repo) -> Repo {
    let copy = Repo::new();
    for file in from.git(&["ls-files"]).lines() {
        copy.write(file, &from.read(file));
    }
    copy.commit("worktree");
    copy
}

#[test]
fn without_the_upstream_base_only_the_notices_and_the_list_are_checked() {
    let repo = main_built_on_upstream();
    let copy = copy_without_history(&repo);

    let output = copy.xtask(&["patches", "--check"]);
    assert_passes(&output);
    assert!(
        stderr(&output).contains("is not in this checkout"),
        "{}",
        stderr(&output)
    );

    copy.write("README.md", &format!("{NOTICE_MD}\n# MokeQL\n"));
    assert_fails_with(
        &copy.xtask(&["patches", "--check"]),
        &["MOKEQL_PATCHES.md is stale"],
    );
}

#[test]
fn on_github_actions_a_missing_upstream_base_is_an_error() {
    let repo = main_built_on_upstream();
    let copy = copy_without_history(&repo);

    assert_fails_with(
        &copy.xtask_with(&["patches", "--check"], &[("GITHUB_ACTIONS", "true")]),
        &["is not in this checkout: CI must check out the whole history"],
    );
}

/// With the machine's git configuration (CI's checkout may rely on it) and
/// its environment: on GitHub Actions the whole check runs, on a boat
/// sandbox the notices and the list.
#[test]
fn this_repository_passes_the_check() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(root)
        .args(["patches", "--check"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert_passes(&output);
}

#[test]
fn postgres_import_requires_a_notice_for_a_changed_blob() {
    let repo = main_built_on_upstream();
    repo.write("connectors/postgres/Dockerfile", "");
    repo.write(
        "connectors/postgres/crates/connectors/ndc-postgres/bin/leases.rs",
        "",
    );
    let source = "connectors/postgres/Cargo.toml";
    repo.write(source, "[workspace]\n");
    let original = repo.git(&["hash-object", source]);
    repo.write("xtask/postgres-v3.1.1", &format!("{original} Cargo.toml\n"));
    assert_passes(&repo.xtask(&["patches"]));
    repo.write(source, "[workspace]\nmembers = []\n");
    assert_fails_with(&repo.xtask(&["patches"]), &[source, "notice"]);
    repo.write(
        source,
        "# Modified by MokeQL contributors: isolate the workspace\n[workspace]\nmembers = []\n",
    );
    assert_passes(&repo.xtask(&["patches"]));
    fs::remove_file(repo.dir.join(source)).unwrap();
    assert_fails_with(&repo.xtask(&["patches"]), &[source, "missing"]);
}
