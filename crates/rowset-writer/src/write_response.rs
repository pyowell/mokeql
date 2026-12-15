//! The writer's raw-row path (ADR 0014, step 2): a [`RawResponse`] in, bytes
//! out.
//!
//! What passes through, copied from the connector's bytes: a column's value,
//! a nested value with no selection (or null), an aggregate's value at the
//! root, and a root command's value when it has no selection and no response
//! config. A relationship's leaf is decoded into raw rows when the writer
//! reaches it, so its columns pass through too.
//!
//! What does not: `__typename` (a constant of the shape), global IDs (their
//! columns are parsed first, so one ID does not depend on how the connector
//! spelled a number), nested values with a selection, a relationship's
//! aggregates, relationships to commands, commands with a response config,
//! and anything the raw decode of a relationship refuses. Those columns are
//! parsed into `Value`s and written by step 1's code, so the output and the
//! error text are step 1's.
//!
//! A remote relationship's rows come from the response's side table of
//! remote joins (`joins.rs`), not from its row: where the shape reaches a
//! column the table has a remote join at, the row's join columns are looked
//! up, and the right-hand rows are written from the right-hand response, raw
//! like any other rows. Below a local relationship with joins in its rows, the
//! table's level for that relationship goes down with its rows. A joined
//! column the writer cannot write that way (a remote relationship to a
//! command, a nested field with joins below) is put together as upstream's
//! join wrote it into the row, and written by step 1's code.

use std::borrow::Cow;

use serde_json::Value;
use serde_json::value::RawValue;

use crate::COMMAND_VALUE_COLUMN;
use crate::error::WriteError;
use crate::joins::{Joined, Joins, NO_JOINS, RemoteRows, join_nested, join_relationship};
use crate::row::Row;
use crate::rows::{Cell, RawResponse, RawRow, decode_relationship_rows};
use crate::shape::{
    AggregateField, AggregateShape, Cardinality, CommandShape, FieldSource, OutputShape,
    ResponseConfig, RootShape, ShapeField,
};
use crate::write::{
    INITIAL_CAPACITY, ROW_CAPACITY, Written, null_aggregates, single_command_row,
    split_response_headers, write_command_value, write_field, write_groups, write_value,
};

/// Writes the response for `root` from the connector's raw response (only its
/// first `RowSet` is read) into a buffer of its own: [`crate::write_raw`] for
/// raw rows.
///
/// # Errors
///
/// As [`crate::write`].
pub fn write_response(
    response: &RawResponse,
    root: &RootShape,
) -> Result<(Box<RawValue>, Written), WriteError> {
    let rows = response
        .rowsets()
        .first()
        .and_then(|rowset| rowset.rows.as_ref())
        .map_or(0, Vec::len);
    let mut out = Vec::with_capacity(INITIAL_CAPACITY + ROW_CAPACITY * rows);
    let written = write_response_to(&mut out, response, root)?;
    Ok((crate::raw_value::into_raw_value(out), written))
}

/// [`write_response`] to the end of `out`.
///
/// # Errors
///
/// As [`crate::write`]; `out` then holds a partial value.
pub fn write_response_to(
    out: &mut Vec<u8>,
    response: &RawResponse,
    root: &RootShape,
) -> Result<Written, WriteError> {
    let body = response.body();
    let rowset = response
        .rowsets()
        .first()
        .ok_or_else(|| WriteError::bad("missing rowset"))?;
    match root {
        RootShape::Rows { shape, cardinality } => {
            write_rows(
                out,
                body,
                rowset.rows.as_deref(),
                shape,
                *cardinality,
                None,
                response.joins(),
            )?;
            Ok(Written::default())
        }
        RootShape::Aggregates(shape) => {
            let aggregates = rowset.aggregates.as_ref().ok_or_else(null_aggregates)?;
            write_aggregates(out, body, aggregates, shape)?;
            Ok(Written::default())
        }
        RootShape::Groups(shape) => {
            write_groups(out, rowset.groups.as_deref(), shape)?;
            Ok(Written::default())
        }
        RootShape::Command {
            command,
            response_config,
        } => write_command(
            out,
            body,
            rowset.rows.as_deref(),
            command,
            response_config.as_ref(),
        ),
    }
}

/// `joins` is the side table's level for these rows: the remote joins in
/// them, and below their local relationships.
fn write_rows(
    out: &mut Vec<u8>,
    body: &[u8],
    rows: Option<&[RawRow]>,
    shape: &OutputShape,
    cardinality: Cardinality,
    config: Option<&ResponseConfig>,
    joins: &Joins,
) -> Result<(), WriteError> {
    match (rows, cardinality) {
        (Some(rows), Cardinality::Many) => {
            out.push(b'[');
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_object(out, body, row, shape, config, joins)?;
            }
            out.push(b']');
            Ok(())
        }
        (Some([row, ..]), Cardinality::One) => write_object(out, body, row, shape, config, joins),
        (None, _) | (Some([]), Cardinality::One) => {
            out.extend_from_slice(b"null");
            Ok(())
        }
    }
}

/// Project one model row with the same shape and remote joins as a complete
/// response. Snapshot staging can release the projected row after each append.
pub fn write_response_row(
    out: &mut Vec<u8>,
    response: &RawResponse,
    root: &RootShape,
    index: usize,
) -> Result<(), WriteError> {
    let RootShape::Rows {
        shape,
        cardinality: Cardinality::Many,
    } = root
    else {
        return Err(WriteError::bad("expected model rows"));
    };
    let row = response
        .rowsets()
        .first()
        .and_then(|s| s.rows.as_ref())
        .and_then(|rows| rows.get(index))
        .ok_or_else(|| WriteError::bad("missing row"))?;
    write_object(out, response.body(), row, shape, None, response.joins())
}

fn write_object(
    out: &mut Vec<u8>,
    body: &[u8],
    row: &RawRow,
    shape: &OutputShape,
    config: Option<&ResponseConfig>,
    joins: &Joins,
) -> Result<(), WriteError> {
    let fields = shape.shape_fields();
    if fields.is_empty() {
        out.extend_from_slice(b"{}");
        return Ok(());
    }
    for field in fields {
        out.extend_from_slice(&field.prefix);
        let joined = if joins.is_empty() {
            None
        } else {
            field
                .source
                .column()
                .and_then(|column| Some((column, joins.get(column.as_str())?)))
        };
        match joined {
            Some((column, joined)) => {
                write_joined_field(out, body, row, field, column, joined, config)?;
            }
            None => write_raw_field(out, body, row, field, config)?,
        }
    }
    out.push(b'}');
    Ok(())
}

/// A field whose column the side table has a join at: a remote
/// relationship's rows, looked up by the row's join columns, or a local
/// relationship whose rows have remote joins below.
fn write_joined_field(
    out: &mut Vec<u8>,
    body: &[u8],
    row: &RawRow,
    field: &ShapeField,
    column: &ndc_models::FieldName,
    joined: &Joined,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    // A column an earlier field already read is missing, as when the join
    // wrote it into the row.
    if field.taken[0] {
        return Err(WriteError::missing_field(column.as_str()));
    }
    match (joined, &field.source) {
        (
            Joined::Remote(remote),
            FieldSource::Relationship {
                shape, cardinality, ..
            },
        ) => {
            let key = join_key(remote, body, row)?;
            // No rows for the key: null, as upstream's join wrote it.
            let Some(rowset) = remote.rowset(&key) else {
                out.extend_from_slice(b"null");
                return Ok(());
            };
            let response = remote.response();
            return write_rows(
                out,
                response.body(),
                rowset.rows.as_deref(),
                shape,
                *cardinality,
                config,
                response.joins(),
            );
        }
        (
            Joined::Relationship(inner),
            FieldSource::Relationship {
                shape, cardinality, ..
            },
        ) => {
            if let Cell::Raw(bytes) = read(body, row, field, column)?
                && let Ok(rows) = decode_relationship_rows(body, bytes)
            {
                return write_rows(
                    out,
                    body,
                    rows.as_deref(),
                    shape,
                    *cardinality,
                    config,
                    inner,
                );
            }
        }
        _ => {}
    }
    // Anything else: the column as upstream's join wrote it into the row,
    // through step 1's code.
    let value = match joined {
        Joined::Remote(remote) => remote
            .value(&join_key(remote, body, row)?)
            .map_err(WriteError::Json)?,
        Joined::Relationship(inner) | Joined::Nested(inner) => {
            let mut value = read(body, row, field, column)?
                .to_value()
                .map_err(WriteError::Json)?;
            let join_below = match joined {
                Joined::Nested(_) => join_nested,
                _ => join_relationship,
            };
            join_below(inner, &mut value).map_err(WriteError::Json)?;
            value
        }
    };
    let parsed = Parsed {
        columns: vec![(column.as_str(), Cow::Owned(value))],
    };
    write_field(out, &parsed, field, config)
}

/// A row's key into a remote join's rows: its join columns' values, null for
/// a column it does not have, as the join's variable set was made.
fn join_key(remote: &RemoteRows, body: &[u8], row: &RawRow) -> Result<Vec<Value>, WriteError> {
    remote
        .key_columns()
        .iter()
        .map(|column| match row.get(body, column) {
            Some(cell) => cell.to_value().map_err(WriteError::Json),
            None => Ok(Value::Null),
        })
        .collect()
}

fn write_raw_field(
    out: &mut Vec<u8>,
    body: &[u8],
    row: &RawRow,
    field: &ShapeField,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    match &field.source {
        FieldSource::Constant(_) => {
            out.extend_from_slice(&field.constant);
            return Ok(());
        }
        FieldSource::Column(column) => return write_cell(out, read(body, row, field, column)?),
        FieldSource::Nested { column, shape, .. } => {
            if let Cell::Raw(bytes) = read(body, row, field, column)?
                && (shape.is_empty() || bytes == b"null")
            {
                out.extend_from_slice(bytes);
                return Ok(());
            }
        }
        FieldSource::Relationship {
            column,
            shape,
            cardinality,
        } => {
            if let Cell::Raw(bytes) = read(body, row, field, column)? {
                if bytes == b"null" {
                    out.extend_from_slice(b"null");
                    return Ok(());
                }
                if let Ok(rows) = decode_relationship_rows(body, bytes) {
                    return write_rows(
                        out,
                        body,
                        rows.as_deref(),
                        shape,
                        *cardinality,
                        config,
                        &NO_JOINS,
                    );
                }
            }
        }
        FieldSource::GlobalId { .. }
        | FieldSource::Aggregates { .. }
        | FieldSource::Command { .. } => {}
    }
    write_parsed_field(out, body, row, field, config)
}

/// The leaf of `column`, or today's "missing field" error (see
/// `ShapeField::taken`).
fn read<'a>(
    body: &'a [u8],
    row: &'a RawRow,
    field: &ShapeField,
    column: &ndc_models::FieldName,
) -> Result<Cell<'a>, WriteError> {
    if field.taken[0] {
        return Err(WriteError::missing_field(column.as_str()));
    }
    row.get(body, column.as_str())
        .ok_or_else(|| WriteError::missing_field(column.as_str()))
}

fn write_cell(out: &mut Vec<u8>, cell: Cell<'_>) -> Result<(), WriteError> {
    match cell {
        Cell::Raw(bytes) => {
            out.extend_from_slice(bytes);
            Ok(())
        }
        Cell::Value(value) => write_value(out, value),
    }
}

/// The columns `field` reads, parsed, as a row step 1's code reads.
struct Parsed<'a> {
    columns: Vec<(&'a str, Cow<'a, Value>)>,
}

impl Row for Parsed<'_> {
    fn column(&self, name: &str) -> Option<&Value> {
        self.columns
            .iter()
            .find(|(column, _)| *column == name)
            .map(|(_, value)| &**value)
    }
}

/// Writes `field` with step 1's code, from its columns parsed. A column the
/// row does not have stays missing, for step 1's error.
fn write_parsed_field<'a>(
    out: &mut Vec<u8>,
    body: &'a [u8],
    row: &'a RawRow,
    field: &'a ShapeField,
    config: Option<&ResponseConfig>,
) -> Result<(), WriteError> {
    let mut parsed = Parsed {
        columns: Vec::new(),
    };
    let mut add = |name: &'a ndc_models::FieldName| -> Result<(), WriteError> {
        if let Some(cell) = row.get(body, name.as_str()) {
            let value = match cell {
                Cell::Raw(bytes) => {
                    Cow::Owned(serde_json::from_slice(bytes).map_err(WriteError::Json)?)
                }
                Cell::Value(value) => Cow::Borrowed(value),
            };
            parsed.columns.push((name.as_str(), value));
        }
        Ok(())
    };
    match &field.source {
        FieldSource::Constant(_) => {}
        FieldSource::GlobalId { columns, .. } => {
            for column in columns {
                add(&column.column)?;
            }
        }
        FieldSource::Column(column)
        | FieldSource::Nested { column, .. }
        | FieldSource::Relationship { column, .. }
        | FieldSource::Aggregates { column, .. }
        | FieldSource::Command { column, .. } => add(column)?,
    }
    write_field(out, &parsed, field, config)
}

/// A root of aggregates: each aggregate's value passes through.
fn write_aggregates(
    out: &mut Vec<u8>,
    body: &[u8],
    aggregates: &RawRow,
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
                let cell = (!field.taken)
                    .then(|| aggregates.get(body, name.as_str()))
                    .flatten()
                    .ok_or_else(|| WriteError::bad(format!("missing aggregate field: {name}")))?;
                write_cell(out, cell)?;
            }
            AggregateField::Object(inner) => write_aggregates(out, body, aggregates, inner)?,
        }
    }
    out.push(b'}');
    Ok(())
}

/// A root command's value. It passes through when there is nothing to take
/// out of it (no response config) and no selection to write it through.
fn write_command(
    out: &mut Vec<u8>,
    body: &[u8],
    rows: Option<&[RawRow]>,
    command: &CommandShape,
    config: Option<&ResponseConfig>,
) -> Result<Written, WriteError> {
    let Some(row) = single_command_row(rows, command)? else {
        out.extend_from_slice(b"null");
        return Ok(Written::default());
    };
    let cell = row
        .get(body, COMMAND_VALUE_COLUMN)
        .ok_or_else(|| WriteError::missing_field(COMMAND_VALUE_COLUMN))?;
    if let (Cell::Raw(bytes), None, true) = (cell, config, command.shape.is_empty()) {
        out.extend_from_slice(bytes);
        return Ok(Written::default());
    }
    let parsed;
    let value = match cell {
        Cell::Raw(bytes) => {
            parsed = serde_json::from_slice::<Value>(bytes).map_err(WriteError::Json)?;
            &parsed
        }
        Cell::Value(value) => value,
    };
    let (response_headers, value) = split_response_headers(value, config)?;
    write_command_value(out, value, command, config)?;
    Ok(Written { response_headers })
}
