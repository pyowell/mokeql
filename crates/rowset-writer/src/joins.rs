//! Remote joins' right-hand rows, kept beside the left-hand rows (ADR 0014
//! step 2, ticket #89).
//!
//! A remote join no longer writes each right-hand `RowSet` into the left-hand
//! rows as a value. `execute` hands the right-hand response, still with raw
//! leaves and with the joins of its own sub-tree, to the left-hand
//! [`RawResponse`] as a side table: [`Joins`], a tree that mirrors the join
//! locations (the local relationships and nested fields a join sits below,
//! by column), with a [`RemoteRows`] at each remote relationship's column,
//! keyed by the join's variable set.
//!
//! The writer reads a remote relationship's rows from that table where the
//! output shape reaches the relationship's column: it reads the row's join
//! columns, looks their values up, and writes the right-hand rows straight
//! from the right-hand body. Nothing is parsed or rewritten in the left-hand
//! rows, at the top level or below it.
//!
//! Callers that need the old form (JSON:API, a mutation's typed response, the
//! differential check of the GraphQL frontend) get it from
//! [`RawResponse::into_rowsets`], which puts each right-hand `RowSet` into the
//! left-hand rows as upstream's join did, value for value.

use std::collections::HashMap;
use std::sync::OnceLock;

use indexmap::IndexMap;
use ndc_models::{FieldName, RowFieldValue, RowSet};
use serde_json::Value;

use crate::rows::{RawResponse, RawRowSet};

/// The joins at one level of a response's rows: by column, a remote
/// relationship's rows, or the joins below a local relationship or a nested
/// field. Empty when the rows have no remote joins.
#[derive(Debug, Clone, Default)]
pub struct Joins {
    at: Vec<(Box<str>, Joined)>,
}

/// What a join location's column is above the remote relationship: upstream's
/// `LocationKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Through {
    /// A local relationship: the column holds a `RowSet` (`{"rows": [...]}`).
    Relationship,
    /// A nested object or array of objects.
    Nested,
}

#[derive(Debug, Clone)]
pub(crate) enum Joined {
    /// A local relationship with joins below, in its rows.
    Relationship(Joins),
    /// A nested object or array field with joins below, in its objects.
    Nested(Joins),
    /// A remote relationship's rows.
    Remote(RemoteRows),
}

/// One remote join's right-hand response, by variable set.
#[derive(Debug, Clone)]
pub struct RemoteRows {
    /// The left-hand columns whose values make a row's key, in key order.
    key_columns: Box<[Box<str>]>,
    /// The index of each key's `RowSet` in `response`.
    by_key: HashMap<Vec<Value>, usize>,
    /// The right-hand response, with the joins of its own sub-tree.
    response: RawResponse,
    /// Each `RowSet` as upstream's join wrote it into a row, made the first
    /// time the old form is asked for (`into_rowsets`, or a joined column the
    /// writer cannot write from the rows), then copied per row.
    values: OnceLock<Vec<Value>>,
}

/// The empty table, for rows with no joins.
pub(crate) static NO_JOINS: Joins = Joins { at: Vec::new() };

impl Joins {
    /// Whether no remote join is recorded.
    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }

    /// Records a remote join's right-hand rows under `column`, in the rows
    /// reached through `path` (the local relationships and nested fields
    /// above it, outermost first). A join already recorded at that column is
    /// replaced, as a value written into a row replaced the column.
    pub fn insert(&mut self, path: &[(&str, Through)], column: &str, rows: RemoteRows) {
        let mut level = self;
        for (step, through) in path {
            let position = level.at.iter().position(|(name, joined)| {
                &**name == *step
                    && matches!(
                        (joined, through),
                        (Joined::Relationship(_), Through::Relationship)
                            | (Joined::Nested(_), Through::Nested)
                    )
            });
            let position = position.unwrap_or_else(|| {
                let inner = Joins::default();
                level.at.push((
                    (*step).into(),
                    match through {
                        Through::Relationship => Joined::Relationship(inner),
                        Through::Nested => Joined::Nested(inner),
                    },
                ));
                level.at.len() - 1
            });
            level = match &mut level.at[position].1 {
                Joined::Relationship(inner) | Joined::Nested(inner) => inner,
                Joined::Remote(_) => unreachable!("found by its kind above"),
            };
        }
        match level
            .at
            .iter_mut()
            .find(|(name, joined)| &**name == column && matches!(joined, Joined::Remote(_)))
        {
            Some((_, joined)) => *joined = Joined::Remote(rows),
            None => level.at.push((column.into(), Joined::Remote(rows))),
        }
    }

    /// What is joined at `column`, if anything.
    pub(crate) fn get(&self, column: &str) -> Option<&Joined> {
        self.at
            .iter()
            .find(|(name, _)| &**name == column)
            .map(|(_, joined)| joined)
    }

    /// Puts the joined rows into typed rows the way upstream's join did:
    /// each remote relationship's `RowSet` as a value under its column (null
    /// for a key with no rows), and the joins below a local relationship or a
    /// nested field into its rows, the column parsed and written back.
    pub(crate) fn apply(
        &self,
        rows: &mut [IndexMap<FieldName, RowFieldValue>],
    ) -> Result<(), serde_json::Error> {
        for (column, joined) in &self.at {
            match joined {
                Joined::Remote(remote) => {
                    for row in rows.iter_mut() {
                        let key: Vec<Value> = remote
                            .key_columns
                            .iter()
                            .map(|name| row.get(&**name).map_or(Value::Null, |v| v.0.clone()))
                            .collect();
                        let value = remote.value(&key)?;
                        row.insert(FieldName::from(&**column), RowFieldValue(value));
                    }
                }
                Joined::Relationship(inner) => {
                    for row in rows.iter_mut() {
                        if let Some(value) = row.get_mut(&**column) {
                            join_relationship(inner, &mut value.0)?;
                        }
                    }
                }
                Joined::Nested(inner) => {
                    for row in rows.iter_mut() {
                        if let Some(value) = row.get_mut(&**column) {
                            join_nested(inner, &mut value.0)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The joins below a local relationship, into its column's `RowSet`: parsed,
/// joined into and written back, as upstream's join did. `execute` refuses a
/// `RowSet` whose rows are null before the writer or this runs (upstream's
/// "expected row; encountered null").
pub(crate) fn join_relationship(joins: &Joins, value: &mut Value) -> Result<(), serde_json::Error> {
    let mut rowset: RowSet = serde_json::from_value(value.clone())?;
    if let Some(rows) = rowset.rows.as_mut() {
        joins.apply(rows)?;
    }
    *value = serde_json::to_value(rowset)?;
    Ok(())
}

/// The joins below a nested field, into its objects; a value that is not an
/// object or an array of objects is left as it is, as upstream's join did.
pub(crate) fn join_nested(joins: &Joins, value: &mut Value) -> Result<(), serde_json::Error> {
    match value {
        Value::Array(_) => {
            if let Ok(mut rows) =
                serde_json::from_value::<Vec<IndexMap<FieldName, RowFieldValue>>>(value.clone())
            {
                joins.apply(&mut rows)?;
                *value = serde_json::to_value(rows)?;
            }
        }
        Value::Object(_) => {
            if let Ok(row) =
                serde_json::from_value::<IndexMap<FieldName, RowFieldValue>>(value.clone())
            {
                let mut rows = [row];
                joins.apply(&mut rows)?;
                let [row] = rows;
                *value = serde_json::to_value(row)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl RemoteRows {
    /// A remote join's right-hand `response`: its `RowSet`s in the order of
    /// `keys`, where each key is the values of the left-hand `key_columns`,
    /// in that order, for which the `RowSet` was fetched (a column a row does
    /// not have counts as null). A key past the last `RowSet` has no rows.
    pub fn new(
        key_columns: Vec<String>,
        keys: impl IntoIterator<Item = Vec<Value>>,
        response: RawResponse,
    ) -> Self {
        let by_key = keys
            .into_iter()
            .enumerate()
            .take(response.rowsets().len())
            .map(|(index, key)| (key, index))
            .collect();
        RemoteRows {
            key_columns: key_columns
                .into_iter()
                .map(String::into_boxed_str)
                .collect(),
            by_key,
            response,
            values: OnceLock::new(),
        }
    }

    pub(crate) fn key_columns(&self) -> &[Box<str>] {
        &self.key_columns
    }

    /// The right-hand response the rows point into.
    pub(crate) fn response(&self) -> &RawResponse {
        &self.response
    }

    /// The `RowSet` fetched for `key`, if any.
    pub(crate) fn rowset(&self, key: &[Value]) -> Option<&RawRowSet> {
        self.by_key
            .get(key)
            .and_then(|&index| self.response.rowsets().get(index))
    }

    /// The `RowSet` for `key` as upstream's join wrote it into a row: its
    /// value, or null.
    pub(crate) fn value(&self, key: &[Value]) -> Result<Value, serde_json::Error> {
        let Some(&index) = self.by_key.get(key) else {
            return Ok(Value::Null);
        };
        Ok(self.values()?.get(index).cloned().unwrap_or(Value::Null))
    }

    fn values(&self) -> Result<&[Value], serde_json::Error> {
        if let Some(values) = self.values.get() {
            return Ok(values);
        }
        let values = self
            .response
            .rowsets()
            .iter()
            .map(|rowset| serde_json::to_value(self.response.typed_rowset(rowset)?))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.values.get_or_init(|| values))
    }
}
