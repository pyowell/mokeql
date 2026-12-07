//! `mokeql migrate` (ADR 0011, #46), from the outside: the converted fixture
//! loads in MokeQL with no warning about an old-prefix session variable while
//! the original warns, and the subcommand explains itself and exits with the
//! status its help gives. The conversion itself is tested in
//! `crates/mokeql-migrate/tests/fixture.rs`, which owns the fixture.
//!
//! Needs no services: the binary only reads and writes files.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use metadata_resolve::Warning;
use metadata_resolve::configuration::Configuration;

/// The binary under test, as Cargo built it for this test run.
const MOKEQL: &str = env!("CARGO_BIN_EXE_mokeql");

/// The upstream brand, in two pieces, as in `mokeql_binary.rs`: a guard
/// against the word is not a use of it.
const UPSTREAM_BRAND: &str = concat!("has", "ura");

/// The fixture of metadata written for the upstream engine, and its
/// hand-written conversion.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../mokeql-migrate/tests/fixtures")
}

fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()))
}

/// The old-prefix session variable warnings building `metadata` yields.
fn old_session_variable_warnings(metadata: &str) -> Vec<String> {
    let metadata = open_dds::Metadata::from_json_str(metadata).expect("the fixture is OpenDD");
    let (_, warnings) =
        metadata_resolve::resolve(metadata, &Configuration::default()).expect("the fixture builds");
    warnings
        .iter()
        .filter(|warning| matches!(warning, Warning::OldSessionVariable(_)))
        .map(ToString::to_string)
        .collect()
}

/// Runs `mokeql` with `args`, with the environment the engine's image sets,
/// which a subcommand must not need or trip over.
fn mokeql(args: &[&OsStr]) -> Output {
    Command::new(MOKEQL)
        .env_clear()
        .env("METADATA_PATH", "app/metadata.json")
        .env("AUTHN_CONFIG_PATH", "app/auth_config.json")
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("could not run {MOKEQL}: {error}"))
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("mokeql prints UTF-8")
}

/// An empty directory of this test's own under Cargo's scratch directory.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("mokeql-migrate-binary")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_original_fixture_warns_and_the_converted_one_does_not() {
    let original = read(fixtures().join("upstream/metadata.json"));

    let warnings = old_session_variable_warnings(&original);
    // Model Albums reads two old-prefix variables, type Album one, and an
    // authorization rule of command getAlbums one.
    assert_eq!(warnings.len(), 4, "{warnings:#?}");
    for part in [
        "model Albums ",
        "type Album ",
        "command getAlbums ",
        "x-mokeql-album-id",
    ] {
        assert!(
            warnings.iter().any(|warning| warning.contains(part)),
            "no warning names {part:?}: {warnings:#?}"
        );
    }

    let converted = mokeql_migrate::convert(serde_json::from_str(&original).unwrap());
    let converted = serde_json::to_string(&converted.document).unwrap();
    assert_eq!(
        old_session_variable_warnings(&converted),
        Vec::<String>::new()
    );
}

/// The engine starts from metadata and auth config together: the converted
/// pair loads, while the original auth config does not parse, since MokeQL
/// reads only the `x-mokeql-*` role claims.
#[test]
fn the_converted_metadata_and_auth_config_load_in_the_engine() {
    let convert = |name: &str| {
        let original = serde_json::from_str(&read(fixtures().join("upstream").join(name))).unwrap();
        serde_json::to_string(&mokeql_migrate::convert(original).document).unwrap()
    };
    let metadata = convert("metadata.json");
    let auth_config = convert("auth_config.json");

    engine::resolve_metadata(&metadata, &auth_config, &Configuration::default())
        .expect("the converted fixture loads");

    let original_auth_config = read(fixtures().join("upstream/auth_config.json"));
    assert!(
        engine::resolve_metadata(&metadata, &original_auth_config, &Configuration::default())
            .is_err()
    );
}

#[test]
fn migrate_help_explains_the_command() {
    let output = mokeql(&[OsStr::new("migrate"), OsStr::new("--help")]);
    assert!(output.status.success(), "{output:?}");
    let help = stdout(&output);
    for part in [
        "Usage: mokeql migrate [OPTIONS] <PATH>",
        "x-mokeql-",
        "--output <PATH>",
        "--in-place",
        "Exit status",
    ] {
        assert!(help.contains(part), "{part:?} not in:\n{help}");
    }
    // It describes the old names without spelling them: help text never
    // names the upstream brand (spec 08, "CI guard"; as `mokeql --help`, #19).
    assert!(
        !help.to_lowercase().contains(UPSTREAM_BRAND),
        "mokeql migrate --help names the upstream brand:\n{help}"
    );
}

#[test]
fn mokeql_help_lists_migrate() {
    let output = mokeql(&[OsStr::new("--help")]);
    assert!(output.status.success(), "{output:?}");
    let help = stdout(&output);
    assert!(
        help.lines()
            .any(|line| line.trim_start().starts_with("migrate ")),
        "{help}"
    );
}

#[test]
fn migrate_writes_the_expected_copy_and_exits_1_for_names_left_as_is() {
    let out = scratch("copy");

    let output = mokeql(&[
        OsStr::new("migrate"),
        fixtures().join("upstream").as_os_str(),
        OsStr::new("--output"),
        out.as_os_str(),
    ]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = stdout(&output);
    assert!(
        report.contains("3 files: 18 changes, 4 names left as is; wrote 3 files to "),
        "{report}"
    );
    for name in ["auth_config.json", "metadata.json", "schema_refs.json"] {
        assert_eq!(
            read(out.join(name)),
            read(fixtures().join("expected").join(name)),
            "{name}"
        );
    }

    let again = mokeql(&[
        OsStr::new("migrate"),
        out.as_os_str(),
        OsStr::new("--in-place"),
    ]);
    assert_eq!(again.status.code(), Some(1), "{again:?}");
    assert!(
        stdout(&again)
            .contains("3 files: 0 changes, 4 names left as is; rewrote 0 files in place."),
        "{again:?}"
    );
}

#[test]
fn migrate_exits_0_when_nothing_is_left_as_is() {
    let output = mokeql(&[
        OsStr::new("migrate"),
        fixtures().join("upstream/schema_refs.json").as_os_str(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(stdout(&output).contains("1 file: 3 changes, 0 names left as is; nothing written"));
}

#[test]
fn migrate_exits_2_on_an_error() {
    let missing = scratch("missing").join("nothing-here.json");
    let output = mokeql(&[OsStr::new("migrate"), missing.as_os_str()]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("mokeql migrate: "), "{stderr}");
    assert!(stderr.contains("nothing-here.json"), "{stderr}");
}
