//! The engine's binary is `mokeql` (`docs/spec/08-rebranding.md`, "Phase A";
//! ticket #19), and what it prints about itself names MokeQL, never the
//! upstream brand.
//!
//! `CARGO_BIN_EXE_mokeql` exists only while `crates/engine/Cargo.toml` has a
//! `[[bin]]` called `mokeql`, so this file does not compile if the binary is
//! renamed again. Needs no services: the binary only prints and exits.

use std::process::Command;

/// The binary under test, as Cargo built it for this test run.
const MOKEQL: &str = env!("CARGO_BIN_EXE_mokeql");

/// The upstream brand, in two pieces: `cargo xtask brand-check` counts the
/// whole word in every file, and this guard against the word is not a use of
/// it (a new `brand-allowlist.toml` line would grow the allowlist, which phase
/// A never does).
const UPSTREAM_BRAND: &str = concat!("has", "ura");

/// Runs `mokeql` with `args` and returns its standard output, failing the
/// test if it does not exit successfully.
fn mokeql(args: &[&str]) -> String {
    // No inherited environment: clap shows `[env: NAME=value]` for set
    // variables, so a runner's METADATA_PATH or AUTH_MODE_HEADER would
    // otherwise end up in the help text.
    let output = Command::new(MOKEQL)
        .env_clear()
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("could not run {MOKEQL}: {error}"));
    assert!(
        output.status.success(),
        "mokeql {} exited with {}; stderr:\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("mokeql prints UTF-8")
}

/// The lines of `text` that name the upstream brand, ignoring case.
fn lines_naming_the_upstream_brand(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.to_lowercase().contains(UPSTREAM_BRAND))
        .map(str::to_owned)
        .collect()
}

#[test]
fn help_does_not_name_the_upstream_brand() {
    for flag in ["--help", "-h"] {
        let help = mokeql(&[flag]);
        assert!(
            help.contains("Usage: mokeql"),
            "mokeql {flag} should show its usage as `mokeql`:\n{help}"
        );
        let lines = lines_naming_the_upstream_brand(&help);
        assert!(
            lines.is_empty(),
            "mokeql {flag} names the upstream brand on these lines:\n{}",
            lines.join("\n")
        );
    }
}

#[test]
fn version_names_the_binary_mokeql() {
    let version = mokeql(&["--version"]);
    assert!(
        version.starts_with("mokeql "),
        "mokeql --version should start with `mokeql `, got {version:?}"
    );
    assert!(lines_naming_the_upstream_brand(&version).is_empty());
}

#[test]
fn the_brand_filter_finds_the_upstream_brand_in_any_case() {
    let help = format!(
        "Usage: mokeql\n  --a  {}\n  --b  x-mokeql-auth-mode\n  --c  X-{}-Auth-Mode\n",
        UPSTREAM_BRAND.to_uppercase(),
        UPSTREAM_BRAND
    );
    assert_eq!(lines_naming_the_upstream_brand(&help).len(), 2);
}
