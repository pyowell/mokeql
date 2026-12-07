//! The step 2 prototypes of ADR 0014's benchmark (#83) against step 1: on the
//! recorded responses every variant must write the same bytes as
//! `rowset_writer::write`, and give the same errors where the prototypes
//! cover a case.

#[path = "../benches/support/mod.rs"]
mod support;

use rowset_writer::{Cardinality, FieldSource, OutputShape, RootShape};
use support::inputs::{self, column};
use support::variants::{VARIANTS, Variant};

fn write(variant: Variant, bytes: &[u8], root: &RootShape) -> Result<String, String> {
    let mut out = Vec::new();
    variant.decode_and_write(bytes, root, &mut out)?;
    Ok(String::from_utf8(out).expect("UTF-8"))
}

/// Every variant writes step 1's bytes.
fn same_bytes(bytes: &[u8], root: &RootShape) {
    let step1 = write(Variant::Step1, bytes, root).expect("step 1 writes");
    for variant in VARIANTS {
        let out = write(variant, bytes, root)
            .unwrap_or_else(|error| panic!("{} fails: {error}", variant.name()));
        assert!(
            out == step1,
            "{} writes other bytes than step 1",
            variant.name()
        );
    }
}

/// Every variant but `value_tree` fails with `error`.
fn same_error(bytes: &[u8], root: &RootShape, error: &str) {
    for variant in VARIANTS {
        if variant == Variant::ValueTree {
            continue;
        }
        assert_eq!(
            write(variant, bytes, root),
            Err(error.to_owned()),
            "{}",
            variant.name()
        );
    }
}

#[test]
fn every_bench_input_is_written_the_same() {
    for input in inputs::inputs() {
        same_bytes(input.bytes, &(input.root)());
    }
}

#[test]
fn two_levels_of_relationships_are_written_the_same() {
    let tracks = OutputShape::object(vec![column("TrackId"), column("Name")]);
    let albums = OutputShape::object(vec![
        ("__typename".into(), FieldSource::Constant("Album".into())),
        column("AlbumId"),
        column("Title"),
        (
            "Tracks".into(),
            FieldSource::Relationship {
                column: "Tracks".into(),
                shape: tracks,
                cardinality: Cardinality::Many,
            },
        ),
    ]);
    let root = RootShape::Rows {
        shape: OutputShape::object(vec![
            column("ArtistId"),
            column("Name"),
            (
                "Albums".into(),
                FieldSource::Relationship {
                    column: "Albums".into(),
                    shape: albums,
                    cardinality: Cardinality::Many,
                },
            ),
        ]),
        cardinality: Cardinality::Many,
    };
    same_bytes(
        include_bytes!("../fixtures/recorded/artists_albums_tracks.json"),
        &root,
    );
}

#[test]
fn null_relationships_no_rows_and_escapes_are_written_the_same() {
    let artist = OutputShape::object(vec![column("Name")]);
    let relationship = |cardinality| FieldSource::Relationship {
        column: "Artist".into(),
        shape: artist.clone(),
        cardinality,
    };
    let root = RootShape::Rows {
        shape: OutputShape::object(vec![
            column("Title"),
            ("one".into(), relationship(Cardinality::One)),
            column("Data"),
        ]),
        cardinality: Cardinality::Many,
    };
    let body = br#"[{"rows":[
        {"Title":"a \"quoted\" \u00e9 title","Artist":null,"Data":{"b":[1,2.5,null,true]}},
        {"Title":"x","Artist":{"rows":[]},"Data":null},
        {"Title":"y","Artist":{"rows":null},"Data":"s"},
        {"Title":"z","Artist":{"aggregates":5,"rows":[{"Name":"n1"},{"Name":"n2"}]},"Data":-3}
    ]}]"#;
    let step1 = write(Variant::Step1, body, &root).unwrap();
    assert_eq!(
        step1,
        r#"[{"Title":"a \"quoted\" é title","one":null,"Data":{"b":[1,2.5,null,true]}},{"Title":"x","one":null,"Data":null},{"Title":"y","one":null,"Data":"s"},{"Title":"z","one":{"Name":"n1"},"Data":-3}]"#
    );
    // Raw leaves keep the connector's escapes, so compare as JSON here.
    let step1: serde_json::Value = serde_json::from_str(&step1).unwrap();
    for variant in VARIANTS {
        let out = write(variant, body, &root).unwrap();
        let out: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(out, step1, "{}", variant.name());
    }
}

#[test]
fn a_missing_column_is_the_same_error() {
    let root = RootShape::Rows {
        shape: OutputShape::object(vec![column("Title"), column("Missing")]),
        cardinality: Cardinality::Many,
    };
    same_error(
        br#"[{"rows":[{"Title":"a"}]}]"#,
        &root,
        "missing field: Missing",
    );
}

#[test]
fn a_column_read_twice_is_the_same_error() {
    let root = RootShape::Rows {
        shape: OutputShape::object(vec![
            column("Title"),
            ("again".into(), FieldSource::Column("Title".into())),
        ]),
        cardinality: Cardinality::Many,
    };
    same_error(
        br#"[{"rows":[{"Title":"a"}]}]"#,
        &root,
        "missing field: Title",
    );
}

#[test]
fn no_rowset_is_the_same_error() {
    same_error(b"[]", &inputs::track_root(), "missing rowset");
}
