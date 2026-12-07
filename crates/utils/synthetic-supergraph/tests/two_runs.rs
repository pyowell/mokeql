//! Two runs of the `synthetic-supergraph` binary with the same arguments
//! write byte-for-byte identical files.

use std::path::{Path, PathBuf};
use std::process::Command;

use synthetic_supergraph::{PRESETS, Shape};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "synthetic-supergraph-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn run(out: &Path, extra: &[&str]) {
    let status = Command::new(env!("CARGO_BIN_EXE_synthetic-supergraph"))
        .arg("--out")
        .arg(out)
        .args(extra)
        .status()
        .expect("the binary starts");
    assert!(status.success(), "synthetic-supergraph {extra:?}: {status}");
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn assert_same_files(first: &Path, second: &Path) {
    let names = file_names(first);
    assert_eq!(names, file_names(second));
    for name in &names {
        let a = std::fs::read(first.join(name)).unwrap();
        let b = std::fs::read(second.join(name)).unwrap();
        assert!(a == b, "{name} differs between two runs");
    }
}

#[test]
fn two_runs_write_identical_presets() {
    let first = scratch_dir("presets-1");
    let second = scratch_dir("presets-2");
    run(&first, &[]);
    run(&second, &[]);

    let mut expected: Vec<String> = PRESETS.iter().map(Shape::file_name).collect();
    expected.sort();
    assert_eq!(file_names(&first), expected);
    assert_same_files(&first, &second);

    std::fs::remove_dir_all(first).unwrap();
    std::fs::remove_dir_all(second).unwrap();
}

#[test]
fn two_runs_write_identical_custom_shapes() {
    let first = scratch_dir("custom-1");
    let second = scratch_dir("custom-2");
    let args = [
        "--models",
        "123",
        "--roles",
        "7",
        "--connector-url",
        "http://connector.invalid:9999",
    ];
    run(&first, &args);
    run(&second, &args);

    assert_eq!(file_names(&first), ["supergraph-123m-7r.json"]);
    assert_same_files(&first, &second);

    std::fs::remove_dir_all(first).unwrap();
    std::fs::remove_dir_all(second).unwrap();
}
