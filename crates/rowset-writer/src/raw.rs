//! Step 2 prototype (ADR 0014, #83): rows whose column values are raw leaves,
//! and the writer's raw-row path.
//!
//! A raw leaf is a column value as the connector wrote it: its bytes,
//! validated by the decoder but not parsed. The raw-row path copies a
//! column's leaf to the response untouched, and decodes a relationship's
//! leaf into raw rows when it reaches it (one more validation pass over those
//! bytes, no `serde_json::Value`).
//!
//! The leaf type is the decoder's: the value's text borrowed from the
//! buffered body, the same copied out (owned, one allocation per value), or
//! sonic-rs's `LazyValue`. The benches implement [`Decoder`] for each. The
//! first two were `&RawValue` and `Box<RawValue>` read through serde; since
//! serde_json 1.0.157 checks a `&RawValue` twice, they are read by
//! [`decode`], whose scan checks each value once and finds its bytes as it
//! does (#152).
//!
//! A prototype for the benchmark only. It covers what the benchmark's inputs
//! need, a root of rows with columns, constants, relationships and nested
//! values without a selection, and refuses any other shape with an error. It
//! differs from [`crate::write`] in two ways #88 would have to settle: a
//! relationship value that is not an object, `null` or a `RowSet` is an
//! error here (today it is written as null), and of two columns with the
//! same name the first is read (`serde_json`'s map keeps the last).

use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Range;

use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};

use crate::error::WriteError;
use crate::members::{self, Columns, Key as Member};
use crate::shape::{Cardinality, FieldSource, OutputShape, RootShape, ShapeField};

/// A column value as the connector wrote it.
pub trait Leaf {
    /// The value's JSON bytes, untouched.
    fn raw(&self) -> &[u8];
}

/// A leaf made from its text, for the one-pass decode ([`decode`],
/// [`decode_rowset`]): each value is checked once and its bytes found as it
/// is (`members.rs`, #152).
pub trait FromText<'a> {
    fn from_text(text: &'a str) -> Self;
}

/// The one-pass decode of a query response into raw rows: each value
/// checked once, its bytes found as it is. Each `RowSet`'s `rows` only, as
/// the serde decode below.
///
/// # Errors
///
/// When `json` is not a query response, or may hold serde_json's private
/// `RawValue` token.
pub fn decode<'a, L: FromText<'a>>(
    json: &'a [u8],
) -> Result<Vec<RawRowSet<'a, L>>, serde_json::Error> {
    let text =
        std::str::from_utf8(json).map_err(<serde_json::Error as serde::de::Error>::custom)?;
    if members::may_hold_raw_value_token(json) {
        return Err(<serde_json::Error as serde::de::Error>::custom(
            "a RawValue token in the response",
        ));
    }
    Ok(members::rows_of_response(
        json,
        LeafColumns {
            text,
            leaf: PhantomData,
        },
    )?
    .into_iter()
    .map(|rows| RawRowSet { rows })
    .collect())
}

/// [`decode`] for one `RowSet` (a relationship's value).
///
/// # Errors
///
/// When `json` is not a `RowSet`.
pub fn decode_rowset<'a, L: FromText<'a>>(
    json: &'a [u8],
) -> Result<RawRowSet<'a, L>, serde_json::Error> {
    let text =
        std::str::from_utf8(json).map_err(<serde_json::Error as serde::de::Error>::custom)?;
    Ok(RawRowSet {
        rows: members::rows_of_rowset(
            json,
            LeafColumns {
                text,
                leaf: PhantomData,
            },
        )?,
    })
}

/// Rows whose leaves are `L`s, made from the text's ranges.
struct LeafColumns<'de, L> {
    text: &'de str,
    leaf: PhantomData<fn() -> L>,
}

impl<L> Clone for LeafColumns<'_, L> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<L> Copy for LeafColumns<'_, L> {}

impl<'de, L: FromText<'de>> Columns for LeafColumns<'de, L> {
    type Row = RawRow<'de, L>;

    #[inline]
    fn row(self, capacity: usize) -> Self::Row {
        RawRow {
            columns: Vec::with_capacity(capacity),
        }
    }

    /// The ranges start and end next to ASCII bytes (quotes, brackets,
    /// digits, letters), so they are on the text's character boundaries.
    #[inline]
    fn push(self, row: &mut Self::Row, name: Member, value: Range<usize>) {
        let name = match name {
            Member::Plain(name) => Cow::Borrowed(&self.text[name]),
            Member::Unescaped(name) => Cow::Owned(name),
        };
        row.columns.push((name, L::from_text(&self.text[value])));
    }
}

/// A JSON library's raw-leaf decode: how a relationship's leaf becomes raw
/// rows.
pub trait Decoder {
    /// The leaf of rows decoded from bytes that live for `'a`.
    type Leaf<'a>: Leaf;

    /// Decodes one `RowSet` (a relationship's value) from `json`.
    ///
    /// # Errors
    ///
    /// The library's message, when `json` is not a `RowSet`.
    fn rowset(json: &[u8]) -> Result<RawRowSet<'_, Self::Leaf<'_>>, String>;
}

/// A `RowSet` with raw leaves: its rows. Every other member (`aggregates`,
/// `groups`) is skipped unread, as the writer ignores it for a relationship
/// (the prototype refuses an aggregates root).
#[derive(Debug)]
pub struct RawRowSet<'a, L> {
    pub rows: Option<Vec<RawRow<'a, L>>>,
}

/// One row: its columns in the connector's order, each name borrowed from
/// the body unless it had an escape.
#[derive(Debug)]
pub struct RawRow<'a, L> {
    columns: Vec<(Cow<'a, str>, L)>,
}

impl<L> RawRow<'_, L> {
    /// The leaf of the column `name`.
    pub fn column(&self, name: &str) -> Option<&L> {
        self.columns
            .iter()
            .find(|(column, _)| column == name)
            .map(|(_, leaf)| leaf)
    }
}

/// Writes the response for `root` from raw rows: the raw-row path of
/// [`crate::write`], for the shapes the prototype covers.
///
/// # Errors
///
/// As [`crate::write`], plus a [`WriteError::BadNdcResponse`] for a shape the
/// prototype does not cover.
pub fn write_raw<'a, D: Decoder>(
    out: &mut Vec<u8>,
    rowsets: &[RawRowSet<'a, D::Leaf<'a>>],
    root: &RootShape,
) -> Result<(), WriteError> {
    let rowset = rowsets
        .first()
        .ok_or_else(|| WriteError::bad("missing rowset"))?;
    match root {
        RootShape::Rows { shape, cardinality } => {
            write_rows::<D>(out, rowset.rows.as_deref(), shape, *cardinality)
        }
        RootShape::Aggregates(_) | RootShape::Groups(_) | RootShape::Command { .. } => {
            Err(unsupported("this root"))
        }
    }
}

fn unsupported(what: &str) -> WriteError {
    WriteError::bad(format!("raw-leaf prototype: {what} is not covered"))
}

fn write_rows<'a, D: Decoder>(
    out: &mut Vec<u8>,
    rows: Option<&[RawRow<'a, D::Leaf<'a>>]>,
    shape: &OutputShape,
    cardinality: Cardinality,
) -> Result<(), WriteError> {
    match (rows, cardinality) {
        (Some(rows), Cardinality::Many) => {
            out.push(b'[');
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_object::<D>(out, row, shape)?;
            }
            out.push(b']');
            Ok(())
        }
        (Some([row, ..]), Cardinality::One) => write_object::<D>(out, row, shape),
        (None, _) | (Some([]), Cardinality::One) => {
            out.extend_from_slice(b"null");
            Ok(())
        }
    }
}

fn write_object<'a, D: Decoder>(
    out: &mut Vec<u8>,
    row: &RawRow<'a, D::Leaf<'a>>,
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
            FieldSource::Column(column) => out.extend_from_slice(read(row, field, column)?.raw()),
            FieldSource::Nested { column, shape, .. } => {
                let raw = read(row, field, column)?.raw();
                if shape.is_empty() || raw == b"null" {
                    out.extend_from_slice(raw);
                } else {
                    return Err(unsupported("a nested value with a selection"));
                }
            }
            FieldSource::Relationship {
                column,
                shape,
                cardinality,
            } => {
                let raw = read(row, field, column)?.raw();
                if raw == b"null" {
                    out.extend_from_slice(b"null");
                } else {
                    let rowset = D::rowset(raw).map_err(|error| {
                        WriteError::bad(format!("Unable to parse RowSet: {error}"))
                    })?;
                    write_rows::<D>(out, rowset.rows.as_deref(), shape, *cardinality)?;
                }
            }
            FieldSource::GlobalId { .. }
            | FieldSource::Aggregates { .. }
            | FieldSource::Command { .. } => return Err(unsupported("this field")),
        }
    }
    out.push(b'}');
    Ok(())
}

/// The leaf of `column`, or today's "missing field" error (a column an
/// earlier field of the object read counts as missing, as in [`crate::write`]).
fn read<'r, L>(
    row: &'r RawRow<'_, L>,
    field: &ShapeField,
    column: &ndc_models::FieldName,
) -> Result<&'r L, WriteError> {
    if field.taken[0] {
        return Err(WriteError::missing_field(column.as_str()));
    }
    row.column(column.as_str())
        .ok_or_else(|| WriteError::missing_field(column.as_str()))
}

// Decoding, through serde, so that every library with a serde deserializer
// and a raw value type can fill the same rows.

/// A column name, borrowed when the body has it without escapes.
struct Key<'a>(Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for Key<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = Key<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a column name")
            }
            fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E> {
                Ok(Key(Cow::Borrowed(value)))
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(Key(Cow::Owned(value.to_owned())))
            }
            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(Key(Cow::Owned(value)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

impl<'de: 'a, 'a, L: Deserialize<'de>> Deserialize<'de> for RawRow<'a, L> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RowVisitor<'a, L>(PhantomData<(Cow<'a, str>, L)>);
        impl<'de: 'a, 'a, L: Deserialize<'de>> Visitor<'de> for RowVisitor<'a, L> {
            type Value = RawRow<'a, L>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a row")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                // A `Track` row has 9 columns: one allocation for most rows.
                let mut columns = Vec::with_capacity(map.size_hint().unwrap_or(16));
                while let Some(Key(name)) = map.next_key::<Key<'a>>()? {
                    columns.push((name, map.next_value::<L>()?));
                }
                Ok(RawRow { columns })
            }
        }
        deserializer.deserialize_map(RowVisitor(PhantomData))
    }
}

impl<'de: 'a, 'a, L: Deserialize<'de>> Deserialize<'de> for RawRowSet<'a, L> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RowSetVisitor<'a, L>(PhantomData<(Cow<'a, str>, L)>);
        impl<'de: 'a, 'a, L: Deserialize<'de>> Visitor<'de> for RowSetVisitor<'a, L> {
            type Value = RawRowSet<'a, L>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a RowSet")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut rowset = RawRowSet { rows: None };
                while let Some(Key(name)) = map.next_key::<Key<'de>>()? {
                    match &*name {
                        "rows" => rowset.rows = map.next_value()?,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(rowset)
            }
        }
        deserializer.deserialize_map(RowSetVisitor(PhantomData))
    }
}
