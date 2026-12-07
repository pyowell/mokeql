//! Two runs of the `synthetic-supergraph` binary with the same arguments
//! write byte-for-byte identical files, for both permission shapes; with no
//! `--permissions` flag the files are exactly those of the first generator
//! (#8), whose SHA-256 digests are recorded here.

use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use synthetic_supergraph::{Permissions, Shape, presets};

/// The SHA-256 of every file a run with no arguments writes, recorded from
/// the generator as #8 merged it (commit e561adec5), before the light
/// permission shape existed. The default output must never change: a change
/// to the heavy shape is a new shape, not an edit of this table.
const DEFAULT_PRESET_DIGESTS: [(&str, &str); 9] = [
    (
        "supergraph-50m-1r.json",
        "b5216031d83fea71cc2b4b37f4dc813bd1c4a9318b7c2fb55a0b14de9e39c44e",
    ),
    (
        "supergraph-50m-10r.json",
        "d6c1b81a1a0ee7af3c7e8a37bc5528e4d5d238b70c8e4a6c5a4e619d8466dc94",
    ),
    (
        "supergraph-50m-20r.json",
        "544482b835893b658eb6fd51eadfda3298b7cbe15f73930e04a4dfd0039bfd6f",
    ),
    (
        "supergraph-500m-1r.json",
        "7b5566ff3e01ef74814a58f0dfa42a4c042f07a66242d3bbdcbcd9b7347c71b1",
    ),
    (
        "supergraph-500m-10r.json",
        "e62e493aa23e9054955961916cd34bb04b6fff00475c8b9b82b7d11636dc2891",
    ),
    (
        "supergraph-500m-20r.json",
        "a1ea648d686ab049760ca2da80ee59268b4fb2a4fb6d624563e968acd8c2795d",
    ),
    (
        "supergraph-2000m-1r.json",
        "aaf18b2f9489d7bb6c4ab97911fdf8bdbe0536aea61258a4ee195fd0a7eff612",
    ),
    (
        "supergraph-2000m-10r.json",
        "09c257e314f92d5a6577c8e414fec5f2c5fbc17ae0b671fe5b76c3d901db1b69",
    ),
    (
        "supergraph-2000m-20r.json",
        "5c77c665eedad8f3fe4c4ad856387e89a8f4b3d9dff06b1863e05491287be751",
    ),
];

/// The same for [`CUSTOM_SHAPE`] with no `--permissions`.
const CUSTOM_SHAPE_DIGEST: (&str, &str) = (
    "supergraph-123m-7r.json",
    "2f440a099dd68e151c3b735a2e72b5d3f22a3dd29695015c2822a0abf5b3b615",
);

const CUSTOM_SHAPE: [&str; 6] = [
    "--models",
    "123",
    "--roles",
    "7",
    "--connector-url",
    "http://connector.invalid:9999",
];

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

fn sha256(path: &Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()))
}

fn assert_digests(dir: &Path, expected: &[(&str, &str)]) {
    let mut names: Vec<&str> = expected.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    assert_eq!(file_names(dir), names);
    for (name, digest) in expected {
        assert_eq!(
            sha256(&dir.join(name)),
            *digest,
            "{name} is not the file the default generator wrote"
        );
    }
}

fn preset_names(permissions: Permissions) -> Vec<String> {
    let mut names: Vec<String> = presets(permissions).iter().map(Shape::file_name).collect();
    names.sort();
    names
}

#[test]
fn two_runs_write_the_recorded_default_presets() {
    let first = scratch_dir("presets-1");
    let second = scratch_dir("presets-2");
    run(&first, &[]);
    // Naming the default shape writes the same files.
    run(&second, &["--permissions", "heavy"]);

    assert_eq!(file_names(&first), preset_names(Permissions::Heavy));
    assert_digests(&first, &DEFAULT_PRESET_DIGESTS);
    assert_same_files(&first, &second);

    std::fs::remove_dir_all(first).unwrap();
    std::fs::remove_dir_all(second).unwrap();
}

#[test]
fn two_runs_write_identical_light_presets() {
    let first = scratch_dir("light-1");
    let second = scratch_dir("light-2");
    run(&first, &["--permissions", "light"]);
    run(&second, &["--permissions", "light"]);

    assert_eq!(file_names(&first), preset_names(Permissions::Light));
    assert_same_files(&first, &second);

    // Every light file with row filters differs from its heavy counterpart.
    // A one-role graph has only `admin`, which has no row filter, so there
    // the two shapes write the same bytes.
    for (heavy_name, heavy_digest) in DEFAULT_PRESET_DIGESTS {
        let name = heavy_name.replace(".json", "-light.json");
        let digest = sha256(&first.join(&name));
        if heavy_name.ends_with("-1r.json") {
            assert_eq!(digest, heavy_digest, "{name}");
        } else {
            assert_ne!(digest, heavy_digest, "{name}");
        }
    }

    std::fs::remove_dir_all(first).unwrap();
    std::fs::remove_dir_all(second).unwrap();
}

#[test]
fn two_runs_write_identical_custom_shapes() {
    let first = scratch_dir("custom-1");
    let second = scratch_dir("custom-2");
    run(&first, &CUSTOM_SHAPE);
    run(&second, &CUSTOM_SHAPE);

    assert_digests(&first, &[CUSTOM_SHAPE_DIGEST]);
    assert_same_files(&first, &second);

    std::fs::remove_dir_all(first).unwrap();
    std::fs::remove_dir_all(second).unwrap();
}

#[test]
fn two_runs_write_identical_light_custom_shapes() {
    let first = scratch_dir("light-custom-1");
    let second = scratch_dir("light-custom-2");
    let args: Vec<&str> = CUSTOM_SHAPE
        .iter()
        .copied()
        .chain(["--permissions", "light"])
        .collect();
    run(&first, &args);
    run(&second, &args);

    assert_eq!(file_names(&first), ["supergraph-123m-7r-light.json"]);
    assert_same_files(&first, &second);
    assert_ne!(
        sha256(&first.join("supergraph-123m-7r-light.json")),
        CUSTOM_SHAPE_DIGEST.1
    );

    std::fs::remove_dir_all(first).unwrap();
    std::fs::remove_dir_all(second).unwrap();
}

#[test]
fn an_unknown_permission_shape_is_refused() {
    let dir = scratch_dir("unknown");
    let output = Command::new(env!("CARGO_BIN_EXE_synthetic-supergraph"))
        .arg("--out")
        .arg(&dir)
        .args(["--permissions", "medium"])
        .output()
        .expect("the binary starts");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("expected heavy or light"), "{stderr}");
    assert!(!dir.exists(), "nothing is written");
}
