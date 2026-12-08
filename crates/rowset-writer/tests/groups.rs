//! The groups root case (`RootShape::Groups`, ADR 0016 adds it to ADR 0014's
//! interface): a `RowSet`'s `groups` written as an array of
//! `{"<group key>":{…},"<aggregates>":{…}}`.
//!
//! Every case runs through step 1's `write` and step 2's `write_response`.
//! The raw decode refuses a `RowSet` with groups, so `execute` decodes such a
//! response typed and hands it over with `RawResponse::from_rowsets`; the
//! cases do the same, and both paths must give the same bytes or error.

use ndc_models::RowSet;
use rowset_writer::{AggregateField, AggregateShape, GroupsShape, RawResponse, RootShape};
use serde_json::{Value, json};

fn write(rowsets: &Value, root: &RootShape) -> Result<String, String> {
    let bytes = serde_json::to_vec(rowsets).expect("rowsets serialize");
    let typed: Vec<RowSet> = serde_json::from_value(rowsets.clone()).expect("rowsets parse");

    let mut out = Vec::new();
    let step_1 = rowset_writer::write(&mut out, &typed, root)
        .map(|_| String::from_utf8(out).expect("UTF-8"))
        .map_err(|error| error.to_string());

    let raw = RawResponse::decode(bytes.clone()).unwrap_or_else(|_| {
        RawResponse::from_rowsets(serde_json::from_slice(&bytes).expect("rowsets parse"))
    });
    let mut out = Vec::new();
    let step_2 = rowset_writer::write_response_to(&mut out, &raw, root)
        .map(|_| String::from_utf8(out).expect("UTF-8"))
        .map_err(|error| error.to_string());
    assert_eq!(step_1, step_2, "step 1 and step 2 disagree");
    step_1
}

fn aggregates(names: &[&str]) -> AggregateShape {
    AggregateShape::object(
        names
            .iter()
            .map(|name| ((*name).to_owned(), AggregateField::Value((*name).into())))
            .collect(),
    )
}

fn groups(dimensions: &[&str], aggregate_names: &[&str]) -> RootShape {
    RootShape::Groups(GroupsShape::new(
        "group_key",
        dimensions.iter().map(|name| (*name).to_owned()).collect(),
        "aggregates",
        aggregates(aggregate_names),
    ))
}

#[test]
fn each_group_names_its_dimensions_and_aggregates() {
    let rowsets = json!([{
        "groups": [
            { "dimensions": [1, "Drama"], "aggregates": { "count": 3, "_max_id": 9 } },
            { "dimensions": [2, null], "aggregates": { "_max_id": 4, "count": 1 } }
        ]
    }]);
    let out = write(
        &rowsets,
        &groups(&["movie_id", "genre"], &["count", "_max_id"]),
    )
    .expect("writes");
    assert_eq!(
        out,
        r#"[{"group_key":{"movie_id":1,"genre":"Drama"},"aggregates":{"count":3,"_max_id":9}},{"group_key":{"movie_id":2,"genre":null},"aggregates":{"count":1,"_max_id":4}}]"#
    );
    let parsed: Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed[1]["aggregates"]["_max_id"], 4);
}

#[test]
fn no_dimensions_is_an_empty_group_key_and_no_groups_an_empty_array() {
    let one = json!([{ "groups": [{ "dimensions": [], "aggregates": { "count": 7 } }] }]);
    assert_eq!(
        write(&one, &groups(&[], &["count"])).expect("writes"),
        r#"[{"group_key":{},"aggregates":{"count":7}}]"#
    );
    let none = json!([{ "groups": [] }]);
    assert_eq!(
        write(&none, &groups(&["movie_id"], &["count"])).expect("writes"),
        "[]"
    );
}

#[test]
fn keys_are_escaped_once_when_the_shape_is_built() {
    let rowsets = json!([{
        "groups": [{ "dimensions": ["a\"b"], "aggregates": { "n\"x": 1 } }]
    }]);
    let root = RootShape::Groups(GroupsShape::new(
        "group \"key\"",
        vec!["dim\\1".to_owned()],
        "agg\nregates",
        aggregates(&["n\"x"]),
    ));
    let out = write(&rowsets, &root).expect("writes");
    let parsed: Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(
        parsed,
        json!([{ "group \"key\"": { "dim\\1": "a\"b" }, "agg\nregates": { "n\"x": 1 } }])
    );
}

#[test]
fn a_constant_and_a_nested_object_of_aggregates() {
    let rowsets = json!([{
        "groups": [{ "dimensions": [1], "aggregates": { "max": 5, "min": 2 } }]
    }]);
    let root = RootShape::Groups(GroupsShape::new(
        "group_key",
        vec!["id".to_owned()],
        "aggregates",
        AggregateShape::object(vec![
            ("__typename".into(), AggregateField::Constant("Agg".into())),
            (
                "id".into(),
                AggregateField::Object(aggregates(&["max", "min"])),
            ),
        ]),
    ));
    assert_eq!(
        write(&rowsets, &root).expect("writes"),
        r#"[{"group_key":{"id":1},"aggregates":{"__typename":"Agg","id":{"max":5,"min":2}}}]"#
    );
}

#[test]
fn a_bad_response_is_an_error() {
    let root = groups(&["movie_id", "genre"], &["count"]);
    // No groups at all: the connector answered a different query.
    assert_eq!(
        write(&json!([{ "aggregates": { "count": 1 } }]), &root),
        Err("Unable to parse response from NDC, RowSet groups property was null when it was expected to be an array".to_owned())
    );
    // A group with fewer dimension values than the query has dimensions.
    assert_eq!(
        write(
            &json!([{ "groups": [{ "dimensions": [1], "aggregates": { "count": 1 } }] }]),
            &root
        ),
        Err("missing dimension: genre".to_owned())
    );
    // A group without an aggregate the query asked for.
    assert_eq!(
        write(
            &json!([{ "groups": [{ "dimensions": [1, 2], "aggregates": {} }] }]),
            &root
        ),
        Err("missing aggregate field: count".to_owned())
    );
    // No rowset.
    assert_eq!(write(&json!([]), &root), Err("missing rowset".to_owned()));
}

#[test]
fn the_shape_reports_what_it_was_built_with() {
    let shape = GroupsShape::new(
        "group_key",
        vec!["a".to_owned(), "b".to_owned()],
        "aggregates",
        aggregates(&["count"]),
    );
    assert_eq!(shape.dimensions(), ["a", "b"]);
    assert_eq!(
        shape
            .aggregates()
            .fields()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        ["count"]
    );
}
