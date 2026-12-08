//! The `value_tree` variant: what the GraphQL frontend's `process_response`
//! does today (`crates/graphql/frontend/src/process_response.rs`), ported
//! onto output shapes so it reads the same inputs as the writer.
//!
//! An `IndexMap` per row with values moved out of the connector's rows
//! (`swap_remove`), `serde_json::from_value` / `to_value` for nested rows and
//! `RowSet`s, and `serde_json::to_vec` of the finished tree at the end. The
//! benches time it against the writer, and the differential tests require
//! both to give the same bytes and the same errors.

use std::collections::BTreeMap;
use std::str::FromStr as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http::{HeaderMap, HeaderName, HeaderValue};
use indexmap::IndexMap;
use ndc_models::{FieldName, RowFieldValue, RowSet};
use rowset_writer::{
    AggregateField, AggregateShape, COMMAND_VALUE_COLUMN, Cardinality, CommandShape, FieldSource,
    GLOBAL_ID_VERSION, OutputShape, ResponseConfig, RootShape,
};
use serde_json::{Value, json};

/// Today's error, as its text: a `BadNDCResponse` summary or a serde_json
/// error, the same as `rowset_writer::WriteError`'s `Display`.
pub type Error = String;

fn bad(summary: impl Into<String>) -> Error {
    summary.into()
}

fn json_error(error: &serde_json::Error) -> Error {
    error.to_string()
}

trait KeyValueResponse {
    fn remove(&mut self, key: &str) -> Option<Value>;
}

impl KeyValueResponse for IndexMap<FieldName, Value> {
    fn remove(&mut self, key: &str) -> Option<Value> {
        self.swap_remove(key)
    }
}

impl KeyValueResponse for IndexMap<FieldName, RowFieldValue> {
    fn remove(&mut self, key: &str) -> Option<Value> {
        self.swap_remove(key).map(|row_field| row_field.0)
    }
}

impl KeyValueResponse for Value {
    fn remove(&mut self, key: &str) -> Option<Value> {
        self.as_object_mut()?.swap_remove(key)
    }
}

/// The response bytes for `root`, and the forwarded headers, the way today's
/// path makes them. Takes the `RowSet`s by value, as `process_response` does.
pub fn write(
    rowsets: Vec<RowSet>,
    root: &RootShape,
) -> Result<(Vec<u8>, Option<HeaderMap>), Error> {
    let rowset = rowsets
        .into_iter()
        .next()
        .ok_or_else(|| bad("missing rowset"))?;
    let (value, headers) = match root {
        RootShape::Rows { shape, cardinality } => {
            let value = match cardinality {
                Cardinality::Many => {
                    let rows = process_selection_set_as_list(rowset.rows, shape, None)?;
                    serde_json::to_value(rows).map_err(|e| json_error(&e))?
                }
                Cardinality::One => {
                    let row = process_selection_set_as_object(rowset.rows, shape, None)?;
                    serde_json::to_value(row).map_err(|e| json_error(&e))?
                }
            };
            (value, None)
        }
        RootShape::Aggregates(shape) => (process_aggregate_requested_fields(rowset, shape)?, None),
        RootShape::Groups(_) => return Err(bad("groups are not on today's path")),
        RootShape::Command {
            command,
            response_config,
        } => match process_command_rows(command, rowset.rows, response_config.as_ref())? {
            None => (Value::Null, None),
            Some((value, headers)) => (value, headers),
        },
    };
    let bytes = serde_json::to_vec(&value).map_err(|e| json_error(&e))?;
    Ok((bytes, headers))
}

fn process_global_id_field<T: KeyValueResponse>(
    row: &mut T,
    typename: &str,
    columns: &[rowset_writer::GlobalIdColumn],
) -> Result<Value, Error> {
    let mut id = BTreeMap::new();
    for column in columns {
        let value = row
            .remove(column.column.as_str())
            .ok_or_else(|| bad(format!("missing field: {}", column.column)))?;
        id.insert(column.id_key.clone(), value);
    }
    let global_id = serde_json::to_string(&json!({
        "version": GLOBAL_ID_VERSION,
        "typename": typename,
        "id": id,
    }))
    .map_err(|e| json_error(&e))?;
    Ok(Value::String(STANDARD.encode(global_id)))
}

fn process_single_query_response_row<T: KeyValueResponse>(
    mut row: T,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<IndexMap<String, Value>, Error> {
    let mut response = IndexMap::new();
    for (key, source) in shape.fields() {
        let value = match source {
            FieldSource::Constant(value) => value.clone(),
            FieldSource::GlobalId { typename, columns } => {
                process_global_id_field(&mut row, typename, columns)?
            }
            FieldSource::Column(column) => remove(&mut row, column)?,
            FieldSource::Nested {
                column,
                shape,
                cardinality,
            } => {
                let value = remove(&mut row, column)?;
                match cardinality {
                    Cardinality::Many => process_field_selection_as_list(value, shape, config)?,
                    Cardinality::One => process_field_selection_as_object(value, shape, config)?,
                }
            }
            FieldSource::Relationship {
                column,
                shape,
                cardinality,
            } => {
                let mut value = remove(&mut row, column)?;
                let rows = value
                    .get_mut("rows")
                    .and_then(|rows| rows.as_array_mut())
                    .map(std::mem::take);
                match cardinality {
                    Cardinality::Many => process_selection_set_as_list(rows, shape, config)?
                        .map_or(Value::Null, |rows| {
                            Value::Array(rows.into_iter().map(alias_map_to_value).collect())
                        }),
                    Cardinality::One => process_selection_set_as_object(rows, shape, config)?
                        .map_or(Value::Null, alias_map_to_value),
                }
            }
            FieldSource::Aggregates { column, shape } => {
                let value = remove(&mut row, column)?;
                let rowset: RowSet = serde_json::from_value(value)
                    .map_err(|err| bad(format!("Unable to parse RowSet: {err}")))?;
                process_aggregate_requested_fields(rowset, shape)?
            }
            FieldSource::Command { column, command } => {
                let value = remove(&mut row, column)?;
                let rowset: RowSet = serde_json::from_value(value)
                    .map_err(|err| bad(format!("Unable to parse RowSet: {err}")))?;
                process_command_rows(command, rowset.rows, config)?
                    .map_or(Value::Null, |(value, _headers)| value)
            }
        };
        response.insert(key.to_owned(), value);
    }
    Ok(response)
}

fn remove<T: KeyValueResponse>(row: &mut T, column: &FieldName) -> Result<Value, Error> {
    row.remove(column.as_str())
        .ok_or_else(|| bad(format!("missing field: {column}")))
}

/// `json_ext::alias_map_to_value`: the map becomes an object, no serializing.
fn alias_map_to_value(map: IndexMap<String, Value>) -> Value {
    Value::Object(map.into_iter().collect())
}

fn process_selection_set_as_list<T: KeyValueResponse>(
    rows: Option<Vec<T>>,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<Option<Vec<IndexMap<String, Value>>>, Error> {
    rows.map(|rows| {
        rows.into_iter()
            .map(|row| process_single_query_response_row(row, shape, config))
            .collect()
    })
    .transpose()
}

fn process_selection_set_as_object<T: KeyValueResponse>(
    rows: Option<Vec<T>>,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<Option<IndexMap<String, Value>>, Error> {
    rows.and_then(|rows| rows.into_iter().next())
        .map(|row| process_single_query_response_row(row, shape, config))
        .transpose()
}

fn process_field_selection_as_list(
    value: Value,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<Value, Error> {
    if shape.is_empty() || value.is_null() {
        return Ok(value);
    }
    let rows: Vec<IndexMap<FieldName, RowFieldValue>> =
        serde_json::from_value(value).map_err(|e| json_error(&e))?;
    let processed: Vec<IndexMap<String, Value>> = rows
        .into_iter()
        .map(|row| process_single_query_response_row(row, shape, config))
        .collect::<Result<_, _>>()?;
    serde_json::to_value(processed).map_err(|e| json_error(&e))
}

fn process_field_selection_as_object(
    value: Value,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<Value, Error> {
    if shape.is_empty() || value.is_null() {
        return Ok(value);
    }
    let row: IndexMap<FieldName, RowFieldValue> =
        serde_json::from_value(value).map_err(|e| json_error(&e))?;
    let processed = process_single_query_response_row(row, shape, config)?;
    serde_json::to_value(processed).map_err(|e| json_error(&e))
}

type Processed = (Value, Option<HeaderMap>);

fn process_command_rows(
    command: &CommandShape,
    rows: Option<Vec<IndexMap<FieldName, RowFieldValue>>>,
    config: Option<&ResponseConfig>,
) -> Result<Option<Processed>, Error> {
    let name = &command.name;
    let rows = rows.ok_or_else(|| {
        bad(format!(
            "Expected one row in the response for command, but no rows present: {name}"
        ))
    })?;
    if rows.len() > 1 {
        return Err(bad(format!(
            "Expected only one row in the response for command: {name}"
        )));
    }
    rows.into_iter()
        .next()
        .map(|mut row| {
            let value = row
                .swap_remove(COMMAND_VALUE_COLUMN)
                .ok_or_else(|| bad(format!("missing field: {COMMAND_VALUE_COLUMN}")))?;
            let (value, headers) = extract_response_headers_and_result(value.0, config)?;
            let value = process_command_field_value(value, command, config)?;
            Ok((value, headers))
        })
        .transpose()
}

fn process_command_field_value(
    value: Value,
    command: &CommandShape,
    config: Option<&ResponseConfig>,
) -> Result<Value, Error> {
    if command.shape.is_empty() {
        return Ok(value);
    }
    match value {
        Value::Null => {
            if command.nullable {
                Ok(Value::Null)
            } else {
                Err(bad(
                    "Unable to parse response from NDC, null value expected",
                ))
            }
        }
        Value::Object(object) => match command.cardinality {
            Cardinality::Many => Err(bad(
                "Unable to parse response from NDC, object value expected",
            )),
            Cardinality::One => {
                let row: IndexMap<FieldName, Value> =
                    serde_json::from_value(Value::Object(object)).map_err(|e| json_error(&e))?;
                let processed = process_single_query_response_row(row, &command.shape, config)?;
                serde_json::to_value(processed).map_err(|e| json_error(&e))
            }
        },
        Value::Array(values) => match command.cardinality {
            Cardinality::Many => {
                let rows: Vec<IndexMap<FieldName, Value>> =
                    serde_json::from_value(Value::Array(values)).map_err(|e| json_error(&e))?;
                let processed: Vec<IndexMap<String, Value>> = rows
                    .into_iter()
                    .map(|row| process_single_query_response_row(row, &command.shape, config))
                    .collect::<Result<_, _>>()?;
                serde_json::to_value(processed).map_err(|e| json_error(&e))
            }
            Cardinality::One => Err(bad(
                "Unable to parse response from NDC, object value expected",
            )),
        },
        _ => Err(bad(
            "Unable to parse response from NDC, either null, object or array value expected",
        )),
    }
}

fn process_aggregate_requested_fields(
    rowset: RowSet,
    shape: &AggregateShape,
) -> Result<Value, Error> {
    let mut aggregates = rowset.aggregates.ok_or_else(|| {
        bad("Unable to parse response from NDC, RowSet aggregates property was null when it was expected to be an object")
    })?;
    reshape_aggregate_fields(&mut aggregates, shape)
}

fn reshape_aggregate_fields(
    aggregates: &mut IndexMap<FieldName, Value>,
    shape: &AggregateShape,
) -> Result<Value, Error> {
    let mut result = IndexMap::new();
    for (key, source) in shape.fields() {
        let value = match source {
            AggregateField::Constant(value) => value.clone(),
            AggregateField::Value(name) => aggregates
                .swap_remove(name.as_str())
                .ok_or_else(|| bad(format!("missing aggregate field: {name}")))?,
            AggregateField::Object(inner) => reshape_aggregate_fields(aggregates, inner)?,
        };
        result.insert(key.to_owned(), value);
    }
    serde_json::to_value(result).map_err(|e| json_error(&e))
}

fn extract_response_headers_and_result(
    result: Value,
    config: Option<&ResponseConfig>,
) -> Result<Processed, Error> {
    let Some(config) = config else {
        return Ok((result, None));
    };
    let Value::Object(mut result_map) = result else {
        return Ok((result, None));
    };
    if !result_map.contains_key(config.headers_field.as_str())
        && !result_map.contains_key(config.result_field.as_str())
    {
        return Ok((Value::Object(result_map), None));
    }
    let headers_value = result_map
        .remove(config.headers_field.as_str())
        .ok_or_else(|| bad("Unable to find configured response headers field in NDC response"))?;
    let mut headers_map = parse_header_map(headers_value).map_err(|e| {
        bad(format!(
            "Unable to deserialize JSON into header map. Error: {e}"
        ))
    })?;
    let mut headers = HeaderMap::new();
    for name in &config.forward_headers {
        if let Some(value) = headers_map.remove(name) {
            headers.insert(name.clone(), value);
        }
    }
    let result_value = result_map
        .remove(config.result_field.as_str())
        .ok_or_else(|| bad("Unable to find configured result field in NDC response"))?;
    Ok((result_value, Some(headers)))
}

/// `SerializableHeaderMap`'s deserializer: a `BTreeMap<String, String>`, then
/// each name and value parsed, the first bad one (in key order) the error.
fn parse_header_map(value: Value) -> Result<HeaderMap, String> {
    serde_json::from_value::<BTreeMap<String, String>>(value)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(name, value)| {
            Ok((
                HeaderName::from_str(&name).map_err(|e| e.to_string())?,
                HeaderValue::from_str(&value).map_err(|e| e.to_string())?,
            ))
        })
        .collect()
}
