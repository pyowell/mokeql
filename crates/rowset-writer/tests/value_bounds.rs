//! The one-pass decode (#152): each row value is checked once and its bytes
//! are found as it is. Every leaf must be the bytes a `&RawValue` read gives
//! (the old path), whatever surrounds it: escapes, nested values, whitespace,
//! the last column of a row, empty rows, keys with escapes (unescaped by
//! serde_json), several `RowSet`s, aggregates, relationships. What serde_json
//! refuses, the decode refuses.

use bytes::Bytes;
use indexmap::IndexMap;
use rowset_writer::raw::{self, FromText};
use rowset_writer::{Cardinality, Cell, FieldSource, OutputShape, RawResponse, RawRow, RootShape};
use serde::Deserialize;
use serde_json::value::RawValue;

/// A `RowSet` read through `&RawValue`s, the old path.
#[derive(Deserialize)]
struct Reference<'a> {
    #[serde(borrow)]
    rows: Option<Vec<IndexMap<String, &'a RawValue>>>,
    #[serde(borrow)]
    aggregates: Option<IndexMap<String, &'a RawValue>>,
}

fn same_row(body: &[u8], row: &RawRow, expected: &IndexMap<String, &RawValue>) {
    for (name, value) in expected {
        match row.get(body, name) {
            Some(Cell::Raw(bytes)) => assert_eq!(
                std::str::from_utf8(bytes).unwrap(),
                value.get(),
                "column {name}"
            ),
            other => panic!("column {name}: {other:?}"),
        }
    }
    // No other column: the row's typed form has as many (when its values
    // parse: `1e400` does not).
    if let Ok(typed) = row.to_typed(body) {
        assert_eq!(typed.len(), expected.len());
    }
}

/// The text of a leaf of the `raw` prototype's one-pass decode.
#[derive(Debug, PartialEq)]
struct Text<'a>(&'a str);

impl<'a> FromText<'a> for Text<'a> {
    fn from_text(text: &'a str) -> Self {
        Text(text)
    }
}

/// `body`'s leaves, decoded by `RawResponse::decode`, are the bytes of the
/// old path's.
fn same_step2_leaves(body: &str) {
    let expected: Vec<Reference> = serde_json::from_str(body).expect("the old path decodes");
    let response =
        RawResponse::decode(Bytes::copy_from_slice(body.as_bytes())).expect("decodes raw");
    let raw_body = response.body();
    assert_eq!(response.rowsets().len(), expected.len());
    for (rowset, expected) in response.rowsets().iter().zip(&expected) {
        match (&rowset.rows, &expected.rows) {
            (Some(rows), Some(expected)) => {
                assert_eq!(rows.len(), expected.len());
                for (row, expected) in rows.iter().zip(expected) {
                    same_row(raw_body, row, expected);
                }
            }
            (None, None) => {}
            _ => panic!("rows differ in {body}"),
        }
        match (&rowset.aggregates, &expected.aggregates) {
            (Some(row), Some(expected)) => same_row(raw_body, row, expected),
            (None, None) => {}
            _ => panic!("aggregates differ in {body}"),
        }
    }
}

/// `body`'s leaves, decoded by `RawResponse::decode` and by the `raw`
/// prototype's one-pass decode, are the bytes of the old path's.
fn same_leaves(body: &str) {
    same_step2_leaves(body);

    let expected: Vec<Reference> = serde_json::from_str(body).expect("the old path decodes");
    let prototype: Vec<raw::RawRowSet<'_, Text<'_>>> =
        raw::decode(body.as_bytes()).expect("the prototype decodes");
    assert_eq!(prototype.len(), expected.len());
    for (rowset, expected) in prototype.iter().zip(&expected) {
        let rows = rowset.rows.as_deref().unwrap_or_default();
        assert_eq!(
            rows.len(),
            expected.rows.as_deref().unwrap_or_default().len()
        );
        for (row, expected) in rows.iter().zip(expected.rows.iter().flatten()) {
            for (name, value) in expected {
                assert_eq!(row.column(name), Some(&Text(value.get())), "column {name}");
            }
        }
    }
}

#[test]
fn strings_with_escapes() {
    same_leaves(r#"[{"rows":[{"a":"x\\","b":"\"","c":"\\\"","d":"}],{\"k\":1}"}]}]"#);
    same_leaves(r#"[{"rows":[{"a":"\u00e9\ud83d\ude00","b":"é","c":"\/\b\f\n\r\t"}]}]"#);
    // The last column of a row, and of the response, a string with escapes.
    same_leaves(r#"[{"rows":[{"a":1,"z":"end\\"},{"a":2,"z":"\"}]\""}]}]"#);
}

#[test]
fn nested_values() {
    same_leaves(
        r#"[{"rows":[{"o":{"k":[1,{"z":"}"}],"e":{}},"a":[[],{},[null]],"last":{"rows":[{"x":[1,2]}]}}]}]"#,
    );
    same_leaves(r#"[{"rows":[{"a":[]},{"a":{}},{"a":[{}]},{"a":{"b":{"c":{}}}}]}]"#);
}

#[test]
fn numbers_and_literals() {
    same_leaves(
        r#"[{"rows":[{"a":-0,"b":1e400,"c":1.5E-3,"d":true,"e":false,"f":null,"g":0},{"a":-12.50}]}]"#,
    );
}

#[test]
fn whitespace_everywhere() {
    same_leaves(
        "[ \n{ \"rows\" :\t[ { \"a\" : 1 ,\r\n \"b\" :\"x\" , \"c\": { \"d\" : [ 1 , 2 ] } } ,\n\t{ \"a\":2 } ] , \"aggregates\" : { \"n\" : 3 } } ,\n { \"rows\" : [ { \"a\" : \"y\" } ] } \n] \n",
    );
}

#[test]
fn the_last_column_and_empty_rows() {
    same_leaves(r#"[{"rows":[{"a":1}]}]"#);
    same_leaves(r#"[{"rows":[{}]}]"#);
    same_leaves(r#"[{"rows":[{},{"a":1},{},{},{"a":"x","b":[2]},{}]}]"#);
    same_leaves(r#"[{"rows":[{"a":1},{}]},{"rows":[{}]},{"rows":[{"a":3}]}]"#);
    same_leaves(r#"[{"rows":[]},{"rows":[{"a":{"b":1}}]},{"rows":null},{}]"#);
}

#[test]
fn keys_with_escapes_fall_back() {
    // A key with an escape is unescaped; its value and the value before it
    // are found as any other.
    same_leaves(
        r#"[{"rows":[{"a\u0062":1,"c":2},{"a":[1],"\u0063":{"x":"}"}},{"a":"s","z\n":3}]}]"#,
    );
    same_leaves(r#"[{"r\u006fws":[{"a":1}],"aggr\u0065gates":{"n":2}},{"rows":[{"a":"q"}]}]"#);
    // Two columns with one name: the last is read (the prototype reads the
    // first, `raw.rs`).
    same_step2_leaves(r#"[{"rows":[{"a":1,"a":{"b":2}}]}]"#);
}

#[test]
fn several_rowsets_aggregates_and_other_members() {
    same_leaves(
        r#"[{"aggregates":{"count":2,"max":{"v":"x"}},"rows":[{"a":1}]},{"rows":[{"a":2}],"aggregates":{"n":[1]}},{"aggregates":{"n":3}},{"rows":[{"a":"b"}],"extra":{"rows":[{"no":1}]}},{"groups":null,"rows":[{"a":true}]}]"#,
    );
}

fn relationship_shape(cardinality: Cardinality) -> RootShape {
    let column = |name: &str| (name.to_owned(), FieldSource::Column(name.into()));
    RootShape::Rows {
        shape: OutputShape::object(vec![
            column("Id"),
            (
                "Artist".into(),
                FieldSource::Relationship {
                    column: "Artist".into(),
                    shape: OutputShape::object(vec![column("Name"), column("Tags")]),
                    cardinality,
                },
            ),
        ]),
        cardinality: Cardinality::Many,
    }
}

fn check_and_write(body: &str, cardinality: Cardinality) -> String {
    same_leaves(body);
    let response =
        RawResponse::decode(Bytes::copy_from_slice(body.as_bytes())).expect("decodes raw");
    let (raw, _) =
        rowset_writer::write_response(&response, &relationship_shape(cardinality)).expect("writes");
    raw.get().to_owned()
}

#[test]
fn a_relationship_s_rows_pass_through() {
    // A relationship's `RowSet` is decoded on its own when the writer reaches
    // it: its last value ends before the `}`, `]` and `}` that close it, or
    // before a member after its rows.
    let body = concat!(
        r#"[{"rows":["#,
        r#"{"Id":1,"Artist":{"rows":[{"Name":"a\"}","Tags":[1,{"t":"]"}]}]}},"#,
        r#"{"Id":2,"Artist":{ "rows" : [ {"Name":"b","Tags":null} , {"Tags":{},"Name":"c"} ] , "aggregates" : null }},"#,
        r#"{"Id":3,"Artist":{"rows":[{"Name":"d","Tags":"x"}]} },"#,
        r#"{"Id":4,"Artist":{"aggregates":{},"rows":[{"Name":"\u0065","Tags":-1.0}]}},"#,
        r#"{"Id":5,"Artist":{"rows":null}}"#,
        r#"]}]"#,
    );
    assert_eq!(
        check_and_write(body, Cardinality::Many),
        concat!(
            r#"[{"Id":1,"Artist":[{"Name":"a\"}","Tags":[1,{"t":"]"}]}]},"#,
            r#"{"Id":2,"Artist":[{"Name":"b","Tags":null},{"Name":"c","Tags":{}}]},"#,
            r#"{"Id":3,"Artist":[{"Name":"d","Tags":"x"}]},"#,
            r#"{"Id":4,"Artist":[{"Name":"\u0065","Tags":-1.0}]},"#,
            r#"{"Id":5,"Artist":null}]"#,
        )
    );
    // An object relationship writes its first row; the rows after it, an
    // empty one among them, are decoded all the same.
    let body = r#"[{"rows":[{"Id":6,"Artist":{"rows":[{"Name":"f","Tags":[]},{},{"Name":"g","Tags":1}]}}]}]"#;
    assert_eq!(
        check_and_write(body, Cardinality::One),
        r#"[{"Id":6,"Artist":{"Name":"f","Tags":[]}}]"#
    );
}

/// Both one-pass decodes refuse `body`, as the old path did: `execute` then
/// decodes it typed.
fn refused(body: &[u8]) {
    assert!(
        RawResponse::decode(Bytes::copy_from_slice(body)).is_err(),
        "{}",
        String::from_utf8_lossy(body)
    );
    assert!(
        raw::decode::<Text<'_>>(body).is_err(),
        "{}",
        String::from_utf8_lossy(body)
    );
}

#[test]
fn what_the_old_path_refused_is_refused() {
    // Invalid UTF-8 in a value and in a key.
    refused(b"[{\"rows\":[{\"a\":\"\xff\"}]}]");
    refused(b"[{\"rows\":[{\"\xc3\":1}]}]");
    // Invalid JSON inside a value, and around one.
    refused(br#"[{"rows":[{"a":"\x"}]}]"#);
    refused(br#"[{"rows":[{"a":[1,]}]}]"#);
    refused(br#"[{"rows":[{"a":01}]}]"#);
    refused(br#"[{"rows":[{"a":tru}]}]"#);
    refused(br#"[{"rows":[{"a":1,}]}]"#);
    refused(br#"[{"rows":[{"a":1}]}] x"#);
    refused(br#"[{"rows":[{"a":"x"#);
}

#[test]
fn serde_json_s_raw_value_token_is_refused() {
    // serde_json 1.0.157 refuses a `&RawValue` with this key, written as is
    // or with escapes; the one-pass decodes refuse the whole body.
    refused(br#"[{"rows":[{"a":{"$serde_json::private::RawValue":"1"}}]}]"#);
    refused(br#"[{"rows":[{"a":[{"\u0024serde_json::private::RawValue":"1"}]}]}]"#);
    refused(br#"[{"rows":[{"a":{"$\u0073erde_json::private::RawValu\u0065":"1"}}]}]"#);
    refused(br#"[{"rows":[{"$serde_json::private::RawValue":1}]}]"#);
    // Anything else with a `$` or escapes decodes.
    same_leaves(r#"[{"rows":[{"price":"$5","\u0024k":"\u0024serde","x":"\\u0024"}]}]"#);
}

#[test]
fn the_token_is_found_at_any_offset() {
    // The search reads the text a chunk at a time: the token is found
    // wherever it starts, across a chunk's end too, as written or escaped.
    let escaped_dollar = format!("{}u0024", '\\');
    for pad in 0..140 {
        let pad = "x".repeat(pad);
        for dollar in ["$", escaped_dollar.as_str()] {
            let body = format!(
                r#"[{{"rows":[{{"p":"{pad}","a":{{"{dollar}serde_json::private::RawValue":"1"}}}}]}}]"#
            );
            refused(body.as_bytes());
            // One byte off is not the token.
            let body = body.replace("RawValue", "RawValu");
            same_leaves(&body);
        }
    }
}

/// The scan checks a value as serde_json does: what serde_json refuses as a
/// value, the decodes refuse; what it reads, they pass through.
#[test]
fn the_scan_checks_values_as_serde_json_does() {
    let backslash = '\\';
    let invalid = [
        "01".to_owned(),
        "-01".to_owned(),
        "-".to_owned(),
        "-a".to_owned(),
        "1.".to_owned(),
        "1.e5".to_owned(),
        ".5".to_owned(),
        "+1".to_owned(),
        "1e".to_owned(),
        "1e+".to_owned(),
        "--1".to_owned(),
        "tru".to_owned(),
        "nul".to_owned(),
        "True".to_owned(),
        "NaN".to_owned(),
        "'a'".to_owned(),
        String::new(),
        "\"a".to_owned(),
        format!("\"{backslash}x\""),
        format!("\"{backslash}u12g4\""),
        format!("\"{backslash}u12\""),
        "\"a\tb\"".to_owned(),
        "\"a\nb\"".to_owned(),
        "[1,]".to_owned(),
        "[,1]".to_owned(),
        "[1 2]".to_owned(),
        "[01]".to_owned(),
        "[[1]".to_owned(),
        "[}".to_owned(),
        "{]".to_owned(),
        "{,}".to_owned(),
        "{a:1}".to_owned(),
        "{\"a\"}".to_owned(),
        "{\"a\":}".to_owned(),
        "{\"a\":1,}".to_owned(),
        "{\"a\":1 \"b\":2}".to_owned(),
        "{\"k\":[tru]}".to_owned(),
    ];
    for leaf in &invalid {
        assert!(
            serde_json::from_str::<serde::de::IgnoredAny>(leaf).is_err(),
            "{leaf}"
        );
        refused(format!(r#"[{{"rows":[{{"a":{leaf}}}]}}]"#).as_bytes());
        refused(format!(r#"[{{"rows":[{{"a":{leaf},"b":1}}]}}]"#).as_bytes());
        refused(format!(r#"[{{"rows":[],"other":{leaf}}}]"#).as_bytes());
    }
    let valid = [
        "0",
        "-0",
        "-0.0e+0",
        "10E5",
        "1e-0",
        "123.456",
        "[true,false,null]",
        "\"\"",
        "\"日本\"",
        "[]",
        "{}",
        "[[],[[]],{}]",
        "{\"\":\"\"}",
        "[ 1 , [ 2 ] ]",
        "{\"k\" : [ ] }",
    ];
    for leaf in valid {
        same_leaves(&format!(
            r#"[{{"rows":[{{"a":{leaf},"b":{leaf}}},{{"c":{leaf}}}],"other":{leaf}}}]"#
        ));
    }
}
