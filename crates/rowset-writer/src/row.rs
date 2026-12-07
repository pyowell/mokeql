//! The kinds of row the writer reads, behind one lookup.

use indexmap::IndexMap;
use ndc_models::{FieldName, RowFieldValue};
use serde_json::{Map, Value};

/// A row (or an aggregates map) the writer reads columns from by name.
pub(crate) trait Row {
    fn column(&self, name: &str) -> Option<&Value>;
}

/// A connector row at the top of a `RowSet`.
impl<S: std::hash::BuildHasher> Row for IndexMap<FieldName, RowFieldValue, S> {
    fn column(&self, name: &str) -> Option<&Value> {
        self.get(name).map(|value| &value.0)
    }
}

/// The aggregates of a typed `RowSet`.
impl<S: std::hash::BuildHasher> Row for IndexMap<FieldName, Value, S> {
    fn column(&self, name: &str) -> Option<&Value> {
        self.get(name)
    }
}

/// A row nested in a value: a relationship's row, a nested object, a
/// command's object.
impl Row for Map<String, Value> {
    fn column(&self, name: &str) -> Option<&Value> {
        self.get(name)
    }
}

/// A relationship's row as today's code reads it: any value, whose columns
/// are found only when it is an object.
impl Row for Value {
    fn column(&self, name: &str) -> Option<&Value> {
        self.as_object().and_then(|object| object.get(name))
    }
}
