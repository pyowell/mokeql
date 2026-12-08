//! A connector's query response with raw leaves (ADR 0014, step 2).
//!
//! [`RawResponse`] keeps the connector's buffered body as `Bytes` and, for
//! each `RowSet`, its rows as `(column, leaf)` pairs in the connector's
//! order. A leaf is the byte range of the value in the body: validated by the
//! decode, not parsed. The writer copies a column's leaf to the response
//! untouched, so numbers and strings pass through as the connector wrote
//! them.
//!
//! A leaf can also hold a parsed [`Value`]: a response that did not come from
//! [`RawResponse::decode`] (one a pre-NDC-response plugin returned, or one
//! the raw decode refused) is made of such leaves by
//! [`RawResponse::from_rowsets`], and a remote join below a command's value
//! writes its right-hand rows into that value.
//!
//! A remote join's right-hand rows are not written into the left-hand rows:
//! they stay in their own response, in the left-hand response's side table
//! ([`Joins`], `joins.rs`).
//!
//! Ranges, not borrows: the rows are owned and `Send`, so they cross `await`s
//! in `execute` with no lifetime, and each leaf is 8 bytes of offsets into the
//! body.

use std::ops::Range;

use bytes::Bytes;
use indexmap::IndexMap;
use ndc_models::{FieldName, RowFieldValue, RowSet};
use serde::de::Error as _;
use serde_json::Value;

use crate::joins::Joins;
use crate::members::{self, Columns, Key, Scan};

/// A connector's query response: one [`RawRowSet`] per variable set, with
/// leaves into `body`, and the right-hand rows of its remote joins.
#[derive(Debug, Clone, Default)]
pub struct RawResponse {
    body: Bytes,
    rowsets: Vec<RawRowSet>,
    joins: Joins,
}

/// A `RowSet` with raw leaves.
#[derive(Debug, Clone, Default)]
pub struct RawRowSet {
    /// The aggregates, as a row whose columns are the aggregates.
    pub aggregates: Option<RawRow>,
    pub rows: Option<Vec<RawRow>>,
    /// Only set by [`RawResponse::from_rowsets`]: the raw decode refuses a
    /// `RowSet` with groups (nothing on the GraphQL path reads them).
    pub groups: Option<Vec<ndc_models::Group>>,
}

/// One row: its columns in the connector's order.
#[derive(Debug, Clone, Default)]
pub struct RawRow {
    columns: Vec<(Name, Leaf)>,
}

/// A byte range of the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    start: u32,
    len: u32,
}

impl Span {
    fn get(self, body: &[u8]) -> &[u8] {
        &body[self.start as usize..self.start as usize + self.len as usize]
    }
}

/// A column name: borrowed from the body unless it had an escape.
#[derive(Debug, Clone)]
enum Name {
    Span(Span),
    Owned(Box<str>),
}

impl Name {
    fn is(&self, body: &[u8], name: &str) -> bool {
        match self {
            Name::Span(span) => span.get(body) == name.as_bytes(),
            Name::Owned(owned) => &**owned == name,
        }
    }

    fn to_str<'a>(&'a self, body: &'a [u8]) -> &'a str {
        match self {
            // The decode borrowed it as a `str`.
            Name::Span(span) => std::str::from_utf8(span.get(body)).unwrap_or_default(),
            Name::Owned(owned) => owned,
        }
    }
}

/// A column's value.
#[derive(Debug, Clone)]
pub enum Leaf {
    /// The value's bytes in the body, as the connector wrote them.
    Raw(Span),
    /// A parsed value (a remote join's rows, or a response that was not
    /// decoded raw).
    Value(Box<Value>),
}

/// A leaf, resolved against its body.
#[derive(Debug, Clone, Copy)]
pub enum Cell<'a> {
    /// Valid JSON, as the connector wrote it.
    Raw(&'a [u8]),
    Value(&'a Value),
}

impl Cell<'_> {
    /// The value, parsed when it is raw.
    ///
    /// # Errors
    ///
    /// serde_json's, for a raw value its `Value` cannot hold: a number out of
    /// `f64`'s range, or a string with a lone surrogate escape (see
    /// [`RawResponse::decode`]).
    pub fn to_value(self) -> Result<Value, serde_json::Error> {
        match self {
            Cell::Raw(bytes) => serde_json::from_slice(bytes),
            Cell::Value(value) => Ok(value.clone()),
        }
    }
}

impl RawRow {
    /// The leaf of the column `name`. Of two columns with one name, the last
    /// (as serde_json's map, which the typed decode used, keeps the last value).
    pub fn get<'a>(&'a self, body: &'a [u8], name: &str) -> Option<Cell<'a>> {
        self.columns
            .iter()
            .rev()
            .find(|(column, _)| column.is(body, name))
            .map(|(_, leaf)| leaf.cell(body))
    }

    /// The leaf of the column `name`, to change in place.
    pub fn get_mut(&mut self, body: &[u8], name: &str) -> Option<&mut Leaf> {
        self.columns
            .iter_mut()
            .rev()
            .find(|(column, _)| column.is(body, name))
            .map(|(_, leaf)| leaf)
    }

    /// Sets the column `name` to `value`, in place if the row has it (as
    /// `IndexMap::insert`), at the end if not.
    pub fn insert(&mut self, body: &[u8], name: &str, value: Value) {
        let leaf = Leaf::Value(Box::new(value));
        match self.get_mut(body, name) {
            Some(existing) => *existing = leaf,
            None => self.columns.push((Name::Owned(name.into()), leaf)),
        }
    }

    /// The row as `ndc_models`' typed row: every leaf parsed.
    ///
    /// # Errors
    ///
    /// As [`Cell::to_value`].
    pub fn to_typed(
        &self,
        body: &[u8],
    ) -> Result<IndexMap<FieldName, RowFieldValue>, serde_json::Error> {
        let mut row = IndexMap::with_capacity(self.columns.len());
        for (name, leaf) in &self.columns {
            row.insert(
                FieldName::from(name.to_str(body)),
                RowFieldValue(leaf.cell(body).to_value()?),
            );
        }
        Ok(row)
    }

    fn from_typed<V>(row: IndexMap<FieldName, V>, value: impl Fn(V) -> Value) -> Self {
        RawRow {
            columns: row
                .into_iter()
                .map(|(name, v)| {
                    (
                        Name::Owned(name.as_str().into()),
                        Leaf::Value(Box::new(value(v))),
                    )
                })
                .collect(),
        }
    }
}

impl Leaf {
    pub fn cell<'a>(&'a self, body: &'a [u8]) -> Cell<'a> {
        match self {
            Leaf::Raw(span) => Cell::Raw(span.get(body)),
            Leaf::Value(value) => Cell::Value(value),
        }
    }
}

impl RawResponse {
    /// Decodes a connector's query response (`ndc_models::QueryResponse`,
    /// NDC v0.1 or v0.2: the rows are the same JSON) with raw leaves.
    ///
    /// A `RowSet` with groups, a member given twice, a body longer than
    /// `u32::MAX`, or one that may hold serde_json's private `RawValue` token
    /// (which serde_json 1.0.157 refuses in a `&RawValue`; `members.rs`) is
    /// refused. The caller then decodes the body typed, for the
    /// typed decode's result or its error, and uses
    /// [`RawResponse::from_rowsets`].
    ///
    /// One way looser than the typed decode: a leaf is checked as JSON, not
    /// parsed into a `Value`, so a number beyond `f64`'s range (`1e400`) or a
    /// string with a lone surrogate escape (`"\ud800"`), both valid JSON that
    /// serde_json's `Value` refuses, passes through to the response instead of
    /// failing the whole connector response. Checking for them would mean
    /// parsing every leaf, the work step 2 removes. Where such a leaf must be
    /// parsed (a join key, a global ID, JSON:API), [`Cell::to_value`] fails.
    ///
    /// # Errors
    ///
    /// When the body is not such a response, or is refused as above.
    pub fn decode(body: impl Into<Bytes>) -> Result<Self, serde_json::Error> {
        let body = body.into();
        if u32::try_from(body.len()).is_err() {
            return Err(serde_json::Error::custom(
                "response too large for raw leaves",
            ));
        }
        // Checked as UTF-8 once: the scan then reads strings as bytes
        // (`members.rs`).
        let text = std::str::from_utf8(&body).map_err(serde_json::Error::custom)?;
        if members::may_hold_raw_value_token(text.as_bytes()) {
            return Err(serde_json::Error::custom(
                "a RawValue token in the response is decoded typed",
            ));
        }
        let rowsets = decode_rowsets(text.as_bytes())?;
        Ok(RawResponse {
            body,
            rowsets,
            joins: Joins::default(),
        })
    }

    /// Typed `RowSet`s, every leaf a parsed value.
    pub fn from_rowsets(rowsets: Vec<RowSet>) -> Self {
        RawResponse {
            body: Bytes::new(),
            joins: Joins::default(),
            rowsets: rowsets
                .into_iter()
                .map(|rowset| RawRowSet {
                    aggregates: rowset
                        .aggregates
                        .map(|aggregates| RawRow::from_typed(aggregates, |value| value)),
                    rows: rowset.rows.map(|rows| {
                        rows.into_iter()
                            .map(|row| RawRow::from_typed(row, |value| value.0))
                            .collect()
                    }),
                    groups: rowset.groups,
                })
                .collect(),
        }
    }

    /// Typed `RowSet`s, every leaf parsed, and each remote join's right-hand
    /// `RowSet` written into the left-hand rows as a value, as upstream's join
    /// did (JSON:API, a mutation's response, the GraphQL frontend's
    /// differential check, and a remote join below a command's value).
    ///
    /// # Errors
    ///
    /// As [`Cell::to_value`].
    pub fn into_rowsets(self) -> Result<Vec<RowSet>, serde_json::Error> {
        self.rowsets
            .iter()
            .map(|rowset| self.typed_rowset(rowset))
            .collect()
    }

    /// One of this response's `RowSet`s typed, as [`RawResponse::into_rowsets`].
    pub(crate) fn typed_rowset(&self, rowset: &RawRowSet) -> Result<RowSet, serde_json::Error> {
        let body = &self.body;
        let mut rows = rowset
            .rows
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .map(|row| row.to_typed(body))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if let Some(rows) = rows.as_mut()
            && !self.joins.is_empty()
        {
            self.joins.apply(rows)?;
        }
        Ok(RowSet {
            aggregates: rowset
                .aggregates
                .as_ref()
                .map(|aggregates| {
                    aggregates
                        .to_typed(body)
                        .map(|row| row.into_iter().map(|(k, v)| (k, v.0)).collect())
                })
                .transpose()?,
            rows,
            groups: rowset.groups.clone(),
        })
    }

    /// The buffered body the leaves point into.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn rowsets(&self) -> &[RawRowSet] {
        &self.rowsets
    }

    /// The right-hand rows of the remote joins on these rows.
    pub fn joins(&self) -> &Joins {
        &self.joins
    }

    /// The side table, to record a remote join's right-hand rows in.
    pub fn joins_mut(&mut self) -> &mut Joins {
        &mut self.joins
    }

    /// The body and the rowsets, the rowsets to change in place.
    pub fn parts_mut(&mut self) -> (&[u8], &mut Vec<RawRowSet>) {
        (&self.body, &mut self.rowsets)
    }

    /// The rowsets, out of the response, and its body. The side table of
    /// remote joins is dropped: only a remote predicate's response is taken
    /// apart this way, and it reads only its comparison columns, never a
    /// remote relationship's.
    pub fn into_parts(self) -> (Bytes, Vec<RawRowSet>) {
        (self.body, self.rowsets)
    }
}

/// Decodes the `RowSet` a relationship's leaf holds, for its rows: `rows`
/// null (`None`) or an array of objects. An error when it is anything else
/// (not an object, `rows` some other value); the writer then reads it as a
/// value, as step 1 did. Other members are skipped unread; of two `rows`, the
/// last is read (step 1 read the column as a `Value`, whose map keeps the
/// last, and took its `rows`).
pub(crate) fn decode_relationship_rows(
    body: &[u8],
    json: &[u8],
) -> Result<Option<Vec<RawRow>>, serde_json::Error> {
    // `json` is a leaf of `body`, which `RawResponse::decode` checked as
    // UTF-8: it is read as bytes, without checking it again.
    let base = json
        .as_ptr()
        .addr()
        .checked_sub(body.as_ptr().addr())
        .filter(|base| base + json.len() <= body.len())
        .ok_or_else(|| serde_json::Error::custom("a RowSet outside the body"))?;
    members::rows_of_rowset(json, InBody { body, base })
}

// The decode: a scan of the body (`members.rs`) that finds each leaf's
// bytes as it checks them.

/// The `RowSet`s of the query response that is all of `body`.
fn decode_rowsets(body: &[u8]) -> Result<Vec<RawRowSet>, serde_json::Error> {
    let columns = InBody { body, base: 0 };
    let mut scan = Scan::new(body);
    scan.expect(b'[', "a query response was expected")?;
    let mut rowsets = Vec::with_capacity(1);
    if !scan.empty(b']') {
        loop {
            rowsets.push(decode_rowset(&mut scan, columns)?);
            if !scan.more(b']')? {
                break;
            }
        }
    }
    scan.end()?;
    Ok(rowsets)
}

/// A `RowSet`, after any whitespace: `rows` null or an array of rows,
/// `aggregates` null or a row, `groups` null; other members are checked and
/// skipped. Groups and a member given twice are refused (the typed decode,
/// serde's derive, refuses the second).
fn decode_rowset(scan: &mut Scan<'_>, columns: InBody<'_>) -> Result<RawRowSet, serde_json::Error> {
    scan.expect(b'{', "a RowSet was expected")?;
    let mut rowset = RawRowSet::default();
    let (mut rows, mut aggregates, mut groups) = (false, false, false);
    if !scan.empty(b'}') {
        loop {
            let member = scan.key()?;
            let text = scan.text();
            if member.is(text, "rows") {
                once(&mut rows)?;
                if scan.null_or(b'[')? {
                    rowset.rows = Some(scan.rows(columns)?);
                }
            } else if member.is(text, "aggregates") {
                once(&mut aggregates)?;
                if !scan.null()? {
                    rowset.aggregates = Some(scan.row(columns)?);
                }
            } else if member.is(text, "groups") {
                once(&mut groups)?;
                if !scan.null()? {
                    return Err(serde_json::Error::custom("groups are decoded typed"));
                }
            } else {
                scan.value()?;
            }
            if !scan.more(b'}')? {
                break;
            }
        }
    }
    Ok(rowset)
}

/// An error when `seen` was set already; sets it.
fn once(seen: &mut bool) -> Result<(), serde_json::Error> {
    if std::mem::replace(seen, true) {
        Err(serde_json::Error::custom("a RowSet member given twice"))
    } else {
        Ok(())
    }
}

/// Rows whose names and leaves are ranges of the body: the text being read
/// is the body from `base` on.
#[derive(Clone, Copy)]
struct InBody<'b> {
    body: &'b [u8],
    base: usize,
}

impl InBody<'_> {
    #[inline]
    #[allow(clippy::cast_possible_truncation)] // `decode` refuses a body longer than `u32::MAX`
    fn span(self, value: Range<usize>) -> Span {
        debug_assert!(
            self.base + value.end <= self.body.len(),
            "a leaf outside the body"
        );
        Span {
            start: (self.base + value.start) as u32,
            len: value.len() as u32,
        }
    }
}

impl Columns for InBody<'_> {
    type Row = RawRow;

    #[inline]
    fn row(self, capacity: usize) -> RawRow {
        RawRow {
            columns: Vec::with_capacity(capacity),
        }
    }

    #[inline]
    fn push(self, row: &mut RawRow, name: Key, value: Range<usize>) {
        let name = match name {
            Key::Plain(name) => Name::Span(self.span(name)),
            Key::Unescaped(name) => Name::Owned(name.into_boxed_str()),
        };
        row.columns.push((name, Leaf::Raw(self.span(value))));
    }
}
