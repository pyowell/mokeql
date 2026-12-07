//! The fixture of metadata written for the upstream engine
//! (`tests/fixtures/upstream`) converts to the hand-written files in
//! `tests/fixtures/expected`, with the hand-written report
//! `tests/fixtures/report.txt`, and converting the result changes nothing
//! (#46, "Done when").
//!
//! The fixture holds each kind of name the converter rewrites:
//!
//! - `metadata.json`, OpenDD metadata that the engine loads (the engine's
//!   tests check that): session variables in a model's select filter and
//!   argument preset, a type's input field preset, an authorization rule of
//!   a command and a connector link's argument preset; a forwarded header;
//!   the plugin header of a lifecycle plugin hook. Two old names it must
//!   leave as is: a literal value and a header the connector reads.
//! - `auth_config.json`, an auth config: the JWT claims namespace, JWT claim
//!   mappings (the role claims and a custom claim), noAuth session
//!   variables, a webhook's forwarded header and a trace attribute mapping.
//!   Left as is: the JWT claim paths, which tokens decide.
//! - `schema_refs.json`, a JSON Schema of the user's own that refers to
//!   upstream's metadata schema by `$id` and `$ref`.
//!
//! The fixtures are written in the layout `serde_json` pretty-prints, so the
//! converted copies compare byte for byte.

use std::fs;
use std::path::{Path, PathBuf};

use mokeql_migrate::{Args, Summary, convert, run};
use pretty_assertions::assert_eq;

const FILES: [&str; 3] = ["auth_config.json", "metadata.json", "schema_refs.json"];

/// Relative, as the report names files the way the input was given; tests
/// run in the crate's directory.
const INPUT: &str = "tests/fixtures/upstream";
const EXPECTED: &str = "tests/fixtures/expected";
const REPORT: &str = "tests/fixtures/report.txt";

/// A dry run over the fixture; a run that writes a copy writes all 3 files.
const SUMMARY: Summary = Summary {
    files: 3,
    changes: 18,
    left_as_is: 4,
    written: 0,
};

fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()))
}

fn read_json(path: impl AsRef<Path>) -> serde_json::Value {
    serde_json::from_str(&read(path)).unwrap()
}

/// An empty directory of this test's own under Cargo's scratch directory.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("mokeql-migrate")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn args(input: impl Into<PathBuf>, output: Option<PathBuf>, in_place: bool) -> Args {
    Args {
        input: input.into(),
        output,
        in_place,
    }
}

#[test]
fn each_fixture_file_converts_to_its_expected_file() {
    for name in FILES {
        let conversion = convert(read_json(Path::new(INPUT).join(name)));
        assert_eq!(
            conversion.document,
            read_json(Path::new(EXPECTED).join(name)),
            "{name}"
        );
    }
}

#[test]
fn the_report_lists_each_change_and_each_name_left_as_is() {
    let mut report = Vec::new();

    let summary = run(&args(INPUT, None, false), &mut report).unwrap();

    assert_eq!(String::from_utf8(report).unwrap(), read(REPORT));
    assert_eq!(summary, SUMMARY);
}

#[test]
fn the_written_copy_is_the_expected_files_byte_for_byte() {
    let output = scratch("copy");

    let summary = run(&args(INPUT, Some(output.clone()), false), &mut Vec::new()).unwrap();

    assert_eq!(
        summary,
        Summary {
            written: 3,
            ..SUMMARY
        }
    );
    for name in FILES {
        assert_eq!(
            read(output.join(name)),
            read(Path::new(EXPECTED).join(name)),
            "{name}"
        );
    }
}

#[test]
fn a_second_run_over_the_output_is_a_no_op() {
    let output = scratch("second-run");
    run(&args(INPUT, Some(output.clone()), false), &mut Vec::new()).unwrap();
    let before: Vec<String> = FILES.iter().map(|name| read(output.join(name))).collect();

    let mut report = Vec::new();
    let summary = run(&args(&output, None, true), &mut report).unwrap();

    let report = String::from_utf8(report).unwrap();
    assert_eq!(summary.changes, 0, "{report}");
    assert_eq!(summary.left_as_is, SUMMARY.left_as_is, "{report}");
    assert!(report.ends_with("rewrote 0 files in place.\n"), "{report}");
    let after: Vec<String> = FILES.iter().map(|name| read(output.join(name))).collect();
    assert_eq!(after, before);
}

#[test]
fn converting_the_expected_files_changes_nothing() {
    for name in FILES {
        let expected = read_json(Path::new(EXPECTED).join(name));
        let conversion = convert(expected.clone());
        assert_eq!(conversion.changes, vec![], "{name}");
        assert_eq!(conversion.document, expected, "{name}");
    }
}

#[test]
fn without_output_or_in_place_nothing_is_written() {
    let dir = scratch("dry-run");
    let input = dir.join("metadata.json");
    fs::copy(Path::new(INPUT).join("metadata.json"), &input).unwrap();

    let summary = run(&args(&input, None, false), &mut Vec::new()).unwrap();

    assert!(summary.changes > 0);
    assert_eq!(read(&input), read(Path::new(INPUT).join("metadata.json")));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn the_input_file_is_never_the_output_unless_in_place() {
    let dir = scratch("same-file");
    let input = dir.join("metadata.json");
    fs::copy(Path::new(INPUT).join("metadata.json"), &input).unwrap();

    let error = run(&args(&input, Some(input.clone()), false), &mut Vec::new()).unwrap_err();

    assert!(error.to_string().contains("--in-place"), "{error}");
    assert_eq!(read(&input), read(Path::new(INPUT).join("metadata.json")));

    run(&args(&input, None, true), &mut Vec::new()).unwrap();
    assert_eq!(
        read(&input),
        read(Path::new(EXPECTED).join("metadata.json"))
    );
}

#[test]
fn a_directory_is_not_written_inside_itself() {
    let dir = scratch("inside");
    let error = run(&args(&dir, Some(dir.join("out")), false), &mut Vec::new()).unwrap_err();
    assert!(error.to_string().contains("inside the input"), "{error}");
}

#[test]
fn a_file_that_is_not_json_stops_the_run_before_anything_is_written() {
    let dir = scratch("not-json");
    let input = dir.join("in");
    fs::create_dir_all(&input).unwrap();
    fs::copy(Path::new(INPUT).join("metadata.json"), input.join("a.json")).unwrap();
    fs::write(input.join("b.json"), "{ not json").unwrap();
    let output = dir.join("out");

    let error = run(&args(&input, Some(output.clone()), false), &mut Vec::new()).unwrap_err();

    assert!(error.to_string().contains("b.json"), "{error}");
    assert!(!output.exists());
}

#[test]
fn only_json_files_are_read_and_dot_names_are_skipped() {
    let dir = scratch("listing");
    let input = dir.join("in");
    fs::create_dir_all(input.join("nested")).unwrap();
    fs::create_dir_all(input.join(".hidden")).unwrap();
    fs::copy(
        Path::new(INPUT).join("schema_refs.json"),
        input.join("nested/schema_refs.json"),
    )
    .unwrap();
    fs::write(input.join(".hidden/broken.json"), "not json").unwrap();
    fs::write(input.join("notes.txt"), "not json").unwrap();
    let output = dir.join("out");

    let summary = run(&args(&input, Some(output.clone()), false), &mut Vec::new()).unwrap();

    assert_eq!(summary.files, 1);
    assert_eq!(
        read(output.join("nested/schema_refs.json")),
        read(Path::new(EXPECTED).join("schema_refs.json"))
    );
    assert!(!output.join("notes.txt").exists());
}

/// A copy of `in/b` written to `in`: the copy of `in/b/b/x.json` would land
/// on the input file `in/b/x.json`.
#[test]
fn a_copy_never_lands_on_an_input_file() {
    let dir = scratch("ancestor");
    let input = dir.join("b");
    fs::create_dir_all(input.join("b")).unwrap();
    fs::copy(Path::new(INPUT).join("metadata.json"), input.join("x.json")).unwrap();
    fs::copy(
        Path::new(INPUT).join("schema_refs.json"),
        input.join("b/x.json"),
    )
    .unwrap();

    let error = run(&args(&input, Some(dir), false), &mut Vec::new()).unwrap_err();

    assert!(error.to_string().contains("would overwrite"), "{error}");
    assert_eq!(
        read(input.join("x.json")),
        read(Path::new(INPUT).join("metadata.json"))
    );
}
