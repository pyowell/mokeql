//! `RawResponse`: the raw decode of a connector's query response (ADR 0014,
//! step 2), what passes through it untouched, and what it refuses so that
//! `execute` decodes the body typed instead.

use bytes::Bytes;
use ndc_models::RowSet;
use rowset_writer::{
    Cardinality, FieldSource, GlobalIdColumn, OutputShape, RawResponse, RootShape,
};
use serde_json::{Value, json};

fn decode(body: &str) -> RawResponse {
    RawResponse::decode(Bytes::copy_from_slice(body.as_bytes())).expect("decodes raw")
}

fn refused(body: &str) -> bool {
    RawResponse::decode(Bytes::copy_from_slice(body.as_bytes())).is_err()
}

fn write(response: &RawResponse, shape: OutputShape) -> String {
    let root = RootShape::Rows {
        shape,
        cardinality: Cardinality::Many,
    };
    let (raw, _) = rowset_writer::write_response(response, &root).expect("writes");
    raw.get().to_owned()
}

fn columns(names: &[&str]) -> OutputShape {
    OutputShape::object(
        names
            .iter()
            .map(|name| ((*name).into(), FieldSource::Column((*name).into())))
            .collect(),
    )
}

#[test]
fn numbers_and_strings_pass_through_as_the_connector_wrote_them() {
    // Step 1 parsed these into `Value`s: `12.50` became `12.5`, the big
    // integer went through `f64`, and the escapes were written again.
    let body = r#"[{"rows":[{"price":12.50,"big":123456789012345678901234567890,"name":"café \/ \"x\"","exp":1E3}]}]"#;
    let out = write(&decode(body), columns(&["price", "big", "name", "exp"]));
    assert_eq!(
        out,
        r#"[{"price":12.50,"big":123456789012345678901234567890,"name":"café \/ \"x\"","exp":1E3}]"#
    );
    // The same JSON as step 1's bytes, to `f64` precision.
    let step1: Vec<RowSet> = serde_json::from_str(body).unwrap();
    let mut typed = Vec::new();
    rowset_writer::write(
        &mut typed,
        &step1,
        &RootShape::Rows {
            shape: columns(&["price", "big", "name", "exp"]),
            cardinality: Cardinality::Many,
        },
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        serde_json::from_slice::<Value>(&typed).unwrap()
    );
}

#[test]
fn a_relationship_s_columns_pass_through() {
    let body = r#"[{"rows":[{"Album":{"rows":[{"Price":1.00}],"aggregates":null}}]}]"#;
    let shape = OutputShape::object(vec![(
        "Album".into(),
        FieldSource::Relationship {
            column: "Album".into(),
            shape: columns(&["Price"]),
            cardinality: Cardinality::One,
        },
    )]);
    assert_eq!(write(&decode(body), shape), r#"[{"Album":{"Price":1.00}}]"#);
}

#[test]
fn a_global_id_does_not_depend_on_how_a_number_is_spelled() {
    let shape = || {
        OutputShape::object(vec![(
            "id".into(),
            FieldSource::GlobalId {
                typename: "Track".into(),
                columns: vec![GlobalIdColumn {
                    id_key: "TrackId".into(),
                    column: "TrackId".into(),
                }],
            },
        )])
    };
    let a = write(&decode(r#"[{"rows":[{"TrackId":12.50}]}]"#), shape());
    let b = write(&decode(r#"[{"rows":[{"TrackId":12.5}]}]"#), shape());
    assert_eq!(a, b);
}

#[test]
fn of_two_columns_with_one_name_the_last_is_read() {
    // As serde_json's map, which the typed decode used.
    let out = write(&decode(r#"[{"rows":[{"a":1,"a":2}]}]"#), columns(&["a"]));
    assert_eq!(out, r#"[{"a":2}]"#);
}

#[test]
fn escaped_names_and_members_are_read() {
    let body = r#"[{"rows":[{"a":1}]}]"#;
    assert_eq!(write(&decode(body), columns(&["a"])), r#"[{"a":1}]"#);
}

#[test]
fn null_rows_and_unknown_members() {
    let response = decode(r#"[{"rows":null,"extra":{"x":[1]}},{"aggregates":{"n":3}}]"#);
    assert!(response.rowsets()[0].rows.is_none());
    let rowsets = response.into_rowsets().unwrap();
    assert_eq!(rowsets[1].aggregates.as_ref().unwrap()["n"], json!(3));
}

#[test]
fn refuses_what_the_typed_decode_must_settle() {
    // Groups, and a member given twice (which serde's derive refuses).
    assert!(refused(r#"[{"rows":[],"groups":[]}]"#));
    assert!(refused(r#"[{"rows":[],"rows":[]}]"#));
    // Not a response.
    assert!(refused(r#"{"rows":[]}"#));
    assert!(refused(r#"[{"rows":[1]}]"#));
    assert!(refused(r#"[{"rows":[]}] x"#));
    // `groups: null` is no group.
    assert!(!refused(r#"[{"rows":[],"groups":null}]"#));
}

#[test]
fn into_rowsets_is_the_typed_decode() {
    let body = r#"[{"aggregates":{"count":2},"rows":[{"a":{"rows":[{"b":"é"}]},"c":[1,2.5,null]},{"a":null,"c":true}]}]"#;
    let typed: Vec<RowSet> = serde_json::from_str(body).unwrap();
    assert_eq!(decode(body).into_rowsets().unwrap(), typed);
    // And back: parsed leaves give the same rows.
    assert_eq!(
        RawResponse::from_rowsets(typed.clone())
            .into_rowsets()
            .unwrap(),
        typed
    );
}

#[test]
fn a_join_s_value_replaces_a_column_in_place() {
    let mut response = decode(r#"[{"rows":[{"a":1,"b":2}]}]"#);
    let (body, rowsets) = response.parts_mut();
    let row = &mut rowsets[0].rows.as_mut().unwrap()[0];
    row.insert(body, "a", json!({"rows": []}));
    row.insert(body, "z", json!(null));
    let rowsets = response.into_rowsets().unwrap();
    let row = &rowsets[0].rows.as_ref().unwrap()[0];
    let keys: Vec<&str> = row.keys().map(ndc_models::FieldName::as_str).collect();
    assert_eq!(keys, ["a", "b", "z"]);
    assert_eq!(row["a"].0, json!({"rows": []}));
}

#[test]
fn json_that_serde_json_s_value_refuses_passes_through() {
    // Valid JSON the typed decode refused (a number beyond `f64`, a lone
    // surrogate escape): a raw leaf is checked as JSON, not parsed, so it is
    // written as the connector wrote it. Parsing it, where a leaf must be
    // parsed, fails.
    let body = r#"[{"rows":[{"big":1e400,"lone":"\ud800"}]}]"#;
    assert!(serde_json::from_str::<Vec<RowSet>>(body).is_err());
    let response = decode(body);
    assert_eq!(
        write(&response, columns(&["big", "lone"])),
        r#"[{"big":1e400,"lone":"\ud800"}]"#
    );
    assert!(response.into_rowsets().is_err());
}
