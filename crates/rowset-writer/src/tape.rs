//! Step 2 prototype (ADR 0014, #83): the writer over a simd-json tape.
//!
//! simd-json decodes into a tape, a flat array of nodes (strings unescaped
//! in place in the input buffer, numbers parsed), with no allocation per row
//! or per value. It cannot pass bytes through: the input is rewritten while
//! it is decoded, so each leaf is written again, strings escaped and numbers
//! formatted by serde_json as [`crate::write`] does.
//!
//! A prototype for the benchmark only, covering the same shapes as
//! [`crate::raw`]. Relationships follow today's rules (anything but an
//! object with a `rows` array is null). Of two columns with the same name
//! the first is read (`serde_json`'s map keeps the last).

use simd_json::{Node, StaticNode};

use crate::error::WriteError;
use crate::shape::{Cardinality, FieldSource, OutputShape, RootShape, ShapeField};

/// One value of the tape: its first node and every node below it.
type TapeValue<'t, 'i> = &'t [Node<'i>];

/// Decodes the connector's `body` into a simd-json tape (rewriting it in
/// place) and writes the response for `root` from the tape.
///
/// # Errors
///
/// A [`WriteError::BadNdcResponse`] when `body` is not JSON, otherwise as
/// [`write_tape`].
pub fn decode_and_write(
    out: &mut Vec<u8>,
    body: &mut [u8],
    root: &RootShape,
) -> Result<(), WriteError> {
    let tape = simd_json::to_tape(body)
        .map_err(|error| WriteError::bad(format!("Unable to parse RowSet: {error}")))?;
    write_tape(out, &tape.0, root)
}

/// Writes the response for `root` from a simd-json tape of the connector's
/// body.
///
/// # Errors
///
/// As [`crate::write`], plus a [`WriteError::BadNdcResponse`] for a shape the
/// prototype does not cover.
pub fn write_tape(
    out: &mut Vec<u8>,
    tape: &[Node<'_>],
    root: &RootShape,
) -> Result<(), WriteError> {
    let rowset = elements(tape)
        .and_then(|mut rowsets| rowsets.next())
        .ok_or_else(|| WriteError::bad("missing rowset"))?;
    match root {
        RootShape::Rows { shape, cardinality } => {
            let rows = member(rowset, "rows");
            write_rows(out, rows, shape, *cardinality)
        }
        RootShape::Aggregates(_) | RootShape::Groups(_) | RootShape::Command { .. } => {
            Err(unsupported("this root"))
        }
    }
}

fn unsupported(what: &str) -> WriteError {
    WriteError::bad(format!("tape prototype: {what} is not covered"))
}

/// The number of nodes of the value that starts at `nodes[0]`.
fn node_count(nodes: &[Node<'_>]) -> usize {
    match nodes.first() {
        Some(Node::Object { count, .. } | Node::Array { count, .. }) => count + 1,
        _ => 1,
    }
}

/// The elements of an array, or `None` if `value` is not one.
fn elements<'t, 'i>(value: TapeValue<'t, 'i>) -> Option<impl Iterator<Item = TapeValue<'t, 'i>>> {
    let Some(&Node::Array { len, .. }) = value.first() else {
        return None;
    };
    let mut rest = &value[1..];
    Some((0..len).map(move |_| {
        let (element, tail) = rest.split_at(node_count(rest));
        rest = tail;
        element
    }))
}

/// The value of `key` in an object, or `None` if `value` is not an object or
/// has no such key.
fn member<'t, 'i>(value: TapeValue<'t, 'i>, key: &str) -> Option<TapeValue<'t, 'i>> {
    let Some(&Node::Object { len, .. }) = value.first() else {
        return None;
    };
    let mut index = 1;
    for _ in 0..len {
        let Node::String(name) = value[index] else {
            return None;
        };
        index += 1;
        let end = index + node_count(&value[index..]);
        if name == key {
            return Some(&value[index..end]);
        }
        index = end;
    }
    None
}

fn write_rows(
    out: &mut Vec<u8>,
    rows: Option<TapeValue<'_, '_>>,
    shape: &OutputShape,
    cardinality: Cardinality,
) -> Result<(), WriteError> {
    let Some(mut rows) = rows.and_then(elements) else {
        out.extend_from_slice(b"null");
        return Ok(());
    };
    match cardinality {
        Cardinality::Many => {
            out.push(b'[');
            for (index, row) in rows.enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_object(out, row, shape)?;
            }
            out.push(b']');
            Ok(())
        }
        Cardinality::One => {
            if let Some(row) = rows.next() {
                write_object(out, row, shape)
            } else {
                out.extend_from_slice(b"null");
                Ok(())
            }
        }
    }
}

fn write_object(
    out: &mut Vec<u8>,
    row: TapeValue<'_, '_>,
    shape: &OutputShape,
) -> Result<(), WriteError> {
    let fields = shape.shape_fields();
    if fields.is_empty() {
        out.extend_from_slice(b"{}");
        return Ok(());
    }
    for field in fields {
        out.extend_from_slice(&field.prefix);
        match &field.source {
            FieldSource::Constant(_) => out.extend_from_slice(&field.constant),
            FieldSource::Column(column) => write_value(out, read(row, field, column)?)?,
            FieldSource::Nested { column, shape, .. } => {
                let value = read(row, field, column)?;
                if shape.is_empty() || matches!(value[0], Node::Static(StaticNode::Null)) {
                    write_value(out, value)?;
                } else {
                    return Err(unsupported("a nested value with a selection"));
                }
            }
            FieldSource::Relationship {
                column,
                shape,
                cardinality,
            } => {
                let value = read(row, field, column)?;
                write_rows(out, member(value, "rows"), shape, *cardinality)?;
            }
            FieldSource::GlobalId { .. }
            | FieldSource::Aggregates { .. }
            | FieldSource::Command { .. } => return Err(unsupported("this field")),
        }
    }
    out.push(b'}');
    Ok(())
}

/// The value of `column`, or today's "missing field" error.
fn read<'t, 'i>(
    row: TapeValue<'t, 'i>,
    field: &ShapeField,
    column: &ndc_models::FieldName,
) -> Result<TapeValue<'t, 'i>, WriteError> {
    if field.taken[0] {
        return Err(WriteError::missing_field(column.as_str()));
    }
    member(row, column.as_str()).ok_or_else(|| WriteError::missing_field(column.as_str()))
}

/// A value as JSON: strings and numbers written by serde_json, as
/// [`crate::write`] writes a `serde_json::Value`.
fn write_value(out: &mut Vec<u8>, value: TapeValue<'_, '_>) -> Result<(), WriteError> {
    match value[0] {
        Node::String(string) => serde_json::to_writer(&mut *out, string).map_err(WriteError::Json),
        Node::Static(StaticNode::Null) => {
            out.extend_from_slice(b"null");
            Ok(())
        }
        Node::Static(StaticNode::Bool(boolean)) => {
            out.extend_from_slice(if boolean { b"true" } else { b"false" });
            Ok(())
        }
        Node::Static(StaticNode::I64(number)) => {
            serde_json::to_writer(&mut *out, &number).map_err(WriteError::Json)
        }
        Node::Static(StaticNode::U64(number)) => {
            serde_json::to_writer(&mut *out, &number).map_err(WriteError::Json)
        }
        Node::Static(StaticNode::F64(number)) => {
            serde_json::to_writer(&mut *out, &number).map_err(WriteError::Json)
        }
        Node::Array { .. } => {
            out.push(b'[');
            for (index, element) in elements(value).into_iter().flatten().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_value(out, element)?;
            }
            out.push(b']');
            Ok(())
        }
        Node::Object { len, .. } => {
            out.push(b'{');
            let mut index = 1;
            for position in 0..len {
                if position > 0 {
                    out.push(b',');
                }
                let Node::String(key) = value[index] else {
                    return Err(WriteError::bad(
                        "tape prototype: an object key is not a string",
                    ));
                };
                serde_json::to_writer(&mut *out, key).map_err(WriteError::Json)?;
                out.push(b':');
                index += 1;
                let end = index + node_count(&value[index..]);
                write_value(out, &value[index..end])?;
                index = end;
            }
            out.push(b'}');
            Ok(())
        }
    }
}
