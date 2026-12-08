//! Output shapes: what a frontend compiles from its query, once, and the
//! writer walks for every row.

use std::collections::HashSet;

use ndc_models::FieldName;

/// One output object: its keys in output order, and where each key's value
/// comes from.
///
/// Built once per query. Each key is escaped when the shape is built, never
/// per row. A shape with no fields stands for a field with no selection set:
/// where a nested value or a command's value is read through it, the value is
/// copied as it is.
#[derive(Debug, Clone)]
pub struct OutputShape {
    fields: Vec<ShapeField>,
}

#[derive(Debug, Clone)]
pub(crate) struct ShapeField {
    pub(crate) key: String,
    /// `{"key":` for the first field, `,"key":` for the others.
    pub(crate) prefix: Box<[u8]>,
    pub(crate) source: FieldSource,
    /// For each column this field reads, in the order it reads them, whether
    /// an earlier read of the same object already took it. Today's
    /// `process_response` takes each column out of its row as it reads it, so
    /// a second read of one column finds it missing; the writer only reads, and
    /// gives the same "missing field" error from these flags.
    pub(crate) taken: Box<[bool]>,
    /// The global ID's precomputed parts, for [`FieldSource::GlobalId`].
    pub(crate) global_id: Option<GlobalIdPlan>,
    /// A [`FieldSource::Constant`]'s JSON, written when the shape is built.
    pub(crate) constant: Box<[u8]>,
}

/// Where an output key's value comes from, in one row.
#[derive(Debug, Clone)]
pub enum FieldSource {
    /// The column's value, copied as it is.
    Column(FieldName),
    /// A constant written for every row, such as `__typename`.
    Constant(serde_json::Value),
    /// A global ID: base64 of `{"version":1,"typename":…,"id":{…}}` with the
    /// `id` object's keys sorted, the same bytes as `graphql_schema::GlobalID`.
    GlobalId {
        typename: String,
        /// Read in this order; a missing one is an error.
        columns: Vec<GlobalIdColumn>,
    },
    /// A nested object (`Cardinality::One`) or array of objects
    /// (`Cardinality::Many`) column, written through its own shape. A null
    /// value, or an empty shape, copies the value as it is.
    Nested {
        column: FieldName,
        shape: OutputShape,
        cardinality: Cardinality,
    },
    /// A relationship's rows, taken out of the `{"rows": [...]}` `RowSet` the
    /// connector nests in the column. `Cardinality::One` writes the first row
    /// or null.
    Relationship {
        column: FieldName,
        shape: OutputShape,
        cardinality: Cardinality,
    },
    /// A relationship's aggregates, regrouped into the selection's nesting.
    Aggregates {
        column: FieldName,
        shape: AggregateShape,
    },
    /// A relationship to a command: its value, from the one row of the
    /// `RowSet` the connector nests in the column.
    Command {
        column: FieldName,
        command: CommandShape,
    },
}

/// One column of a global ID.
#[derive(Debug, Clone)]
pub struct GlobalIdColumn {
    /// The key in the global ID's `id` object (an OpenDD field name).
    pub id_key: String,
    /// The column of the row its value comes from.
    pub column: FieldName,
}

/// One row (`One`) or many (`Many`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    One,
    Many,
}

/// The output object of an aggregate selection: keys in output order.
#[derive(Debug, Clone)]
pub struct AggregateShape {
    fields: Vec<AggregateShapeField>,
}

#[derive(Debug, Clone)]
pub(crate) struct AggregateShapeField {
    pub(crate) key: String,
    pub(crate) prefix: Box<[u8]>,
    pub(crate) source: AggregateField,
    /// Whether an earlier read in the same aggregate tree already took this
    /// aggregate (see [`ShapeField::taken`]).
    pub(crate) taken: bool,
    /// An [`AggregateField::Constant`]'s JSON, written when the shape is built.
    pub(crate) constant: Box<[u8]>,
}

/// Where an aggregate output key's value comes from.
#[derive(Debug, Clone)]
pub enum AggregateField {
    /// The value of one aggregate of the `RowSet`'s `aggregates`.
    Value(FieldName),
    /// A constant, such as `__typename`.
    Constant(serde_json::Value),
    /// A nested object of aggregates.
    Object(AggregateShape),
}

/// The output of each group of a `RowSet`'s groups:
/// `{"<group key>":{"<dimension>":…,…},"<aggregates>":{…}}`.
///
/// A connector gives each group's dimensions as an array, in the order of the
/// query's dimensions, so the shape names them in that order.
#[derive(Debug, Clone)]
pub struct GroupsShape {
    /// The dimensions' output keys, in the query's order.
    dimensions: Vec<String>,
    /// `{"<group key>":`.
    pub(crate) head: Box<[u8]>,
    /// `{"key":` for the first dimension, `,"key":` for the others.
    pub(crate) dimension_prefixes: Box<[Box<[u8]>]>,
    /// `,"<aggregates>":`.
    pub(crate) middle: Box<[u8]>,
    pub(crate) aggregates: AggregateShape,
}

impl GroupsShape {
    /// Each group as an object with two keys: `group_key`, the object of the
    /// group's `dimensions` (one key per dimension, in this order), and
    /// `aggregates_key`, the group's aggregates through `aggregates`.
    pub fn new(
        group_key: &str,
        dimensions: Vec<String>,
        aggregates_key: &str,
        aggregates: AggregateShape,
    ) -> Self {
        let head = key_prefix(0, group_key);
        let middle = key_prefix(1, aggregates_key);
        let dimension_prefixes = dimensions
            .iter()
            .enumerate()
            .map(|(index, key)| key_prefix(index, key))
            .collect();
        Self {
            dimensions,
            head,
            dimension_prefixes,
            middle,
            aggregates,
        }
    }

    /// The dimensions' output keys, in the order a group gives their values.
    pub fn dimensions(&self) -> &[String] {
        &self.dimensions
    }

    /// The shape of each group's aggregates.
    pub fn aggregates(&self) -> &AggregateShape {
        &self.aggregates
    }
}

/// How a command's value is written.
#[derive(Debug, Clone)]
pub struct CommandShape {
    /// The command's name, for error messages.
    pub name: String,
    /// The value's selection; empty copies the value as it is.
    pub shape: OutputShape,
    /// An object (`One`) or an array of objects (`Many`).
    pub cardinality: Cardinality,
    pub nullable: bool,
}

/// Which fields of a command's value carry forwarded response headers
/// (`DataConnectorLink.responseHeaders`).
#[derive(Debug, Clone)]
pub struct ResponseConfig {
    pub headers_field: String,
    pub result_field: String,
    pub forward_headers: Vec<http::HeaderName>,
}

/// How the root of a response reads its `RowSet`: today's `ProcessResponseAs`.
#[derive(Debug, Clone)]
pub enum RootShape {
    /// The rows: all of them (`Many`), or the first or null (`One`).
    Rows {
        shape: OutputShape,
        cardinality: Cardinality,
    },
    /// The `RowSet`'s aggregates.
    Aggregates(AggregateShape),
    /// The `RowSet`'s groups (a `group_by` query): an array with one object
    /// per group.
    Groups(GroupsShape),
    /// A command's value, from the one row of the `RowSet`. With a response
    /// config, its forwarded headers come back in [`crate::Written`]. The
    /// config also applies to relationships to commands below it, as today.
    Command {
        command: CommandShape,
        response_config: Option<ResponseConfig>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct GlobalIdPlan {
    /// `"{"version":1,"typename":<typename>,"id":{` as JSON.
    pub(crate) head: Box<[u8]>,
    /// The `id` object's entries in key order (`BTreeMap` order): the escaped
    /// key with its `:`, and the index of the column in `columns` whose value
    /// it takes (the last one, for a key given twice).
    pub(crate) entries: Box<[(Box<[u8]>, usize)]>,
}

impl OutputShape {
    /// An object with these keys, in this order.
    pub fn object(fields: Vec<(String, FieldSource)>) -> Self {
        let mut columns_read: HashSet<&str> = HashSet::new();
        let mut taken_flags = Vec::with_capacity(fields.len());
        for (_, source) in &fields {
            let taken: Box<[bool]> = source
                .columns()
                .map(|column| !columns_read.insert(column))
                .collect();
            taken_flags.push(taken);
        }
        let fields = fields
            .into_iter()
            .zip(taken_flags)
            .enumerate()
            .map(|(index, ((key, source), taken))| {
                let constant = match &source {
                    FieldSource::Constant(value) => json_bytes(value),
                    _ => Box::default(),
                };
                let global_id = match &source {
                    FieldSource::GlobalId { typename, columns } => {
                        Some(GlobalIdPlan::new(typename, columns))
                    }
                    _ => None,
                };
                ShapeField {
                    prefix: key_prefix(index, &key),
                    key,
                    source,
                    taken,
                    global_id,
                    constant,
                }
            })
            .collect();
        Self { fields }
    }

    /// Whether the shape has no fields: a value read through it is copied.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// The output keys and their sources, in output order.
    pub fn fields(&self) -> impl Iterator<Item = (&str, &FieldSource)> {
        self.fields
            .iter()
            .map(|field| (field.key.as_str(), &field.source))
    }

    pub(crate) fn shape_fields(&self) -> &[ShapeField] {
        &self.fields
    }
}

impl FieldSource {
    /// The one column this source reads, for a column, a nested value, a
    /// relationship, its aggregates or a relationship to a command.
    pub(crate) fn column(&self) -> Option<&FieldName> {
        match self {
            FieldSource::Constant(_) | FieldSource::GlobalId { .. } => None,
            FieldSource::Column(column)
            | FieldSource::Nested { column, .. }
            | FieldSource::Relationship { column, .. }
            | FieldSource::Aggregates { column, .. }
            | FieldSource::Command { column, .. } => Some(column),
        }
    }

    /// The columns this source reads from its row, in the order it reads them.
    fn columns(&self) -> impl Iterator<Item = &str> {
        let (single, many): (Option<&FieldName>, &[GlobalIdColumn]) = match self {
            FieldSource::Constant(_) => (None, &[]),
            FieldSource::GlobalId { columns, .. } => (None, columns),
            FieldSource::Column(column)
            | FieldSource::Nested { column, .. }
            | FieldSource::Relationship { column, .. }
            | FieldSource::Aggregates { column, .. }
            | FieldSource::Command { column, .. } => (Some(column), &[]),
        };
        single
            .map(FieldName::as_str)
            .into_iter()
            .chain(many.iter().map(|column| column.column.as_str()))
    }
}

impl AggregateShape {
    /// An object of aggregates with these keys, in this order.
    pub fn object(fields: Vec<(String, AggregateField)>) -> Self {
        let mut shape = Self {
            fields: fields
                .into_iter()
                .enumerate()
                .map(|(index, (key, source))| AggregateShapeField {
                    constant: match &source {
                        AggregateField::Constant(value) => json_bytes(value),
                        _ => Box::default(),
                    },
                    prefix: key_prefix(index, &key),
                    key,
                    source,
                    taken: false,
                })
                .collect(),
        };
        shape.mark_taken();
        shape
    }

    /// The output keys and their sources, in output order.
    pub fn fields(&self) -> impl Iterator<Item = (&str, &AggregateField)> {
        self.fields
            .iter()
            .map(|field| (field.key.as_str(), &field.source))
    }

    pub(crate) fn shape_fields(&self) -> &[AggregateShapeField] {
        &self.fields
    }

    /// Sets the "taken" flags over the whole tree, in the order it is
    /// written: today's code takes each aggregate out of one map shared by
    /// the whole tree. Called again by every enclosing tree, so the flags are
    /// right for the outermost one.
    fn mark_taken(&mut self) {
        fn walk(shape: &mut AggregateShape, seen: &mut HashSet<String>) {
            for field in &mut shape.fields {
                match &mut field.source {
                    AggregateField::Value(name) => {
                        field.taken = !seen.insert(name.as_str().to_owned());
                    }
                    AggregateField::Constant(_) => {}
                    AggregateField::Object(inner) => walk(inner, seen),
                }
            }
        }
        walk(self, &mut HashSet::new());
    }
}

impl GlobalIdPlan {
    fn new(typename: &str, columns: &[GlobalIdColumn]) -> Self {
        let mut head = br#"{"version":"#.to_vec();
        head.extend_from_slice(crate::GLOBAL_ID_VERSION.to_string().as_bytes());
        head.extend_from_slice(br#","typename":"#);
        write_json_string(&mut head, typename);
        head.extend_from_slice(br#","id":{"#);

        // `BTreeMap` order, and the last column of a key given twice wins.
        let mut keys: Vec<(&str, usize)> = Vec::with_capacity(columns.len());
        for (index, column) in columns.iter().enumerate() {
            match keys.iter_mut().find(|(key, _)| *key == column.id_key) {
                Some(entry) => entry.1 = index,
                None => keys.push((&column.id_key, index)),
            }
        }
        keys.sort_by(|a, b| a.0.cmp(b.0));
        let entries = keys
            .into_iter()
            .enumerate()
            .map(|(position, (key, index))| {
                let mut bytes = Vec::with_capacity(key.len() + 4);
                if position > 0 {
                    bytes.push(b',');
                }
                write_json_string(&mut bytes, key);
                bytes.push(b':');
                (bytes.into_boxed_slice(), index)
            })
            .collect();
        Self {
            head: head.into_boxed_slice(),
            entries,
        }
    }
}

/// `{"key":` for the first key of an object, `,"key":` for the others.
fn key_prefix(index: usize, key: &str) -> Box<[u8]> {
    let mut prefix = Vec::with_capacity(key.len() + 4);
    prefix.push(if index == 0 { b'{' } else { b',' });
    write_json_string(&mut prefix, key);
    prefix.push(b':');
    prefix.into_boxed_slice()
}

/// A constant's JSON.
fn json_bytes(value: &serde_json::Value) -> Box<[u8]> {
    serde_json::to_vec(value)
        .expect("a JSON value always serializes")
        .into_boxed_slice()
}

pub(crate) fn write_json_string(out: &mut Vec<u8>, value: &str) {
    serde_json::to_writer(out, value).expect("writing a string to a Vec cannot fail");
}
