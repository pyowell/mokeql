//! The walk: rows in, bytes out.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::str::FromStr as _;

use base64::engine::general_purpose::STANDARD;
use base64::write::EncoderWriter;
use http::{HeaderMap, HeaderName, HeaderValue};
use indexmap::IndexMap;
use ndc_models::{FieldName, RowFieldValue, RowSet};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::COMMAND_VALUE_COLUMN;
use crate::error::WriteError;
use crate::row::Row;
use crate::shape::{
    AggregateField, AggregateShape, Cardinality, CommandShape, FieldSource, GroupsShape,
    OutputShape, ResponseConfig, RootShape, ShapeField,
};

/// What a write gives back besides the bytes.
#[derive(Debug, Default)]
pub struct Written {
    /// The response headers a command forwards (`RootShape::Command` with a
    /// response config whose fields the command's value has).
    pub response_headers: Option<HeaderMap>,
}

/// Writes the response for `root` from the connector's `rowsets` (only the
/// first is read, as today) to the end of `out`, as JSON.
///
/// Keys come in the shape's order. Nothing is allocated per row beyond the
/// growth of `out`. On error, `out` holds a partial value, to be thrown away.
pub fn write(
    out: &mut Vec<u8>,
    rowsets: &[RowSet],
    root: &RootShape,
) -> Result<Written, WriteError> {
    let rowset = rowsets
        .first()
        .ok_or_else(|| WriteError::bad("missing rowset"))?;
    match root {
        RootShape::Rows { shape, cardinality } => {
            write_rows(out, rowset.rows.as_deref(), shape, *cardinality, None)?;
            Ok(Written::default())
        }
        RootShape::Aggregates(shape) => {
            write_rowset_aggregates(out, rowset.aggregates.as_ref(), shape)?;
            Ok(Written::default())
        }
        RootShape::Groups(shape) => {
            write_groups(out, rowset.groups.as_deref(), shape)?;
            Ok(Written::default())
        }
        RootShape::Command {
            command,
            response_config,
        } => write_command_rows(
            out,
            rowset.rows.as_deref(),
            command,
            response_config.as_ref(),
        ),
    }
}

/// [`write`] into a buffer of its own, handed back as a `Box<RawValue>`: how
/// a frontend writes each root field, so that a field that fails leaves
/// nothing behind.
pub fn write_raw(
    rowsets: &[RowSet],
    root: &RootShape,
) -> Result<(Box<RawValue>, Written), WriteError> {
    let rows = rowsets
        .first()
        .and_then(|rowset| rowset.rows.as_ref())
        .map_or(0, Vec::len);
    let mut out = Vec::with_capacity(INITIAL_CAPACITY + ROW_CAPACITY * rows);
    let written = write(&mut out, rowsets, root)?;
    Ok((crate::raw_value::into_raw_value(out), written))
}

/// A first guess at a response's size, so that small responses are written
/// with no growth of the buffer and large ones with few: about the size of a
/// short row, per top-level row.
pub(crate) const INITIAL_CAPACITY: usize = 256;
pub(crate) const ROW_CAPACITY: usize = 128;

/// Writes a mutation's procedure result (`MutationOperationResults::Procedure`,
/// which has no `RowSet`): its forwarded headers taken out as for a root
/// command, then its value through `command`.
pub fn write_procedure_result(
    out: &mut Vec<u8>,
    result: &Value,
    command: &CommandShape,
    response_config: Option<&ResponseConfig>,
) -> Result<Written, WriteError> {
    let (response_headers, value) = split_response_headers(result, response_config)?;
    write_command_value(out, value, command, response_config)?;
    Ok(Written { response_headers })
}

/// [`write_procedure_result`] into a buffer of its own, as [`write_raw`].
pub fn write_procedure_result_raw(
    result: &Value,
    command: &CommandShape,
    response_config: Option<&ResponseConfig>,
) -> Result<(Box<RawValue>, Written), WriteError> {
    let mut out = Vec::with_capacity(INITIAL_CAPACITY);
    let written = write_procedure_result(&mut out, result, command, response_config)?;
    Ok((crate::raw_value::into_raw_value(out), written))
}

/// Rows as an array (`Many`) or as their first row or null (`One`); no rows
/// at all (`None`) is null either way.
fn write_rows<R: Row>(
    out: &mut Vec<u8>,
    rows: Option<&[R]>,
    shape: &OutputShape,
    cardinality: Cardinality,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    match (rows, cardinality) {
        (Some(rows), Cardinality::Many) => write_array(out, rows, shape, config),
        (Some([row, ..]), Cardinality::One) => write_object(out, row, shape, config),
        (None, _) | (Some([]), Cardinality::One) => {
            out.extend_from_slice(b"null");
            Ok(())
        }
    }
}

/// Rows as a JSON array, each through `shape`.
fn write_array<'r, R: Row + 'r>(
    out: &mut Vec<u8>,
    rows: impl IntoIterator<Item = &'r R>,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    out.push(b'[');
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        write_object(out, row, shape, config)?;
    }
    out.push(b']');
    Ok(())
}

/// One row, through its shape. `config` is the root command's response
/// config, which today's code hands down to every relationship to a command.
fn write_object<R: Row + ?Sized>(
    out: &mut Vec<u8>,
    row: &R,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    let fields = shape.shape_fields();
    if fields.is_empty() {
        out.extend_from_slice(b"{}");
        return Ok(());
    }
    for field in fields {
        out.extend_from_slice(&field.prefix);
        write_field(out, row, field, config)?;
    }
    out.push(b'}');
    Ok(())
}

pub(crate) fn write_field<R: Row + ?Sized>(
    out: &mut Vec<u8>,
    row: &R,
    field: &ShapeField,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    match &field.source {
        FieldSource::Constant(_) => {
            out.extend_from_slice(&field.constant);
            Ok(())
        }
        FieldSource::Column(column) => write_value(out, read(row, field, 0, column)?),
        FieldSource::GlobalId { columns, .. } => write_global_id(out, row, field, columns),
        FieldSource::Nested {
            column,
            shape,
            cardinality,
        } => {
            let value = read(row, field, 0, column)?;
            write_nested(out, value, shape, *cardinality, config)
        }
        FieldSource::Relationship {
            column,
            shape,
            cardinality,
        } => {
            let value = read(row, field, 0, column)?;
            // The rows of the nested `{"rows": [...]}`, not parsed into a
            // `RowSet`: anything else is null, as today.
            let rows = value
                .as_object()
                .and_then(|rowset| rowset.get("rows"))
                .and_then(Value::as_array)
                .map(Vec::as_slice);
            write_rows(out, rows, shape, *cardinality, config)
        }
        FieldSource::Aggregates { column, shape } => {
            let value = read(row, field, 0, column)?;
            with_rowset(value, |rowset| match rowset {
                NestedRowSet::Borrowed { aggregates, .. } => {
                    write_rowset_aggregates(out, aggregates, shape)
                }
                NestedRowSet::Typed(rowset) => {
                    write_rowset_aggregates(out, rowset.aggregates.as_ref(), shape)
                }
            })
        }
        FieldSource::Command { column, command } => {
            let value = read(row, field, 0, column)?;
            // A relationship to a command forwards no headers, as today.
            with_rowset(value, |rowset| match rowset {
                NestedRowSet::Borrowed { rows, .. } => {
                    write_command_rows(out, rows, command, config).map(drop)
                }
                NestedRowSet::Typed(rowset) => {
                    write_command_rows(out, rowset.rows.as_deref(), command, config).map(drop)
                }
            })
        }
    }
}

/// The value of the `index`-th column `field` reads, or today's "missing
/// field" error, naming `name`. A column an earlier field of the object
/// already read counts as missing (see `ShapeField::taken`).
fn read<'r, R: Row + ?Sized>(
    row: &'r R,
    field: &ShapeField,
    index: usize,
    column: &FieldName,
) -> Result<&'r Value, WriteError> {
    if field.taken[index] {
        return Err(WriteError::missing_field(column.as_str()));
    }
    row.column(column.as_str())
        .ok_or_else(|| WriteError::missing_field(column.as_str()))
}

pub(crate) fn write_value(out: &mut Vec<u8>, value: &Value) -> Result<(), WriteError> {
    serde_json::to_writer(out, value).map_err(WriteError::Json)
}

/// A nested object or array column with a selection: each object through the
/// shape. Null, or an empty shape, copies the value.
fn write_nested(
    out: &mut Vec<u8>,
    value: &Value,
    shape: &OutputShape,
    cardinality: Cardinality,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    if shape.is_empty() || value.is_null() {
        return write_value(out, value);
    }
    match cardinality {
        Cardinality::Many => {
            // Today the whole array is parsed before any row is read, so a
            // value that is not an array of objects fails first, with
            // serde_json's message.
            let rows = objects(value).ok_or_else(|| {
                parse_error(serde_json::from_value::<
                    Vec<IndexMap<FieldName, RowFieldValue>>,
                >(value.clone()))
            })?;
            write_array(out, rows, shape, config)
        }
        Cardinality::One => {
            let row = value.as_object().ok_or_else(|| {
                parse_error(
                    serde_json::from_value::<IndexMap<FieldName, RowFieldValue>>(value.clone()),
                )
            })?;
            write_object(out, row, shape, config)
        }
    }
}

/// The objects of an array of objects, or `None` if `value` is anything else.
fn objects(value: &Value) -> Option<impl Iterator<Item = &Map<String, Value>>> {
    let array = value.as_array()?;
    if array.iter().all(Value::is_object) {
        Some(array.iter().filter_map(Value::as_object))
    } else {
        None
    }
}

/// Today's error for a value `serde_json::from_value` rejects (the caller
/// parses a clone). Only reached on a bad response.
fn parse_error<T>(parsed: Result<T, serde_json::Error>) -> WriteError {
    match parsed {
        Err(error) => WriteError::Json(error),
        Ok(_) => WriteError::bad("internal error: a value serde_json accepts was rejected"),
    }
}

/// A `RowSet` nested in a column (a relationship's aggregates, or a
/// relationship to a command), read where it is when it has the usual shape.
enum NestedRowSet<'v> {
    Borrowed {
        aggregates: Option<&'v Map<String, Value>>,
        rows: Option<&'v [Value]>,
    },
    /// Anything else serde accepts as a `RowSet` (a `groups` member, or a
    /// struct written as an array), parsed as today. Never seen in practice.
    Typed(RowSet),
}

/// Today's code parses the column with `serde_json::from_value::<RowSet>`.
/// The writer reads an object with `aggregates` (object or null) and `rows`
/// (array of objects, or null) where it is, and hands anything else to that
/// same parse, for the same result or the same error.
fn with_rowset<T>(
    value: &Value,
    f: impl FnOnce(NestedRowSet<'_>) -> Result<T, WriteError>,
) -> Result<T, WriteError> {
    if let Some(rowset) = borrowed_rowset(value) {
        return f(rowset);
    }
    match serde_json::from_value::<RowSet>(value.clone()) {
        Ok(rowset) => f(NestedRowSet::Typed(rowset)),
        Err(error) => Err(WriteError::bad(format!("Unable to parse RowSet: {error}"))),
    }
}

fn borrowed_rowset(value: &Value) -> Option<NestedRowSet<'_>> {
    let object = value.as_object()?;
    if object.get("groups").is_some_and(|groups| !groups.is_null()) {
        return None;
    }
    let aggregates = match object.get("aggregates") {
        None | Some(Value::Null) => None,
        Some(Value::Object(aggregates)) => Some(aggregates),
        Some(_) => return None,
    };
    let rows = match object.get("rows") {
        None | Some(Value::Null) => None,
        Some(Value::Array(rows)) if rows.iter().all(Value::is_object) => Some(rows.as_slice()),
        Some(_) => return None,
    };
    Some(NestedRowSet::Borrowed { aggregates, rows })
}

/// A `RowSet`'s aggregates through an aggregate shape.
fn write_rowset_aggregates<A: Row>(
    out: &mut Vec<u8>,
    aggregates: Option<&A>,
    shape: &AggregateShape,
) -> Result<(), WriteError> {
    let aggregates = aggregates.ok_or_else(null_aggregates)?;
    write_aggregates(out, aggregates, shape)
}

fn write_aggregates<A: Row>(
    out: &mut Vec<u8>,
    aggregates: &A,
    shape: &AggregateShape,
) -> Result<(), WriteError> {
    let fields = shape.shape_fields();
    if fields.is_empty() {
        out.extend_from_slice(b"{}");
        return Ok(());
    }
    for field in fields {
        out.extend_from_slice(&field.prefix);
        match &field.source {
            AggregateField::Constant(_) => out.extend_from_slice(&field.constant),
            AggregateField::Value(name) => {
                let value = (!field.taken)
                    .then(|| aggregates.column(name.as_str()))
                    .flatten()
                    .ok_or_else(|| WriteError::bad(format!("missing aggregate field: {name}")))?;
                write_value(out, value)?;
            }
            AggregateField::Object(inner) => write_aggregates(out, aggregates, inner)?,
        }
    }
    out.push(b'}');
    Ok(())
}

/// A `RowSet`'s groups: an array of `{"<group key>":{…},"<aggregates>":{…}}`.
/// Each group's dimension values are copied in the shape's order, and its
/// aggregates are written through the shape's aggregate shape. A `RowSet`
/// with no groups, or a group with fewer dimension values than the shape
/// names, is an error.
pub(crate) fn write_groups(
    out: &mut Vec<u8>,
    groups: Option<&[ndc_models::Group]>,
    shape: &GroupsShape,
) -> Result<(), WriteError> {
    let groups = groups.ok_or_else(|| {
        WriteError::bad(
            "Unable to parse response from NDC, RowSet groups property was null when it was expected to be an array",
        )
    })?;
    out.push(b'[');
    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        out.extend_from_slice(&shape.head);
        if shape.dimension_prefixes.is_empty() {
            out.extend_from_slice(b"{}");
        } else {
            for (position, prefix) in shape.dimension_prefixes.iter().enumerate() {
                out.extend_from_slice(prefix);
                let value = group.dimensions.get(position).ok_or_else(|| {
                    WriteError::bad(format!(
                        "missing dimension: {}",
                        shape.dimensions()[position]
                    ))
                })?;
                write_value(out, value)?;
            }
            out.push(b'}');
        }
        out.extend_from_slice(&shape.middle);
        write_aggregates(out, &group.aggregates, &shape.aggregates)?;
        out.push(b'}');
    }
    out.push(b']');
    Ok(())
}

/// A command's value, from the one row of its `RowSet`: no row is null, more
/// than one or no rows at all is an error.
fn write_command_rows<R: Row>(
    out: &mut Vec<u8>,
    rows: Option<&[R]>,
    command: &CommandShape,
    config: Option<&ResponseConfig>,
) -> Result<Written, WriteError> {
    let Some(row) = single_command_row(rows, command)? else {
        out.extend_from_slice(b"null");
        return Ok(Written::default());
    };
    let value = row
        .column(COMMAND_VALUE_COLUMN)
        .ok_or_else(|| WriteError::missing_field(COMMAND_VALUE_COLUMN))?;
    let (response_headers, value) = split_response_headers(value, config)?;
    write_command_value(out, value, command, config)?;
    Ok(Written { response_headers })
}

/// The one row of a command's `RowSet`, `None` for no row; no rows at all, or
/// more than one, is today's error.
pub(crate) fn single_command_row<'r, R>(
    rows: Option<&'r [R]>,
    command: &CommandShape,
) -> Result<Option<&'r R>, WriteError> {
    let name = &command.name;
    let rows = rows.ok_or_else(|| {
        WriteError::bad(format!(
            "Expected one row in the response for command, but no rows present: {name}"
        ))
    })?;
    if rows.len() > 1 {
        return Err(WriteError::bad(format!(
            "Expected only one row in the response for command: {name}"
        )));
    }
    Ok(rows.first())
}

/// A root of aggregates whose `RowSet` has none.
pub(crate) fn null_aggregates() -> WriteError {
    WriteError::bad(
        "Unable to parse response from NDC, RowSet aggregates property was null when it was expected to be an object",
    )
}

/// Takes the forwarded headers out of a command's value, when its response
/// config's fields are there (`DataConnectorLink.responseHeaders`).
pub(crate) fn split_response_headers<'v>(
    value: &'v Value,
    config: Option<&ResponseConfig>,
) -> Result<(Option<HeaderMap>, &'v Value), WriteError> {
    let (Some(config), Some(object)) = (config, value.as_object()) else {
        return Ok((None, value));
    };
    if !object.contains_key(&config.headers_field) && !object.contains_key(&config.result_field) {
        return Ok((None, value));
    }
    let headers = object.get(&config.headers_field).ok_or_else(|| {
        WriteError::bad("Unable to find configured response headers field in NDC response")
    })?;
    let mut headers = parse_header_map(headers).map_err(|error| {
        WriteError::bad(format!(
            "Unable to deserialize JSON into header map. Error: {error}"
        ))
    })?;
    let mut forwarded = HeaderMap::new();
    for name in &config.forward_headers {
        if let Some(value) = headers.remove(name) {
            forwarded.insert(name.clone(), value);
        }
    }
    let result = object
        .get(&config.result_field)
        .ok_or_else(|| WriteError::bad("Unable to find configured result field in NDC response"))?;
    Ok((Some(forwarded), result))
}

/// `metadata_resolve::http::SerializableHeaderMap`'s deserializer, for the
/// same result and error text (a serde_json error made with `custom` shows
/// only its message). Once per command response, never per row.
fn parse_header_map(value: &Value) -> Result<HeaderMap, String> {
    serde_json::from_value::<BTreeMap<String, String>>(value.clone())
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|(name, value)| {
            Ok((
                HeaderName::from_str(&name).map_err(|error| error.to_string())?,
                HeaderValue::from_str(&value).map_err(|error| error.to_string())?,
            ))
        })
        .collect()
}

/// A command's value through its shape. An empty shape copies the value.
pub(crate) fn write_command_value(
    out: &mut Vec<u8>,
    value: &Value,
    command: &CommandShape,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    if command.shape.is_empty() {
        return write_value(out, value);
    }
    match (value, command.cardinality) {
        (Value::Null, _) => {
            if command.nullable {
                out.extend_from_slice(b"null");
                Ok(())
            } else {
                Err(WriteError::bad(
                    "Unable to parse response from NDC, null value expected",
                ))
            }
        }
        (Value::Object(object), Cardinality::One) => {
            write_object(out, object, &command.shape, config)
        }
        (Value::Array(_), Cardinality::Many) => {
            let rows = objects(value).ok_or_else(|| {
                parse_error(serde_json::from_value::<Vec<IndexMap<FieldName, Value>>>(
                    value.clone(),
                ))
            })?;
            write_array(out, rows, &command.shape, config)
        }
        (Value::Object(_), Cardinality::Many) | (Value::Array(_), Cardinality::One) => Err(
            WriteError::bad("Unable to parse response from NDC, object value expected"),
        ),
        _ => Err(WriteError::bad(
            "Unable to parse response from NDC, either null, object or array value expected",
        )),
    }
}

/// A global ID: base64 of its JSON, encoded as it is written, straight into
/// `out` (the encoder's buffer is on the stack).
fn write_global_id<R: Row + ?Sized>(
    out: &mut Vec<u8>,
    row: &R,
    field: &ShapeField,
    columns: &[crate::GlobalIdColumn],
) -> Result<(), WriteError> {
    let plan = field
        .global_id
        .as_ref()
        .expect("a GlobalId field has a plan");
    // Every column, in the given order, before anything is written: the first
    // missing one is the error, as today.
    for (index, column) in columns.iter().enumerate() {
        read(row, field, index, &column.column)?;
    }
    out.push(b'"');
    {
        let mut encoder = EncoderWriter::new(&mut *out, &STANDARD);
        encoder
            .write_all(&plan.head)
            .expect("writing to a Vec cannot fail");
        for (key, index) in &plan.entries {
            encoder
                .write_all(key)
                .expect("writing to a Vec cannot fail");
            let value = row
                .column(columns[*index].column.as_str())
                .expect("every column was read above");
            serde_json::to_writer(&mut encoder, value).map_err(WriteError::Json)?;
        }
        encoder
            .write_all(b"}}")
            .expect("writing to a Vec cannot fail");
        encoder.finish().expect("writing to a Vec cannot fail");
    }
    out.push(b'"');
    Ok(())
}
