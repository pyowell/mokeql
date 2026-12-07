//! The entry points the GraphQL frontend calls (ticket #82): a response written
//! into a buffer of its own and handed back as a `Box<RawValue>`, and a
//! mutation's procedure result, which comes with no `RowSet`.

#[path = "../benches/support/mod.rs"]
mod support;

use ndc_models::RowSet;
use rowset_writer::{
    Cardinality, CommandShape, FieldSource, OutputShape, ResponseConfig, RootShape,
};
use serde_json::{Value, json};
use support::inputs;

fn command(shape: OutputShape, cardinality: Cardinality, nullable: bool) -> CommandShape {
    CommandShape {
        name: "get_actor".into(),
        shape,
        cardinality,
        nullable,
    }
}

fn name_shape() -> OutputShape {
    OutputShape::object(vec![("name".into(), FieldSource::Column("name".into()))])
}

#[test]
fn write_raw_gives_the_same_bytes_as_write() {
    for input in inputs::inputs() {
        let rowsets: Vec<RowSet> = serde_json::from_slice(input.bytes).expect("input parses");
        let root = (input.root)();
        let mut out = Vec::new();
        rowset_writer::write(&mut out, &rowsets, &root).expect("write");
        let (raw, _) = rowset_writer::write_raw(&rowsets, &root).expect("write_raw");
        assert_eq!(raw.get().as_bytes(), out.as_slice(), "{}", input.name);
        // The raw value is valid JSON, and serializes verbatim.
        let reparsed: Value = serde_json::from_str(raw.get()).expect("valid JSON");
        assert_eq!(
            serde_json::to_vec(&reparsed).unwrap(),
            out,
            "{}",
            input.name
        );
        assert_eq!(serde_json::to_vec(&raw).unwrap(), out, "{}", input.name);
    }
}

#[test]
fn write_raw_errors_like_write() {
    let rowsets: Vec<RowSet> = serde_json::from_value(json!([{"rows": [{}]}])).unwrap();
    let root = RootShape::Rows {
        shape: name_shape(),
        cardinality: Cardinality::Many,
    };
    let error = rowset_writer::write_raw(&rowsets, &root).expect_err("missing column");
    assert_eq!(error.to_string(), "missing field: name");
    let error = rowset_writer::write_raw(&[], &root).expect_err("no rowset");
    assert_eq!(error.to_string(), "missing rowset");
}

#[test]
fn write_raw_returns_a_root_command_forwarded_headers() {
    let rowsets: Vec<RowSet> = serde_json::from_value(json!([{"rows": [{"__value": {
        "headers": {"set-cookie": "a=b", "x-other": "no"},
        "response": {"name": "Ann"}
    }}]}]))
    .unwrap();
    let root = RootShape::Command {
        command: command(name_shape(), Cardinality::One, true),
        response_config: Some(headers_config()),
    };
    let (raw, written) = rowset_writer::write_raw(&rowsets, &root).expect("write_raw");
    assert_eq!(raw.get(), r#"{"name":"Ann"}"#);
    let headers = written.response_headers.expect("forwarded headers");
    assert_eq!(headers.len(), 1);
    assert_eq!(headers["set-cookie"], "a=b");
}

fn headers_config() -> ResponseConfig {
    ResponseConfig {
        headers_field: "headers".into(),
        result_field: "response".into(),
        forward_headers: vec![http::HeaderName::from_static("set-cookie")],
    }
}

#[test]
fn a_procedure_result_through_its_shape() {
    let cases = [
        // No selection: the value as it is.
        (
            json!({"name": "Ann", "id": 1}),
            command(OutputShape::object(vec![]), Cardinality::One, false),
            Ok(r#"{"name":"Ann","id":1}"#),
        ),
        (
            json!({"name": "Ann", "id": 1}),
            command(name_shape(), Cardinality::One, false),
            Ok(r#"{"name":"Ann"}"#),
        ),
        (
            json!([{"name": "Ann"}, {"name": "Bo"}]),
            command(name_shape(), Cardinality::Many, false),
            Ok(r#"[{"name":"Ann"},{"name":"Bo"}]"#),
        ),
        (
            Value::Null,
            command(name_shape(), Cardinality::One, true),
            Ok("null"),
        ),
        (
            Value::Null,
            command(name_shape(), Cardinality::One, false),
            Err("Unable to parse response from NDC, null value expected"),
        ),
        (
            json!([{"name": "Ann"}]),
            command(name_shape(), Cardinality::One, true),
            Err("Unable to parse response from NDC, object value expected"),
        ),
        (
            json!(3),
            command(name_shape(), Cardinality::One, true),
            Err("Unable to parse response from NDC, either null, object or array value expected"),
        ),
    ];
    for (result, command, expected) in cases {
        let mut out = Vec::new();
        let written = rowset_writer::write_procedure_result(&mut out, &result, &command, None);
        let got = written
            .map(|_| String::from_utf8(out).unwrap())
            .map_err(|error| error.to_string());
        assert_eq!(got.as_deref().map_err(String::as_str), expected, "{result}");
    }
}

#[test]
fn a_procedure_result_forwards_its_configured_headers() {
    let result = json!({
        "headers": {"set-cookie": "a=b"},
        "response": [{"name": "Ann"}]
    });
    let (raw, written) = rowset_writer::write_procedure_result_raw(
        &result,
        &command(name_shape(), Cardinality::Many, false),
        Some(&headers_config()),
    )
    .expect("written");
    assert_eq!(raw.get(), r#"[{"name":"Ann"}]"#);
    assert_eq!(
        written.response_headers.expect("headers")["set-cookie"],
        "a=b"
    );

    // A result without the configured fields is the value itself, with no
    // headers, as today.
    let (raw, written) = rowset_writer::write_procedure_result_raw(
        &json!({"name": "Ann"}),
        &command(name_shape(), Cardinality::One, false),
        Some(&headers_config()),
    )
    .expect("written");
    assert_eq!(raw.get(), r#"{"name":"Ann"}"#);
    assert!(written.response_headers.is_none());
}
