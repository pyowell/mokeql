//! The writer against recorded and hand-written `RowSet`s, through hand-built
//! shapes. Every case also runs through the `value_tree` variant (today's
//! `process_response`, ported onto shapes) and must give the same bytes, the
//! same forwarded headers, or the same error text.
//!
//! Step 2's raw-row path (`write_response`) runs on every case too, twice: on
//! the case's bytes decoded raw (typed when the raw decode refuses them, as
//! `execute` does), and on its rows as parsed leaves
//! (`RawResponse::from_rowsets`, how a plugin's rows arrive). Both must agree
//! with step 1.

#[path = "../benches/support/mod.rs"]
mod support;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http::{HeaderMap, HeaderName};
use ndc_models::RowSet;
use rowset_writer::{
    AggregateField, AggregateShape, Cardinality, CommandShape, FieldSource, GlobalIdColumn,
    OutputShape, RawResponse, ResponseConfig, RootShape,
};
use serde_json::{Value, json};
use support::inputs::{self, column};

/// Writes `rowsets` through `root` with the writer and with `value_tree`,
/// requires the two to agree, and returns the writer's result.
fn write(rowsets: &Value, root: &RootShape) -> Result<(String, Option<HeaderMap>), String> {
    let rowsets: Vec<RowSet> = serde_json::from_value(rowsets.clone()).expect("rowsets parse");
    write_rowsets(&rowsets, root)
}

fn write_rowsets(
    rowsets: &[RowSet],
    root: &RootShape,
) -> Result<(String, Option<HeaderMap>), String> {
    let bytes = serde_json::to_vec(rowsets).expect("rowsets serialize");
    write_bytes(&bytes, rowsets, root)
}

/// `rowsets` (`bytes`, decoded typed) through every path.
fn write_bytes(
    bytes: &[u8],
    rowsets: &[RowSet],
    root: &RootShape,
) -> Result<(String, Option<HeaderMap>), String> {
    let mut out = b"prefix:".to_vec();
    let written = rowset_writer::write(&mut out, rowsets, root);
    let today = support::value_tree::write(rowsets.to_vec(), root);
    let ours = written.map_err(|error| error.to_string()).map(|written| {
        assert!(out.starts_with(b"prefix:"), "the writer appends to `out`");
        (
            String::from_utf8(out[7..].to_vec()).expect("UTF-8"),
            written.response_headers,
        )
    });
    let today = today.map(|(bytes, headers)| (String::from_utf8(bytes).expect("UTF-8"), headers));
    assert_eq!(ours, today, "the writer and today's path disagree");
    let raw = RawResponse::decode(Bytes::copy_from_slice(bytes))
        .unwrap_or_else(|_| RawResponse::from_rowsets(rowsets.to_vec()));
    let parsed = RawResponse::from_rowsets(rowsets.to_vec());
    for (path, response) in [("raw", raw), ("parsed", parsed)] {
        let mut out = b"prefix:".to_vec();
        let step2 = rowset_writer::write_response_to(&mut out, &response, root)
            .map_err(|error| error.to_string())
            .map(|written| {
                (
                    String::from_utf8(out[7..].to_vec()).expect("UTF-8"),
                    written.response_headers,
                )
            });
        assert_eq!(step2, ours, "the {path} leaves and step 1 disagree");
    }
    ours
}

fn ok(rowsets: &Value, root: &RootShape) -> String {
    write(rowsets, root).expect("the write succeeds").0
}

fn err(rowsets: &Value, root: &RootShape) -> String {
    write(rowsets, root).expect_err("the write fails")
}

fn rows(shape: OutputShape) -> RootShape {
    RootShape::Rows {
        shape,
        cardinality: Cardinality::Many,
    }
}

fn recorded(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("recorded JSON")
}

// Recorded from ndc-postgres.

#[test]
fn every_bench_input_writes_as_today() {
    for input in inputs::inputs() {
        let rowsets: Vec<RowSet> = serde_json::from_slice(input.bytes).expect("input parses");
        let (out, _) = write_bytes(input.bytes, &rowsets, &(input.root)()).expect("input writes");
        assert!(out.starts_with("[{"), "{}: {}", input.name, &out[..40]);
    }
}

#[test]
fn reference_query_albums_with_their_artist() {
    let out = ok(
        &recorded(inputs::REFERENCE_50),
        &inputs::reference_50_root(),
    );
    assert!(out.starts_with(
        r#"[{"AlbumId":1,"Title":"For Those About To Rock We Salute You","Artist":{"ArtistId":1,"Name":"AC/DC"}},{"AlbumId":2,"#
    ));
    let rows: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(rows.len(), 50);
}

#[test]
fn track_rows_keep_numbers_and_nulls() {
    let out = ok(&recorded(inputs::TRACK_1000), &inputs::track_root());
    assert!(out.contains(
        r#"{"TrackId":2,"Name":"Balls to the Wall","AlbumId":2,"MediaTypeId":2,"GenreId":1,"Composer":null,"Milliseconds":342562,"Bytes":5510424,"UnitPrice":0.99}"#
    ));
}

#[test]
fn keys_come_in_the_shape_order_not_the_connector_order() {
    let root = rows(OutputShape::object(vec![
        column("UnitPrice"),
        column("TrackId"),
    ]));
    let out = ok(&recorded(inputs::TRACK_1000), &root);
    assert!(out.starts_with(r#"[{"UnitPrice":0.99,"TrackId":1},{"UnitPrice":0.99,"TrackId":2}"#));
}

#[test]
fn two_levels_of_array_relationships() {
    let tracks = OutputShape::object(vec![column("TrackId"), column("Name")]);
    let albums = OutputShape::object(vec![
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
    let root = rows(OutputShape::object(vec![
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
    ]));
    let out = ok(
        &recorded(include_bytes!(
            "../fixtures/recorded/artists_albums_tracks.json"
        )),
        &root,
    );
    assert!(out.starts_with(
        r#"[{"ArtistId":1,"Name":"AC/DC","Albums":[{"AlbumId":1,"Title":"For Those About To Rock We Salute You","Tracks":[{"TrackId":1,"Name":"For Those About To Rock (We Salute You)"},"#
    ));
    let artists: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(artists.len(), 10);
}

#[test]
fn nested_objects_and_arrays_through_their_shapes() {
    let country = OutputShape::object(vec![
        ("__typename".into(), FieldSource::Constant("country".into())),
        column("name"),
    ]);
    let location = OutputShape::object(vec![
        column("city"),
        (
            "country".into(),
            FieldSource::Nested {
                column: "country".into(),
                shape: country,
                cardinality: Cardinality::One,
            },
        ),
    ]);
    let staff = OutputShape::object(vec![column("last_name"), column("first_name")]);
    let root = rows(OutputShape::object(vec![
        column("id"),
        (
            "location".into(),
            FieldSource::Nested {
                column: "location".into(),
                shape: location,
                cardinality: Cardinality::One,
            },
        ),
        (
            "staff".into(),
            FieldSource::Nested {
                column: "staff".into(),
                shape: staff,
                cardinality: Cardinality::Many,
            },
        ),
        // No selection: copied as the connector wrote it.
        (
            "departments".into(),
            FieldSource::Nested {
                column: "departments".into(),
                shape: OutputShape::object(vec![]),
                cardinality: Cardinality::Many,
            },
        ),
    ]));
    let out = ok(
        &recorded(include_bytes!(
            "../fixtures/recorded/institutions_nested.json"
        )),
        &root,
    );
    assert!(out.starts_with(
        r#"[{"id":1,"location":{"city":"London","country":{"__typename":"country","name":"UK"}},"staff":[{"last_name":"Landin","first_name":"Peter"}],"departments":["Humanities and Social Sciences","#
    ));
    // A null nested array stays null.
    assert!(out.ends_with(r#""staff":null,"departments":["nothing",null]}]"#));
}

#[test]
fn aggregates_root_regrouped_into_the_selection() {
    let root = RootShape::Aggregates(AggregateShape::object(vec![
        (
            "__typename".into(),
            AggregateField::Constant("TrackAggExp".into()),
        ),
        ("_count".into(), AggregateField::Value("_count".into())),
        (
            "Milliseconds".into(),
            AggregateField::Object(AggregateShape::object(vec![
                (
                    "max".into(),
                    AggregateField::Value("Milliseconds_max".into()),
                ),
                (
                    "avg".into(),
                    AggregateField::Value("Milliseconds_avg".into()),
                ),
            ])),
        ),
    ]));
    let out = ok(
        &recorded(include_bytes!("../fixtures/recorded/track_aggregates.json")),
        &root,
    );
    assert_eq!(
        out,
        r#"{"__typename":"TrackAggExp","_count":10,"Milliseconds":{"max":343719,"avg":240041.5}}"#
    );
}

#[test]
fn relationship_aggregates_read_where_they_are() {
    let root = rows(OutputShape::object(vec![
        column("ArtistId"),
        (
            "Albums_aggregate".into(),
            FieldSource::Aggregates {
                column: "Albums_aggregate".into(),
                shape: AggregateShape::object(vec![
                    ("_count".into(), AggregateField::Value("_count".into())),
                    (
                        "AlbumId".into(),
                        AggregateField::Object(AggregateShape::object(vec![(
                            "max".into(),
                            AggregateField::Value("AlbumId_max".into()),
                        )])),
                    ),
                ]),
            },
        ),
    ]));
    let out = ok(
        &recorded(include_bytes!(
            "../fixtures/recorded/artist_albums_aggregate.json"
        )),
        &root,
    );
    assert!(out.starts_with(
        r#"[{"ArtistId":1,"Albums_aggregate":{"_count":2,"AlbumId":{"max":4}}},{"ArtistId":2,"#
    ));
}

// Hand-written, modelled on the custom connector.

fn actor_rows() -> Value {
    json!([{"rows": [
        {"actor_id": 1, "name": "Leonardo DiCaprio", "movie_id": 1,
         "global_id_actor_id": 1, "global_id_name": "Leonardo DiCaprio",
         "movie": {"rows": [{"title": "Titanic"}]}},
        {"actor_id": 2, "name": "Kate Winslet", "movie_id": 1,
         "global_id_actor_id": 2, "global_id_name": "Kate Winslet",
         "movie": {"rows": []}}
    ]}])
}

fn decode_global_id(out: &str, index: usize) -> String {
    let rows: Vec<Value> = serde_json::from_str(out).unwrap();
    let id = rows[index]["id"].as_str().expect("a string ID");
    String::from_utf8(STANDARD.decode(id).expect("base64")).unwrap()
}

#[test]
fn typename_and_global_id() {
    let root = rows(OutputShape::object(vec![
        ("__typename".into(), FieldSource::Constant("Actor".into())),
        (
            "id".into(),
            FieldSource::GlobalId {
                typename: "Actor".into(),
                columns: vec![GlobalIdColumn {
                    id_key: "actor_id".into(),
                    column: "global_id_actor_id".into(),
                }],
            },
        ),
        column("name"),
    ]));
    let out = ok(&actor_rows(), &root);
    assert!(out.starts_with(r#"[{"__typename":"Actor","id":"eyJ2ZXJzaW9uIjoxLCJ0eXBlbmFtZSI6IkFjdG9yIiwiaWQiOnsiYWN0b3JfaWQiOjF9fQ==","name":"Leonardo DiCaprio"}"#));
    assert_eq!(
        decode_global_id(&out, 0),
        r#"{"version":1,"typename":"Actor","id":{"actor_id":1}}"#
    );
}

#[test]
fn global_id_keys_are_sorted_and_values_parsed() {
    let root = rows(OutputShape::object(vec![(
        "id".into(),
        FieldSource::GlobalId {
            typename: "Act\"or".into(),
            columns: vec![
                GlobalIdColumn {
                    id_key: "name".into(),
                    column: "global_id_name".into(),
                },
                GlobalIdColumn {
                    id_key: "actor_id".into(),
                    column: "global_id_actor_id".into(),
                },
            ],
        },
    )]));
    let out = ok(&actor_rows(), &root);
    assert_eq!(
        decode_global_id(&out, 1),
        r#"{"version":1,"typename":"Act\"or","id":{"actor_id":2,"name":"Kate Winslet"}}"#
    );
    // `12.50` and `12.5` give one ID.
    let price = |raw: &str| {
        let rowsets: Vec<RowSet> =
            serde_json::from_str(&format!(r#"[{{"rows":[{{"p":{raw}}}]}}]"#)).unwrap();
        let root = rows(OutputShape::object(vec![(
            "id".into(),
            FieldSource::GlobalId {
                typename: "T".into(),
                columns: vec![GlobalIdColumn {
                    id_key: "p".into(),
                    column: "p".into(),
                }],
            },
        )]));
        write_rowsets(&rowsets, &root).unwrap().0
    };
    assert_eq!(price("12.50"), price("12.5"));
}

#[test]
fn global_id_column_missing() {
    let root = rows(OutputShape::object(vec![(
        "id".into(),
        FieldSource::GlobalId {
            typename: "Actor".into(),
            columns: vec![GlobalIdColumn {
                id_key: "actor_id".into(),
                column: "global_id_nope".into(),
            }],
        },
    )]));
    assert_eq!(err(&actor_rows(), &root), "missing field: global_id_nope");
}

#[test]
fn object_relationship_first_row_or_null() {
    let root = rows(OutputShape::object(vec![
        column("actor_id"),
        (
            "movie".into(),
            FieldSource::Relationship {
                column: "movie".into(),
                shape: OutputShape::object(vec![column("title")]),
                cardinality: Cardinality::One,
            },
        ),
    ]));
    assert_eq!(
        ok(&actor_rows(), &root),
        r#"[{"actor_id":1,"movie":{"title":"Titanic"}},{"actor_id":2,"movie":null}]"#
    );
    // No `rows` at all is null too, as today.
    let rowsets = json!([{"rows": [{"actor_id": 1, "movie": {"aggregates": {}}}]}]);
    assert_eq!(ok(&rowsets, &root), r#"[{"actor_id":1,"movie":null}]"#);
    let rowsets = json!([{"rows": [{"actor_id": 1, "movie": 7}]}]);
    assert_eq!(ok(&rowsets, &root), r#"[{"actor_id":1,"movie":null}]"#);
}

#[test]
fn relationship_row_that_is_not_an_object() {
    let root = rows(OutputShape::object(vec![(
        "movie".into(),
        FieldSource::Relationship {
            column: "movie".into(),
            shape: OutputShape::object(vec![
                ("__typename".into(), FieldSource::Constant("Movie".into())),
                column("title"),
            ]),
            cardinality: Cardinality::Many,
        },
    )]));
    let rowsets = json!([{"rows": [{"movie": {"rows": [7]}}]}]);
    assert_eq!(err(&rowsets, &root), "missing field: title");
}

#[test]
fn root_object_first_row_or_null() {
    let one = |shape| RootShape::Rows {
        shape,
        cardinality: Cardinality::One,
    };
    let root = one(OutputShape::object(vec![column("name")]));
    assert_eq!(ok(&actor_rows(), &root), r#"{"name":"Leonardo DiCaprio"}"#);
    assert_eq!(ok(&json!([{"rows": []}]), &root), "null");
    assert_eq!(ok(&json!([{}]), &root), "null");
    assert_eq!(
        ok(
            &json!([{}]),
            &rows(OutputShape::object(vec![column("name")]))
        ),
        "null"
    );
}

#[test]
fn an_empty_shape_is_an_empty_object() {
    assert_eq!(
        ok(&actor_rows(), &rows(OutputShape::object(vec![]))),
        "[{},{}]"
    );
}

#[test]
fn missing_rowset_and_missing_field() {
    let root = rows(OutputShape::object(vec![column("nope")]));
    assert_eq!(err(&json!([]), &root), "missing rowset");
    assert_eq!(err(&actor_rows(), &root), "missing field: nope");
}

#[test]
fn a_column_read_twice_is_missing_the_second_time() {
    // Today's code takes each column out of its row as it reads it.
    let root = rows(OutputShape::object(vec![
        column("name"),
        ("again".into(), FieldSource::Column("name".into())),
    ]));
    assert_eq!(err(&actor_rows(), &root), "missing field: name");
    let aggregates = RootShape::Aggregates(AggregateShape::object(vec![
        ("a".into(), AggregateField::Value("_count".into())),
        (
            "b".into(),
            AggregateField::Object(AggregateShape::object(vec![(
                "c".into(),
                AggregateField::Value("_count".into()),
            )])),
        ),
    ]));
    assert_eq!(
        err(&json!([{"aggregates": {"_count": 1}}]), &aggregates),
        "missing aggregate field: _count"
    );
}

#[test]
fn nested_values_that_are_not_rows() {
    let nested = |cardinality| {
        rows(OutputShape::object(vec![(
            "n".into(),
            FieldSource::Nested {
                column: "n".into(),
                shape: OutputShape::object(vec![column("x")]),
                cardinality,
            },
        )]))
    };
    let many = nested(Cardinality::Many);
    let one = nested(Cardinality::One);
    // Every element is checked before any is read, as today's parse does.
    let bad_late = json!([{"rows": [{"n": [{"y": 1}, 2]}]}]);
    assert_eq!(
        err(&bad_late, &many),
        "invalid type: integer `2`, expected a map"
    );
    assert_eq!(
        err(&json!([{"rows": [{"n": "s"}]}]), &many),
        r#"invalid type: string "s", expected a sequence"#
    );
    assert_eq!(
        err(&json!([{"rows": [{"n": [1]}]}]), &one),
        "invalid type: sequence, expected a map"
    );
    assert_eq!(
        err(&json!([{"rows": [{"n": [{"y": 1}]}]}]), &many),
        "missing field: x"
    );
    assert_eq!(
        ok(&json!([{"rows": [{"n": null}]}]), &one),
        r#"[{"n":null}]"#
    );
}

#[test]
fn relationship_aggregates_errors() {
    let root = rows(OutputShape::object(vec![(
        "agg".into(),
        FieldSource::Aggregates {
            column: "agg".into(),
            shape: AggregateShape::object(vec![(
                "count".into(),
                AggregateField::Value("count".into()),
            )]),
        },
    )]));
    assert_eq!(
        err(&json!([{"rows": [{"agg": {"rows": null}}]}]), &root),
        "Unable to parse response from NDC, RowSet aggregates property was null when it was expected to be an object"
    );
    assert_eq!(
        err(&json!([{"rows": [{"agg": {"aggregates": 3}}]}]), &root),
        "Unable to parse RowSet: invalid type: integer `3`, expected a map"
    );
    assert_eq!(
        err(
            &json!([{"rows": [{"agg": {"aggregates": {}, "rows": [1]}}]}]),
            &root
        ),
        "Unable to parse RowSet: invalid type: integer `1`, expected a map"
    );
    assert_eq!(
        err(&json!([{"rows": [{"agg": {"aggregates": {}}}]}]), &root),
        "missing aggregate field: count"
    );
    // A `RowSet` with groups, or written as an array, is parsed as today.
    assert_eq!(
        ok(
            &json!([{"rows": [{"agg": {"aggregates": {"count": 4}, "groups": []}}]}]),
            &root
        ),
        r#"[{"agg":{"count":4}}]"#
    );
    assert_eq!(
        ok(
            &json!([{"rows": [{"agg": [{"count": 5}, null, null]}]}]),
            &root
        ),
        r#"[{"agg":{"count":5}}]"#
    );
}

// Commands.

fn command(shape: OutputShape, cardinality: Cardinality, nullable: bool) -> CommandShape {
    CommandShape {
        name: "get_actor (in subgraph default)".into(),
        shape,
        cardinality,
        nullable,
    }
}

fn command_root(command: CommandShape) -> RootShape {
    RootShape::Command {
        command,
        response_config: None,
    }
}

fn value_rows(value: &Value) -> Value {
    json!([{"rows": [{"__value": value}]}])
}

#[test]
fn command_values() {
    let actor = || OutputShape::object(vec![column("name")]);
    let object = command_root(command(actor(), Cardinality::One, true));
    let array = command_root(command(actor(), Cardinality::Many, false));
    let scalar = command_root(command(
        OutputShape::object(vec![]),
        Cardinality::One,
        false,
    ));

    let one = value_rows(&json!({"actor_id": 1, "name": "Kate"}));
    assert_eq!(ok(&one, &object), r#"{"name":"Kate"}"#);
    let many = value_rows(&json!([{"name": "A"}, {"name": "B"}]));
    assert_eq!(ok(&many, &array), r#"[{"name":"A"},{"name":"B"}]"#);
    assert_eq!(ok(&value_rows(&json!(42)), &scalar), "42");
    assert_eq!(
        ok(&value_rows(&json!({"b": 1, "a": 2})), &scalar),
        r#"{"b":1,"a":2}"#
    );
    assert_eq!(ok(&value_rows(&Value::Null), &object), "null");
    assert_eq!(ok(&json!([{"rows": []}]), &object), "null");

    assert_eq!(
        err(&value_rows(&Value::Null), &array),
        "Unable to parse response from NDC, null value expected"
    );
    assert_eq!(
        err(&one, &array),
        "Unable to parse response from NDC, object value expected"
    );
    assert_eq!(
        err(&many, &object),
        "Unable to parse response from NDC, object value expected"
    );
    assert_eq!(
        err(&value_rows(&json!("s")), &object),
        "Unable to parse response from NDC, either null, object or array value expected"
    );
    assert_eq!(
        err(&value_rows(&json!([{"name": "A"}, 1])), &array),
        "invalid type: integer `1`, expected a map"
    );
    assert_eq!(
        err(&json!([{}]), &object),
        "Expected one row in the response for command, but no rows present: get_actor (in subgraph default)"
    );
    assert_eq!(
        err(
            &json!([{"rows": [{"__value": 1}, {"__value": 2}]}]),
            &object
        ),
        "Expected only one row in the response for command: get_actor (in subgraph default)"
    );
    assert_eq!(
        err(&json!([{"rows": [{"x": 1}]}]), &object),
        "missing field: __value"
    );
}

fn headers_config() -> ResponseConfig {
    ResponseConfig {
        headers_field: "headers".into(),
        result_field: "response".into(),
        forward_headers: vec![
            HeaderName::from_static("x-session"),
            HeaderName::from_static("x-absent"),
        ],
    }
}

#[test]
fn command_forwards_its_configured_headers() {
    let root = RootShape::Command {
        command: command(
            OutputShape::object(vec![column("name")]),
            Cardinality::One,
            true,
        ),
        response_config: Some(headers_config()),
    };
    let value = value_rows(&json!({
        "headers": {"X-Session": "abc", "x-other": "dropped"},
        "response": {"name": "Kate"}
    }));
    let (out, headers) = write(&value, &root).unwrap();
    assert_eq!(out, r#"{"name":"Kate"}"#);
    let headers = headers.expect("headers forwarded");
    assert_eq!(headers.len(), 1);
    assert_eq!(headers["x-session"], "abc");

    // Neither field there: the value as it is, no headers.
    let (out, headers) = write(&value_rows(&json!({"name": "K"})), &root).unwrap();
    assert_eq!((out.as_str(), headers), (r#"{"name":"K"}"#, None));

    assert_eq!(
        err(&value_rows(&json!({"response": {"name": "K"}})), &root),
        "Unable to find configured response headers field in NDC response"
    );
    assert_eq!(
        err(&value_rows(&json!({"headers": {}})), &root),
        "Unable to find configured result field in NDC response"
    );
    assert_eq!(
        err(
            &value_rows(&json!({"headers": {"a": 1}, "response": null})),
            &root
        ),
        "Unable to deserialize JSON into header map. Error: invalid type: integer `1`, expected a string"
    );
    assert_eq!(
        err(
            &value_rows(&json!({"headers": {"bad name": "v"}, "response": null})),
            &root
        ),
        "Unable to deserialize JSON into header map. Error: invalid HTTP header name"
    );
}

#[test]
fn relationship_to_a_command() {
    let shape = OutputShape::object(vec![
        column("actor_id"),
        (
            "favourite".into(),
            FieldSource::Command {
                column: "favourite".into(),
                command: command(
                    OutputShape::object(vec![column("title")]),
                    Cardinality::One,
                    true,
                ),
            },
        ),
    ]);
    let rowsets = json!([{"rows": [
        {"actor_id": 1, "favourite": {"rows": [{"__value": {"title": "Titanic", "id": 1}}]}},
        {"actor_id": 2, "favourite": {"rows": []}}
    ]}]);
    assert_eq!(
        ok(&rowsets, &rows(shape.clone())),
        r#"[{"actor_id":1,"favourite":{"title":"Titanic"}},{"actor_id":2,"favourite":null}]"#
    );
    // Below a command root with a response config, the config applies, and
    // the headers it takes out are dropped, as today.
    let root = RootShape::Command {
        command: command(
            OutputShape::object(vec![(
                "favourite".into(),
                FieldSource::Command {
                    column: "favourite".into(),
                    command: command(
                        OutputShape::object(vec![column("title")]),
                        Cardinality::One,
                        true,
                    ),
                },
            )]),
            Cardinality::One,
            true,
        ),
        response_config: Some(headers_config()),
    };
    let value = value_rows(&json!({"favourite": {"rows": [{"__value": {
        "headers": {"x-session": "inner"}, "response": {"title": "Up"}
    }}]}}));
    assert_eq!(
        write(&value, &root).unwrap(),
        (r#"{"favourite":{"title":"Up"}}"#.to_owned(), None)
    );
    assert_eq!(
        err(
            &json!([{"rows": [{"actor_id": 1, "favourite": "x"}]}]),
            &rows(shape)
        ),
        r#"Unable to parse RowSet: invalid type: string "x", expected struct RowSet"#
    );
}
