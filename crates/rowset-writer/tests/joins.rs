//! Remote joins through the side table (ADR 0014 step 2, ticket #89): the
//! right-hand rows stay in their own response, recorded in the left-hand
//! response's `Joins`, and the writer reads them where the shape reaches the
//! relationship. Each case is written both ways and compared byte for byte
//! with today's path, the join of #88: the right-hand response parsed into
//! `RowSet`s and each left-hand row given its `RowSet` as a value.

use std::collections::HashMap;

use bytes::Bytes;
use indexmap::IndexMap;
use ndc_models::{FieldName, RowFieldValue, RowSet};
use rowset_writer::{
    Cardinality, CommandShape, FieldSource, Leaf, OutputShape, RawResponse, RemoteRows, RootShape,
    Through, WriteError,
};
use serde_json::{Value, json};

fn decode(body: &Value) -> RawResponse {
    RawResponse::decode(Bytes::from(serde_json::to_vec(body).unwrap())).expect("decodes raw")
}

/// One remote join: the left-hand rows' `key_columns`, the keys it was
/// fetched for, and the right-hand response, one `RowSet` per key.
#[derive(Clone)]
struct Join {
    path: Vec<(&'static str, Through)>,
    column: &'static str,
    key_columns: Vec<&'static str>,
    keys: Vec<Vec<Value>>,
    rhs: RawResponse,
}

impl Join {
    fn new(column: &'static str, key_column: &'static str, keys: &[Value], rhs: &Value) -> Self {
        Join {
            path: Vec::new(),
            column,
            key_columns: vec![key_column],
            keys: keys.iter().map(|key| vec![key.clone()]).collect(),
            rhs: decode(rhs),
        }
    }

    fn below(mut self, path: &[(&'static str, Through)]) -> Self {
        self.path = path.to_vec();
        self
    }
}

/// The side table: each join's right-hand rows recorded in `lhs`.
fn side_table(lhs: &mut RawResponse, joins: Vec<Join>) {
    for join in joins {
        let rows = RemoteRows::new(
            join.key_columns.iter().map(|&c| c.to_owned()).collect(),
            join.keys,
            join.rhs,
        );
        lhs.joins_mut().insert(&join.path, join.column, rows);
    }
}

/// Today's path (#88): the right-hand rows parsed, and each left-hand row
/// given its `RowSet` as a value (null for a key with none), below a local
/// relationship or a nested object as upstream did, by parsing the column and
/// writing it back.
fn todays_join(lhs: &mut RawResponse, joins: Vec<Join>) {
    for join in joins {
        let by_key: HashMap<Vec<Value>, RowSet> = join
            .keys
            .iter()
            .cloned()
            .zip(join.rhs.into_rowsets().unwrap())
            .collect();
        let value_for = |key: Vec<Value>| serde_json::to_value(by_key.get(&key)).unwrap();
        let typed_key = |row: &IndexMap<FieldName, RowFieldValue>| -> Vec<Value> {
            join.key_columns
                .iter()
                .map(|&c| row.get(c).map_or(Value::Null, |v| v.0.clone()))
                .collect()
        };
        let (body, rowsets) = lhs.parts_mut();
        for row in rowsets
            .iter_mut()
            .flat_map(|rowset| rowset.rows.iter_mut().flatten())
        {
            match join.path.as_slice() {
                [] => {
                    let key = join
                        .key_columns
                        .iter()
                        .map(|&c| {
                            row.get(body, c)
                                .map_or(Value::Null, |c| c.to_value().unwrap())
                        })
                        .collect();
                    row.insert(body, join.column, value_for(key));
                }
                [(column, through)] => {
                    let leaf = row.get_mut(body, column).unwrap();
                    let value = leaf.cell(body).to_value().unwrap();
                    let value = match through {
                        Through::Relationship => {
                            let mut rowset: RowSet = serde_json::from_value(value).unwrap();
                            for inner in rowset.rows.as_mut().unwrap() {
                                let key = typed_key(inner);
                                inner.insert(join.column.into(), RowFieldValue(value_for(key)));
                            }
                            serde_json::to_value(rowset).unwrap()
                        }
                        Through::Nested => {
                            let mut inner: IndexMap<FieldName, RowFieldValue> =
                                serde_json::from_value(value).unwrap();
                            let key = typed_key(&inner);
                            inner.insert(join.column.into(), RowFieldValue(value_for(key)));
                            serde_json::to_value(inner).unwrap()
                        }
                    };
                    *leaf = Leaf::Value(Box::new(value));
                }
                _ => unimplemented!("one level of path is enough here"),
            }
        }
    }
}

fn write(response: &RawResponse, shape: &OutputShape) -> Result<String, WriteError> {
    let root = RootShape::Rows {
        shape: shape.clone(),
        cardinality: Cardinality::Many,
    };
    rowset_writer::write_response(response, &root).map(|(raw, _)| raw.get().to_owned())
}

/// Writes `lhs` with `joins` through the side table and through today's
/// path; they must give the same bytes, and the side table's typed form
/// (`into_rowsets`, for JSON:API) must be today's rows. Returns the bytes.
fn both_ways(lhs: &Value, joins: &[Join], shape: &OutputShape) -> String {
    let mut side = decode(lhs);
    side_table(&mut side, joins.to_vec());
    let mut today = decode(lhs);
    todays_join(&mut today, joins.to_vec());

    let written = write(&side, shape).expect("writes through the side table");
    assert_eq!(written, write(&today, shape).expect("writes today's way"));
    assert_eq!(
        side.clone().into_rowsets().unwrap(),
        today.into_rowsets().unwrap(),
        "the side table's typed rows are today's"
    );
    // And step 1's writer on those typed rows gives the same bytes again.
    let mut typed = Vec::new();
    rowset_writer::write(
        &mut typed,
        &side.into_rowsets().unwrap(),
        &RootShape::Rows {
            shape: shape.clone(),
            cardinality: Cardinality::Many,
        },
    )
    .unwrap();
    assert_eq!(written.as_bytes(), typed);
    written
}

fn columns(names: &[&str]) -> Vec<(String, FieldSource)> {
    names
        .iter()
        .map(|name| ((*name).into(), FieldSource::Column((*name).into())))
        .collect()
}

fn object(names: &[&str], more: Vec<(String, FieldSource)>) -> OutputShape {
    let mut fields = columns(names);
    fields.extend(more);
    OutputShape::object(fields)
}

fn relationship(
    column: &str,
    shape: OutputShape,
    cardinality: Cardinality,
) -> (String, FieldSource) {
    (
        column.into(),
        FieldSource::Relationship {
            column: column.into(),
            shape,
            cardinality,
        },
    )
}

/// The remote-join workload's tracks (#80): `AlbumId` and `GenreId` join to
/// another connector. Track 4 has no `AlbumId`, so its key is null.
fn tracks() -> Value {
    json!([{"rows": [
        {"TrackId": 1, "Name": "For Those About To Rock", "AlbumId": 1, "GenreId": 1, "MediaTypeId": 1},
        {"TrackId": 2, "Name": "Balls to the Wall", "AlbumId": 2, "GenreId": 1, "MediaTypeId": 2},
        {"TrackId": 3, "Name": "Fast As a Shark", "AlbumId": 3, "GenreId": 1, "MediaTypeId": 2},
        {"TrackId": 4, "Name": "No album", "GenreId": 2, "MediaTypeId": 1}
    ]}])
}

/// Albums for album keys 1 to 3, each joined on to its artist (the nested
/// join), and nothing for the null key.
fn albums_with_artists() -> Join {
    let albums = json!([
        {"rows": [{"AlbumId": 1, "Title": "For Those About To Rock We Salute You", "ArtistId": 1}]},
        {"rows": [{"AlbumId": 2, "Title": "Balls to the Wall", "ArtistId": 2}]},
        {"rows": [{"AlbumId": 3, "Title": "Restless and Wild", "ArtistId": 2}]},
        {"rows": []}
    ]);
    let artists = Join::new(
        "Artist",
        "ArtistId",
        &[json!(1), json!(2)],
        &json!([
            {"rows": [{"ArtistId": 1, "Name": "AC/DC"}]},
            {"rows": [{"ArtistId": 2, "Name": "Accept"}]}
        ]),
    );
    let mut join = Join::new(
        "Album",
        "AlbumId",
        &[json!(1), json!(2), json!(3), Value::Null],
        &albums,
    );
    // The nested join is done on the right-hand rows first, as `execute`
    // does: in the side table of the right-hand response, or today written
    // into its rows.
    let mut side = join.rhs.clone();
    side_table(&mut side, vec![artists.clone()]);
    let mut today = join.rhs.clone();
    todays_join(&mut today, vec![artists]);
    assert_eq!(
        side.clone().into_rowsets().unwrap(),
        today.into_rowsets().unwrap()
    );
    join.rhs = side;
    join
}

fn genres() -> Join {
    Join::new(
        "Genre",
        "GenreId",
        &[json!(2), json!(1)],
        &json!([
            {"rows": [{"GenreId": 2, "Name": "Jazz"}]},
            {"rows": [{"GenreId": 1, "Name": "Rock"}]}
        ]),
    )
}

fn media_types() -> Join {
    Join::new(
        "MediaType",
        "MediaTypeId",
        &[json!(1), json!(2)],
        &json!([
            {"rows": [{"MediaTypeId": 1, "Name": "MPEG audio file"}]},
            {"rows": [{"MediaTypeId": 2, "Name": "Protected AAC audio file"}]}
        ]),
    )
}

fn name_shape(id: &str) -> OutputShape {
    object(&[id, "Name"], Vec::new())
}

#[test]
fn a_nested_remote_join_writes_as_today() {
    // `nested`: Track to Album on one connector, then Album to Artist back on
    // the other.
    let artist = relationship("Artist", name_shape("ArtistId"), Cardinality::One);
    let album = relationship(
        "Album",
        object(&["AlbumId", "Title"], vec![artist]),
        Cardinality::One,
    );
    let shape = object(&["TrackId", "Name"], vec![album]);
    let written = both_ways(&tracks(), &[albums_with_artists()], &shape);
    assert_eq!(
        serde_json::from_str::<Value>(&written).unwrap(),
        json!([
            {"TrackId": 1, "Name": "For Those About To Rock", "Album": {"AlbumId": 1, "Title": "For Those About To Rock We Salute You", "Artist": {"ArtistId": 1, "Name": "AC/DC"}}},
            {"TrackId": 2, "Name": "Balls to the Wall", "Album": {"AlbumId": 2, "Title": "Balls to the Wall", "Artist": {"ArtistId": 2, "Name": "Accept"}}},
            {"TrackId": 3, "Name": "Fast As a Shark", "Album": {"AlbumId": 3, "Title": "Restless and Wild", "Artist": {"ArtistId": 2, "Name": "Accept"}}},
            {"TrackId": 4, "Name": "No album", "Album": null}
        ])
    );
}

#[test]
fn sibling_remote_joins_write_as_today() {
    // `two_siblings` and `three_siblings`, and the siblings with the nested
    // join under one of them.
    let album = || {
        relationship(
            "Album",
            object(&["AlbumId", "Title"], Vec::new()),
            Cardinality::One,
        )
    };
    let genre = || relationship("Genre", name_shape("GenreId"), Cardinality::One);
    let media = || relationship("MediaType", name_shape("MediaTypeId"), Cardinality::One);

    let two = object(&["TrackId", "Name"], vec![album(), genre()]);
    both_ways(&tracks(), &[albums_with_artists(), genres()], &two);

    let three = object(&["TrackId", "Name"], vec![album(), genre(), media()]);
    let written = both_ways(
        &tracks(),
        &[albums_with_artists(), genres(), media_types()],
        &three,
    );
    let rows: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(rows[3]["Genre"], json!({"GenreId": 2, "Name": "Jazz"}));
    assert_eq!(rows[1]["MediaType"]["Name"], "Protected AAC audio file");

    // The shape need not ask for every joined relationship, nor in the
    // order they were joined.
    let some = object(&["Name"], vec![media(), album()]);
    both_ways(
        &tracks(),
        &[albums_with_artists(), genres(), media_types()],
        &some,
    );

    let artist = relationship("Artist", name_shape("ArtistId"), Cardinality::One);
    let nested = relationship("Album", object(&["Title"], vec![artist]), Cardinality::One);
    let mixed = object(&["TrackId"], vec![genre(), nested, media()]);
    both_ways(
        &tracks(),
        &[albums_with_artists(), genres(), media_types()],
        &mixed,
    );
}

#[test]
fn an_array_remote_relationship_writes_as_today() {
    // Many rows per key, and a key whose `RowSet` the connector did not send
    // (past its last `RowSet`): null.
    let lhs = json!([{"rows": [
        {"ArtistId": 1, "Name": "AC/DC"},
        {"ArtistId": 2, "Name": "Accept"},
        {"ArtistId": 3, "Name": "Aerosmith"}
    ]}]);
    let albums = Join::new(
        "Albums",
        "ArtistId",
        &[json!(2), json!(1), json!(3)],
        &json!([
            {"rows": [{"Title": "Balls to the Wall"}, {"Title": "Restless and Wild"}]},
            {"rows": [{"Title": "For Those About To Rock We Salute You"}, {"Title": "Let There Be Rock"}]}
        ]),
    );
    let shape = object(
        &["Name"],
        vec![relationship(
            "Albums",
            object(&["Title"], Vec::new()),
            Cardinality::Many,
        )],
    );
    let written = both_ways(&lhs, &[albums], &shape);
    assert_eq!(
        written,
        r#"[{"Name":"AC/DC","Albums":[{"Title":"For Those About To Rock We Salute You"},{"Title":"Let There Be Rock"}]},{"Name":"Accept","Albums":[{"Title":"Balls to the Wall"},{"Title":"Restless and Wild"}]},{"Name":"Aerosmith","Albums":null}]"#
    );
}

#[test]
fn a_remote_join_below_a_local_relationship_writes_as_today() {
    // Artists with their albums on the same connector, and each album's
    // tracks from another: the join's rows are those of the local
    // relationship, which the writer reads raw, with no parse and write back.
    let lhs = json!([{"rows": [
        {"Name": "AC/DC", "Albums": {"rows": [{"AlbumId": 1, "Title": "For Those About To Rock"}, {"AlbumId": 4, "Title": "Let There Be Rock"}]}},
        {"Name": "Accept", "Albums": {"rows": [{"AlbumId": 2, "Title": "Balls to the Wall"}], "aggregates": null}},
        {"Name": "Nobody", "Albums": {"rows": []}}
    ]}]);
    let tracks = Join::new(
        "Tracks",
        "AlbumId",
        &[json!(4), json!(2), json!(1)],
        &json!([
            {"rows": [{"Name": "Go Down"}]},
            {"rows": [{"Name": "Balls to the Wall"}, {"Name": "Fast As a Shark"}]},
            {"rows": [{"Name": "For Those About To Rock"}]}
        ]),
    )
    .below(&[("Albums", Through::Relationship)]);
    let shape = object(
        &["Name"],
        vec![relationship(
            "Albums",
            object(
                &["Title"],
                vec![relationship(
                    "Tracks",
                    object(&["Name"], Vec::new()),
                    Cardinality::Many,
                )],
            ),
            Cardinality::Many,
        )],
    );
    let written = both_ways(&lhs, &[tracks], &shape);
    assert_eq!(
        serde_json::from_str::<Value>(&written).unwrap()[0]["Albums"][1]["Tracks"],
        json!([{"Name": "Go Down"}])
    );
}

#[test]
fn a_remote_join_below_a_nested_object_writes_as_today() {
    // A nested object with a remote relationship in it: written as today's
    // join wrote it into the row, through step 1's code.
    let lhs = json!([{"rows": [
        {"TrackId": 1, "Info": {"AlbumId": 1, "Note": "first"}},
        {"TrackId": 2, "Info": {"AlbumId": 2, "Note": "second"}}
    ]}]);
    let albums = Join::new(
        "Album",
        "AlbumId",
        &[json!(1), json!(2)],
        &json!([
            {"rows": [{"Title": "For Those About To Rock"}]},
            {"rows": [{"Title": "Balls to the Wall"}]}
        ]),
    )
    .below(&[("Info", Through::Nested)]);
    let shape = object(
        &["TrackId"],
        vec![(
            "Info".into(),
            FieldSource::Nested {
                column: "Info".into(),
                shape: object(
                    &["Note"],
                    vec![relationship(
                        "Album",
                        object(&["Title"], Vec::new()),
                        Cardinality::One,
                    )],
                ),
                cardinality: Cardinality::One,
            },
        )],
    );
    let written = both_ways(&lhs, &[albums], &shape);
    assert_eq!(
        written,
        r#"[{"TrackId":1,"Info":{"Note":"first","Album":{"Title":"For Those About To Rock"}}},{"TrackId":2,"Info":{"Note":"second","Album":{"Title":"Balls to the Wall"}}}]"#
    );
}

#[test]
fn a_remote_relationship_to_a_command_writes_as_today() {
    // The command's value comes from the `RowSet` as today's join wrote it
    // into the row, through step 1's code.
    let lhs = json!([{"rows": [{"Id": 1}, {"Id": 2}]}]);
    let command = Join::new(
        "Greeting",
        "Id",
        &[json!(1), json!(2)],
        &json!([
            {"rows": [{"__value": {"Text": "hello"}}]},
            {"rows": [{"__value": null}]}
        ]),
    );
    let shape = object(
        &["Id"],
        vec![(
            "Greeting".into(),
            FieldSource::Command {
                column: "Greeting".into(),
                command: CommandShape {
                    name: "greet".into(),
                    shape: object(&["Text"], Vec::new()),
                    cardinality: Cardinality::One,
                    nullable: true,
                },
            },
        )],
    );
    let written = both_ways(&lhs, &[command], &shape);
    assert_eq!(
        written,
        r#"[{"Id":1,"Greeting":{"Text":"hello"}},{"Id":2,"Greeting":null}]"#
    );
}

#[test]
fn right_hand_columns_pass_through_as_the_connector_wrote_them() {
    // Today the right-hand rows were parsed into `Value`s: `1.00` became
    // `1.0`. From the side table they are raw rows like any others: the same
    // JSON, the connector's bytes.
    let lhs = json!([{"rows": [{"TrackId": 1, "AlbumId": 1}]}]);
    let body = br#"[{"rows":[{"Price":1.00,"Title":"AC\/DC"}]}]"#;
    let mut join = Join::new("Album", "AlbumId", &[json!(1)], &json!([]));
    join.rhs = RawResponse::decode(Bytes::from_static(body)).unwrap();
    let shape = object(
        &["TrackId"],
        vec![relationship(
            "Album",
            object(&["Price", "Title"], Vec::new()),
            Cardinality::One,
        )],
    );

    let mut side = decode(&lhs);
    side_table(&mut side, vec![join.clone()]);
    let mut today = decode(&lhs);
    todays_join(&mut today, vec![join]);
    let side = write(&side, &shape).unwrap();
    let today = write(&today, &shape).unwrap();
    assert_eq!(
        side,
        r#"[{"TrackId":1,"Album":{"Price":1.00,"Title":"AC\/DC"}}]"#
    );
    assert_eq!(
        today,
        r#"[{"TrackId":1,"Album":{"Price":1.0,"Title":"AC/DC"}}]"#
    );
    assert_eq!(
        serde_json::from_str::<Value>(&side).unwrap(),
        serde_json::from_str::<Value>(&today).unwrap()
    );
}

#[test]
fn a_joined_column_read_twice_is_missing_the_second_time_as_today() {
    let album = || relationship("Album", object(&["AlbumId"], Vec::new()), Cardinality::One);
    let shape = object(&["TrackId"], vec![album(), album()]);
    let joins = [albums_with_artists()];

    let mut side = decode(&tracks());
    side_table(&mut side, joins.to_vec());
    let mut today = decode(&tracks());
    todays_join(&mut today, joins.to_vec());
    let side = write(&side, &shape).unwrap_err().to_string();
    assert_eq!(side, "missing field: Album");
    assert_eq!(side, write(&today, &shape).unwrap_err().to_string());
}

#[test]
fn rows_with_no_joins_write_as_before() {
    let shape = object(&["TrackId", "AlbumId"], Vec::new());
    let response = decode(&tracks());
    assert!(response.joins().is_empty());
    assert_eq!(
        write(&response, &shape).unwrap_err().to_string(),
        "missing field: AlbumId"
    );
    let shape = object(&["TrackId", "Name"], Vec::new());
    assert!(write(&response, &shape).is_ok());
}
