//! Decoding a tool call's arguments straight into a `QueryRequest` (ADR 0016,
//! "Compiled tools: a typed decoder per tool" and "Guardrails").
//!
//! [`CompiledTool::decode`] reads the argument bytes once with
//! `serde_json::Deserializer`, through `DeserializeSeed`s built from the tool's
//! tables: each name is looked up in the tables as it is read, and the
//! `QueryRequest` pieces are built on the way. There is no `serde_json::Value`
//! of the arguments (only of each literal value), no schema validator and no
//! second walk. The tables are the ones the input schemas are written from
//! (`schema.rs`), so the decoder accepts what a schema lists and refuses the
//! rest, with a message that names the allowed values.
//!
//! The guardrails are checked here too, once for every tool: `limit` against
//! its maximum (and its default when absent), each include's limit against its
//! target's, and the required filters of `Limits`, which only a top-level
//! conjunct satisfies (a flat argument, or a comparison reached from the root
//! of `where` through `_and` only).
//!
//! The decode is pure and does no I/O: `plan::plan_query_request` can take its
//! request offline.

use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use indexmap::IndexMap;
use open_dds::arguments::ArgumentName;
use open_dds::identifier::Identifier;
use open_dds::models::OrderByDirection;
use open_dds::query::{
    Alias, BooleanExpression, ModelSelection, ModelTarget, ObjectFieldOperand,
    ObjectFieldSelection, ObjectFieldTarget, ObjectSubSelection, Operand, OrderByElement, Query,
    QueryRequest, QueryRequestV1, RelationshipSelection, RelationshipTarget, Value,
};
use open_dds::relationships::RelationshipName;
use open_dds::types::FieldName;
use plan_types::ProcessResponseAs;
use rowset_writer::{Cardinality, FieldSource, OutputShape, RootShape};
use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};

use crate::tools::{
    ArgTable, CompiledTool, FieldFilter, FieldSet, FieldTable, Include, IncludeTable, ModelTables,
    ModelTool, ValueType, quoted_list,
};

/// The alias of the one query a per-model tool call plans.
pub(crate) const QUERY_ALIAS: &str = "tool";

static ROOT_ALIAS: LazyLock<Alias> =
    LazyLock::new(|| Alias::new(Identifier::new(QUERY_ALIAS).expect("a valid identifier")));

/// A decoded tool call: what to plan, and how to write its rows.
#[derive(Debug)]
pub struct DecodedCall {
    /// One query, under the alias `tool`.
    pub request: QueryRequest,
    /// The output of the query's root `RowSet`: the tool's precompiled default
    /// when the call names no `fields` and no `include`.
    pub shape: Arc<RootShape>,
    /// How execution reads that `RowSet`.
    pub process_response_as: ProcessResponseAs,
}

/// What a `tools/call` decodes to.
#[derive(Debug)]
pub(crate) enum Decoded {
    /// One query under the alias `tool` (a per-model tool or `call_command`):
    /// its output is `structuredContent` itself.
    Call(DecodedCall),
    /// Compact `query`: each query is written under its alias.
    Queries(QueriesCall),
    /// `list_models` and `describe_model`: the whole `CallToolResult`, prebuilt.
    Prebuilt(Bytes),
}

impl Decoded {
    /// The one query of a per-model tool or `call_command`.
    #[cfg(test)]
    pub(crate) fn into_call(self) -> DecodedCall {
        match self {
            Decoded::Call(call) => call,
            other => panic!("not a one-query call: {other:?}"),
        }
    }
}

/// Compact `query`'s request, and the output of each of its queries.
#[derive(Debug)]
pub(crate) struct QueriesCall {
    pub request: QueryRequest,
    /// One per query of the request, in its order.
    pub outputs: Vec<(Alias, QueryOutput)>,
}

/// How one query's root `RowSet` is read and written.
#[derive(Debug)]
pub(crate) struct QueryOutput {
    pub shape: RootShape,
    pub process_response_as: ProcessResponseAs,
}

/// Why a call's arguments were refused. It becomes a `CallToolResult` with
/// `isError: true`, not a JSON-RPC error (ADR 0016, "Errors from a tool call").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError(String);

impl ToolError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The message, which names the allowed values.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

impl CompiledTool {
    /// Decodes the call's `arguments` object into a `QueryRequest` and its output
    /// shape (or, for `list_models` and `describe_model`, the prebuilt result),
    /// checking the guardrails on the way.
    ///
    /// The bytes are read as a `str` once checked as UTF-8: read as bytes,
    /// each string would be checked again as it is read (a tenth of the
    /// decode's instructions, #142). Bytes that are not UTF-8 get serde_json's
    /// own error for them.
    pub(crate) fn decode(&self, arguments: &[u8]) -> Result<Decoded, ToolError> {
        let Ok(text) = std::str::from_utf8(arguments) else {
            return Err(
                serde_json::from_slice::<de::IgnoredAny>(arguments).map_or_else(
                    |error| json_error(&error),
                    |_| ToolError::new("invalid UTF-8"),
                ),
            );
        };
        let mut deserializer = serde_json::Deserializer::from_str(text);
        let decoded = ArgumentsSeed(self)
            .deserialize(&mut deserializer)
            .map_err(|error| json_error(&error))?;
        deserializer.end().map_err(|error| json_error(&error))?;
        decoded
    }
}

/// The tool's decoder as a seed, for `params.arguments` inside the one pass
/// over a `tools/call` body (`call.rs`). A serde error is a malformed or
/// refused argument; the guardrails' refusals, which come after the read,
/// are the `Err` of its value.
pub(crate) struct ArgumentsSeed<'t>(pub &'t CompiledTool);

impl<'de> DeserializeSeed<'de> for ArgumentsSeed<'_> {
    type Value = Result<Decoded, ToolError>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        let one = |call: Result<DecodedCall, ToolError>| call.map(Decoded::Call);
        match self.0 {
            CompiledTool::Query(tool) => ModelArgs { tool, key: None }
                .deserialize(deserializer)
                .map(|call| one(call.finish(tool, None))),
            CompiledTool::GetByKey(tool, key) => ModelArgs {
                tool,
                key: Some(*key),
            }
            .deserialize(deserializer)
            .map(|call| one(call.finish(tool, Some(*key)))),
            CompiledTool::Command(tool) => command::CommandToolArgs(tool)
                .deserialize(deserializer)
                .map(|call| one(tool.call(call))),
            CompiledTool::Aggregate(tool) => aggregate::AggregateArgs(tool)
                .deserialize(deserializer)
                .map(|call| one(call.finish(tool))),
            CompiledTool::ListModels(result) => compact::NoArguments
                .deserialize(deserializer)
                .map(|()| Ok(Decoded::Prebuilt(result.clone()))),
            CompiledTool::DescribeModel(tool) => compact::DescribeArgs(tool)
                .deserialize(deserializer)
                .map(|result| result.map(Decoded::Prebuilt)),
            CompiledTool::CallCommand(tool) => compact::CallCommandArgs(tool)
                .deserialize(deserializer)
                .map(one),
            CompiledTool::CompactQuery(tool) => compact::QueryArgs
                .deserialize(deserializer)
                .map(|request| tool.check(request).map(Decoded::Queries)),
        }
    }
}

fn json_error(error: &serde_json::Error) -> ToolError {
    ToolError(error.to_string())
}

// Bits of `Call::given`: the fixed arguments a call has named.
const FIELDS: u8 = 1;
const WHERE: u8 = 1 << 1;
const ORDER_BY: u8 = 1 << 2;
const LIMIT: u8 = 1 << 3;
const OFFSET: u8 = 1 << 4;
const INCLUDE: u8 = 1 << 5;
const ARGS: u8 = 1 << 6;

/// What a call of `query_<model>` or `get_<model>_by_<key>` gave, as read.
struct Call {
    given: u8,
    fields: Option<Vec<usize>>,
    /// The top-level conjuncts of the filter: `where`'s and the flat arguments', in call order.
    conjuncts: Vec<BooleanExpression>,
    order_by: Vec<OrderByElement>,
    limit: Option<u64>,
    offset: Option<u64>,
    includes: Vec<IncludeCall>,
    args: IndexMap<ArgumentName, Value>,
    /// The fields a top-level conjunct compares; kept only when the model has required filters.
    compared: FieldSet,
    /// The flat arguments given, by field index.
    flat_given: FieldSet,
    /// `get_<model>_by_<key>`: each key field's value, in the key's order.
    keys: Vec<Option<serde_json::Value>>,
}

impl Call {
    /// Builds the request and the output shape, and checks what the decode could not.
    fn finish(self, tool: &ModelTool, key: Option<usize>) -> Result<DecodedCall, ToolError> {
        let tables = &*tool.tables;
        let limits = &tables.limits;
        if tool.args.any_required() && self.given & ARGS == 0 {
            return Err(ToolError::new(format!(
                "argument `args` is required: {}",
                required_args(&tool.args)
            )));
        }
        if let Some(key) = key {
            // A key bounds the result to one row: no required filters.
            let key = &tool.keys[key];
            let mut conjuncts = Vec::with_capacity(key.args.len());
            for ((argument, field), value) in key.args.iter().zip(self.keys) {
                let value = value
                    .ok_or_else(|| ToolError::new(format!("argument `{argument}` is required")))?;
                conjuncts.push(equals(&tables.fields, *field, value));
            }
            return Ok(Self {
                conjuncts,
                keys: Vec::new(),
                ..self
            }
            .build(tool, Some(1), Cardinality::One));
        }
        let limit = limits.limit(self.limit).map_err(ToolError::new)?;
        limits
            .check_required_filters(&self.compared)
            .map_err(|field| {
                ToolError::new(format!(
                    "this tool needs a filter on `{}`: give it as a flat argument or in `where`, \
                     outside `_or` and `_not`",
                    tables.fields.name(field)
                ))
            })?;
        Ok(self.build(tool, Some(to_usize(limit)), Cardinality::Many))
    }

    fn build(
        self,
        tool: &ModelTool,
        limit: Option<usize>,
        cardinality: Cardinality,
    ) -> DecodedCall {
        let tables = &*tool.tables;
        let custom = self.fields.is_some() || !self.includes.is_empty();
        let mut selection = IndexMap::with_capacity(
            self.fields.as_ref().map_or(tables.fields.0.len(), Vec::len) + self.includes.len(),
        );
        let mut shape = custom.then(Vec::new);
        select_fields(
            &tables.fields,
            self.fields.as_deref(),
            &mut selection,
            shape.as_mut(),
        );
        for include in self.includes {
            let (name, table) = tool
                .includes
                .0
                .get_index(include.index)
                .expect("an include index");
            let mut sub_selection = IndexMap::new();
            let mut sub_shape = Vec::new();
            select_fields(
                &table.tables.fields,
                include.fields.as_deref(),
                &mut sub_selection,
                Some(&mut sub_shape),
            );
            selection.insert(
                Alias::new(name.inner().clone()),
                ObjectSubSelection::Relationship(RelationshipSelection {
                    target: RelationshipTarget {
                        relationship_name: name.clone(),
                        arguments: IndexMap::new(),
                        filter: conjunction(include.filter),
                        order_by: include.order_by,
                        limit: table.array.then(|| {
                            to_usize(
                                include
                                    .limit
                                    .unwrap_or(u64::from(table.tables.limits.default_limit)),
                            )
                        }),
                        offset: include.offset.map(to_usize),
                    },
                    selection: Some(sub_selection),
                }),
            );
            if let Some(shape) = shape.as_mut() {
                shape.push((
                    name.as_str().to_owned(),
                    FieldSource::Relationship {
                        column: name.as_str().into(),
                        shape: OutputShape::object(sub_shape),
                        cardinality: if table.array {
                            Cardinality::Many
                        } else {
                            Cardinality::One
                        },
                    },
                ));
            }
        }

        let shape = match shape {
            Some(fields) => Arc::new(RootShape::Rows {
                shape: OutputShape::object(fields),
                cardinality,
            }),
            None => match cardinality {
                Cardinality::Many => tool.default_rows.clone(),
                Cardinality::One => tool.default_row.clone(),
            },
        };
        let query = Query::Model(ModelSelection {
            target: ModelTarget {
                subgraph: tables.target.subgraph.clone(),
                model_name: tables.target.name.clone(),
                arguments: self.args,
                filter: conjunction(self.conjuncts),
                order_by: self.order_by,
                limit,
                offset: self.offset.map(to_usize),
            },
            selection,
        });
        DecodedCall {
            request: QueryRequest::V1(QueryRequestV1 {
                queries: IndexMap::from_iter([(ROOT_ALIAS.clone(), query)]),
            }),
            shape,
            process_response_as: match cardinality {
                Cardinality::One => ProcessResponseAs::Object { is_nullable: true },
                Cardinality::Many => ProcessResponseAs::Array { is_nullable: false },
            },
        }
    }
}

/// An include as the call gave it.
struct IncludeCall {
    /// Index into the tool's [`IncludeTable`].
    index: usize,
    fields: Option<Vec<usize>>,
    filter: Vec<BooleanExpression>,
    order_by: Vec<OrderByElement>,
    limit: Option<u64>,
    offset: Option<u64>,
}

fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// One selection per field (alias = field name), and the same keys in the shape.
fn select_fields(
    fields: &FieldTable,
    chosen: Option<&[usize]>,
    selection: &mut IndexMap<Alias, ObjectSubSelection>,
    mut shape: Option<&mut Vec<(String, FieldSource)>>,
) {
    let mut add = |index: usize| {
        let (name, _) = fields.0.get_index(index).expect("a field index");
        selection.insert(
            Alias::new(name.inner().clone()),
            ObjectSubSelection::Field(ObjectFieldSelection {
                target: ObjectFieldTarget {
                    field_name: name.clone(),
                    arguments: IndexMap::new(),
                },
                selection: None,
            }),
        );
        if let Some(shape) = shape.as_mut() {
            shape.push((
                name.as_str().to_owned(),
                FieldSource::Column(name.as_str().into()),
            ));
        }
    };
    match chosen {
        Some(chosen) => chosen.iter().copied().for_each(&mut add),
        None => (0..fields.0.len()).for_each(add),
    }
}

/// One conjunct is itself; none is no filter; more are `And`.
fn conjunction(mut conjuncts: Vec<BooleanExpression>) -> Option<BooleanExpression> {
    match conjuncts.len() {
        0 => None,
        1 => conjuncts.pop(),
        _ => Some(BooleanExpression::And(conjuncts)),
    }
}

/// A nested predicate: one conjunct is itself, any other number is `And`.
fn predicate(mut conjuncts: Vec<BooleanExpression>) -> BooleanExpression {
    if conjuncts.len() == 1 {
        conjuncts.pop().expect("one conjunct")
    } else {
        BooleanExpression::And(conjuncts)
    }
}

fn field_operand(fields: &FieldTable, index: usize) -> Operand {
    let (name, _) = fields.0.get_index(index).expect("a field index");
    Operand::Field(ObjectFieldOperand {
        target: Box::new(ObjectFieldTarget {
            field_name: name.clone(),
            arguments: IndexMap::new(),
        }),
        nested: None,
    })
}

/// `field = value`, as a flat or key argument asks.
fn equals(fields: &FieldTable, index: usize, value: serde_json::Value) -> BooleanExpression {
    BooleanExpression::Comparison {
        operand: field_operand(fields, index),
        operator: open_dds::query::ComparisonOperator::Equals,
        argument: Box::new(Value::Literal(value)),
    }
}

fn has_where(tool: &ModelTool) -> bool {
    !tool.tables.filters.fields.is_empty()
        || tool
            .relationship_filters
            .values()
            .any(|target| !target.filters.fields.is_empty())
}

/// The arguments a tool takes, in its schema's order.
fn allowed_arguments(tool: &ModelTool, key: Option<usize>) -> Vec<&str> {
    let tables = &*tool.tables;
    let mut allowed = Vec::new();
    if let Some(key) = key {
        allowed.extend(tool.keys[key].args.iter().map(|(name, _)| &**name));
    }
    if !tables.fields.0.is_empty() {
        allowed.push("fields");
    }
    if key.is_none() {
        if has_where(tool) {
            allowed.push("where");
        }
        if !tables.order_fields.is_empty() {
            allowed.push("order_by");
        }
        allowed.extend(["limit", "offset"]);
    }
    if !tool.includes.0.is_empty() {
        allowed.push("include");
    }
    if !tool.args.0.is_empty() {
        allowed.push("args");
    }
    if key.is_none() {
        allowed.extend(tool.flat_args.0.keys().map(|name| &**name));
    }
    allowed
}

fn required_args(args: &ArgTable) -> String {
    let required = args
        .0
        .iter()
        .filter(|arg| arg.required())
        .map(|arg| arg.name.as_str());
    format!("it must name {}", quoted_list(required))
}

/// What a value of the wrong JSON type was.
fn json_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// A map key or string element, borrowed from the input when it has no escapes.
struct Key<'de>(Cow<'de, str>);

impl<'de> Deserialize<'de> for Key<'de> {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = Key<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }
            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Borrowed(value)))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(value.to_owned())))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(value)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

/// The arguments object of `query_<model>` (`key: None`) or `get_<model>_by_<key>`.
struct ModelArgs<'t> {
    tool: &'t ModelTool,
    key: Option<usize>,
}

impl<'de> DeserializeSeed<'de> for ModelArgs<'_> {
    type Value = Call;
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Call, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ModelArgs<'_> {
    type Value = Call;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Call, A::Error> {
        let tool = self.tool;
        let tables = &*tool.tables;
        let query = self.key.is_none();
        // Required filters apply to `query_<model>` only (ADR 0016, "Guardrails").
        let track = query && !tables.limits.required_filters.is_empty();
        let mut call = Call {
            given: 0,
            fields: None,
            conjuncts: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None,
            includes: Vec::new(),
            args: IndexMap::new(),
            compared: FieldSet::default(),
            flat_given: FieldSet::default(),
            keys: self
                .key
                .map_or_else(Vec::new, |key| vec![None; tool.keys[key].args.len()]),
        };
        while let Some(Key(name)) = map.next_key()? {
            let fixed = match &*name {
                "fields" if !tables.fields.0.is_empty() => FIELDS,
                "include" if !tool.includes.0.is_empty() => INCLUDE,
                "where" if query && has_where(tool) => WHERE,
                "order_by" if query && !tables.order_fields.is_empty() => ORDER_BY,
                "limit" if query => LIMIT,
                "offset" if query => OFFSET,
                "args" if !tool.args.0.is_empty() => ARGS,
                _ => 0,
            };
            if fixed != 0 {
                if call.given & fixed != 0 {
                    return Err(given_twice(&name));
                }
                call.given |= fixed;
            }
            match fixed {
                FIELDS => call.fields = Some(map.next_value_seed(FieldsSeed(&tables.fields))?),
                WHERE => {
                    let conjuncts = map.next_value_seed(WhereSeed {
                        tables,
                        relationships: Some(&tool.relationship_filters),
                        required: track.then_some(&mut call.compared),
                    })?;
                    call.conjuncts.extend(conjuncts);
                }
                ORDER_BY => call.order_by = map.next_value_seed(OrderBySeed(tables))?,
                LIMIT => call.limit = Some(map.next_value_seed(CountSeed("limit"))?),
                OFFSET => call.offset = Some(map.next_value_seed(CountSeed("offset"))?),
                INCLUDE => call.includes = map.next_value_seed(IncludesSeed(&tool.includes))?,
                ARGS => call.args = map.next_value_seed(ArgsSeed(&tool.args))?,
                _ => match self.key {
                    None => {
                        let Some(&field) = tool.flat_args.0.get(&*name) else {
                            return Err(unknown_argument(tool, None, &name));
                        };
                        if call.flat_given.contains(field) {
                            return Err(given_twice(&name));
                        }
                        call.flat_given.insert(field);
                        let value = map.next_value_seed(LiteralSeed {
                            value_type: &tables.field_types[field],
                            place: Place::Argument(&name),
                        })?;
                        call.conjuncts.push(equals(&tables.fields, field, value));
                        if track {
                            call.compared.insert(field);
                        }
                    }
                    Some(key) => {
                        let key_args = &tool.keys[key].args;
                        let Some(position) = key_args
                            .iter()
                            .position(|(argument, _)| **argument == *name)
                        else {
                            return Err(unknown_argument(tool, Some(key), &name));
                        };
                        if call.keys[position].is_some() {
                            return Err(given_twice(&name));
                        }
                        call.keys[position] = Some(map.next_value_seed(LiteralSeed {
                            value_type: &tables.field_types[key_args[position].1],
                            place: Place::Argument(&name),
                        })?);
                    }
                },
            }
        }
        Ok(call)
    }
}

fn given_twice<E: de::Error>(name: &str) -> E {
    E::custom(format!("argument `{name}` is given twice"))
}

fn unknown_argument<E: de::Error>(tool: &ModelTool, key: Option<usize>, name: &str) -> E {
    E::custom(format!(
        "unknown argument `{name}`; the arguments are {}",
        quoted_list(allowed_arguments(tool, key).into_iter())
    ))
}

/// Where a literal value was given, for its error.
enum Place<'a> {
    Argument(&'a str),
    ModelArgument(&'a str),
    Operator { field: &'a str, operator: &'a str },
}

impl fmt::Display for Place<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Argument(name) => write!(f, "argument `{name}`"),
            Place::ModelArgument(name) => write!(f, "`args.{name}`"),
            Place::Operator { field, operator } => {
                write!(f, "operator `{operator}` of `{field}` in `where`")
            }
        }
    }
}

/// A literal value, checked against its [`ValueType`].
struct LiteralSeed<'a> {
    value_type: &'a ValueType,
    place: Place<'a>,
}

impl<'de> DeserializeSeed<'de> for LiteralSeed<'_> {
    type Value = serde_json::Value;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<serde_json::Value, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if self.value_type.accepts(&value) {
            Ok(value)
        } else {
            Err(D::Error::custom(format!(
                "{} takes {}, not {}",
                self.place,
                self.value_type.describe(),
                json_kind(&value)
            )))
        }
    }
}

/// `fields`: names of the table's fields, each kept once, in call order.
struct FieldsSeed<'t>(&'t FieldTable);

impl<'de> DeserializeSeed<'de> for FieldsSeed<'_> {
    type Value = Vec<usize>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Vec<usize>, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for FieldsSeed<'_> {
    type Value = Vec<usize>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of field names")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<usize>, A::Error> {
        let mut chosen = Vec::with_capacity(seq.size_hint().unwrap_or(4));
        while let Some(Key(name)) = seq.next_element()? {
            let index = self.0.0.get_index_of(&*name).ok_or_else(|| {
                A::Error::custom(format!(
                    "unknown field `{name}`; the fields are {}",
                    quoted_list(self.0.0.keys().map(FieldName::as_str))
                ))
            })?;
            if !chosen.contains(&index) {
                chosen.push(index);
            }
        }
        Ok(chosen)
    }
}

/// A `where` object: its top-level conjuncts. With `required`, the comparisons
/// it reads at its top level, or through `_and`, mark their field there.
struct WhereSeed<'t, 'r> {
    tables: &'t ModelTables,
    /// The relationships it may cross, to their targets (one level): only the root's.
    relationships: Option<&'t IndexMap<RelationshipName, Arc<ModelTables>>>,
    required: Option<&'r mut FieldSet>,
}

impl<'de> DeserializeSeed<'de> for WhereSeed<'_, '_> {
    type Value = Vec<BooleanExpression>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Vec<BooleanExpression>, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for WhereSeed<'_, '_> {
    type Value = Vec<BooleanExpression>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a `where` object")
    }

    fn visit_map<A: MapAccess<'de>>(
        mut self,
        mut map: A,
    ) -> Result<Vec<BooleanExpression>, A::Error> {
        let tables = self.tables;
        let logical = tables.filters.logical_operators;
        let mut out = Vec::new();
        while let Some(Key(name)) = map.next_key()? {
            match &*name {
                "_and" if logical => out.push(BooleanExpression::And(map.next_value_seed(
                    WhereList(WhereSeed {
                        tables,
                        relationships: self.relationships,
                        required: self.required.as_deref_mut(),
                    }),
                )?)),
                "_or" if logical => out.push(BooleanExpression::Or(map.next_value_seed(
                    WhereList(WhereSeed {
                        tables,
                        relationships: self.relationships,
                        required: None,
                    }),
                )?)),
                "_not" if logical => out.push(BooleanExpression::Not(Box::new(predicate(
                    map.next_value_seed(WhereSeed {
                        tables,
                        relationships: self.relationships,
                        required: None,
                    })?,
                )))),
                _ => {
                    if let Some(filter) = field_filter(tables, &name) {
                        let (comparisons, bounding) =
                            map.next_value_seed(ComparisonSeed { tables, filter })?;
                        if let Some(required) = self.required.as_deref_mut()
                            && bounding
                        {
                            required.insert(filter.field);
                        }
                        out.extend(comparisons);
                    } else if let Some((relationship_name, target)) = self
                        .relationships
                        .and_then(|relationships| relationships.get_key_value(&*name))
                        .filter(|(_, target)| !target.filters.fields.is_empty())
                    {
                        let conjuncts = map.next_value_seed(WhereSeed {
                            tables: target,
                            relationships: None,
                            required: None,
                        })?;
                        out.push(BooleanExpression::Relationship {
                            operand: None,
                            relationship_name: relationship_name.clone(),
                            predicate: Box::new(predicate(conjuncts)),
                        });
                    } else {
                        return Err(A::Error::custom(format!(
                            "`where` of {} has no key `{name}`; its keys are {}",
                            tables.target.name,
                            quoted_list(where_keys(tables, self.relationships).into_iter())
                        )));
                    }
                }
            }
        }
        Ok(out)
    }
}

/// The keys a `where` object takes, in its schema's order.
fn where_keys<'t>(
    tables: &'t ModelTables,
    relationships: Option<&'t IndexMap<RelationshipName, Arc<ModelTables>>>,
) -> Vec<&'t str> {
    let mut keys: Vec<&str> = tables
        .filters
        .fields
        .iter()
        .map(|filter| tables.fields.name(filter.field))
        .collect();
    if let Some(relationships) = relationships {
        keys.extend(
            relationships
                .iter()
                .filter(|(_, target)| !target.filters.fields.is_empty())
                .map(|(name, _)| name.as_str()),
        );
    }
    if tables.filters.logical_operators {
        keys.extend(["_and", "_or", "_not"]);
    }
    keys
}

/// The comparison table of the field named `name`, if `where` compares it.
fn field_filter<'t>(tables: &'t ModelTables, name: &str) -> Option<&'t FieldFilter> {
    let index = tables.fields.0.get_index_of(name)?;
    let filters = &tables.filters.fields;
    filters
        .binary_search_by_key(&index, |filter| filter.field)
        .ok()
        .map(|position| &filters[position])
}

/// `_and` and `_or`: an array of `where` objects, each one predicate.
struct WhereList<'t, 'r>(WhereSeed<'t, 'r>);

impl<'de> DeserializeSeed<'de> for WhereList<'_, '_> {
    type Value = Vec<BooleanExpression>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Vec<BooleanExpression>, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for WhereList<'_, '_> {
    type Value = Vec<BooleanExpression>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of `where` objects")
    }

    fn visit_seq<A: SeqAccess<'de>>(
        mut self,
        mut seq: A,
    ) -> Result<Vec<BooleanExpression>, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(2));
        while let Some(conjuncts) = seq.next_element_seed(WhereSeed {
            tables: self.0.tables,
            relationships: self.0.relationships,
            required: self.0.required.as_deref_mut(),
        })? {
            items.push(predicate(conjuncts));
        }
        Ok(items)
    }
}

/// `{"<operator>": value, "_is_null": bool}` on one field: one conjunct per key.
struct ComparisonSeed<'t> {
    tables: &'t ModelTables,
    filter: &'t FieldFilter,
}

/// One field's comparisons, and whether one of them bounds the rows (any
/// but `_is_null: false`), which is what a required filter asks for.
type Comparisons = (Vec<BooleanExpression>, bool);

impl<'de> DeserializeSeed<'de> for ComparisonSeed<'_> {
    type Value = Comparisons;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Comparisons, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ComparisonSeed<'_> {
    type Value = Comparisons;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of comparison operators")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Comparisons, A::Error> {
        let field = self.tables.fields.name(self.filter.field);
        let operators = &self.filter.operators;
        let mut out = Vec::with_capacity(1);
        let mut bounding = false;
        while let Some(Key(name)) = map.next_key()? {
            if name == "_is_null" {
                let is_null = BooleanExpression::IsNull(field_operand(
                    &self.tables.fields,
                    self.filter.field,
                ));
                let value = map.next_value_seed(LiteralSeed {
                    value_type: &ValueType::Boolean,
                    place: Place::Operator {
                        field,
                        operator: "_is_null",
                    },
                })?;
                if value == serde_json::Value::Bool(true) {
                    bounding = true;
                    out.push(is_null);
                } else {
                    out.push(BooleanExpression::Not(Box::new(is_null)));
                }
                continue;
            }
            let Ok(position) =
                operators.binary_search_by(|operator| operator.name.as_str().cmp(&name))
            else {
                return Err(A::Error::custom(format!(
                    "`{field}` in `where` has no operator `{name}`; its operators are {}",
                    quoted_list(
                        operators
                            .iter()
                            .map(|operator| operator.name.as_str())
                            .chain(["_is_null"])
                    )
                )));
            };
            let operator = &operators[position];
            let value = map.next_value_seed(LiteralSeed {
                value_type: &operator.argument,
                place: Place::Operator {
                    field,
                    operator: &name,
                },
            })?;
            out.push(BooleanExpression::Comparison {
                operand: field_operand(&self.tables.fields, self.filter.field),
                operator: operator.planned.clone(),
                argument: Box::new(Value::Literal(value)),
            });
            bounding = true;
        }
        Ok((out, bounding))
    }
}

/// `order_by`: `[{field, direction}]` over the orderable fields.
struct OrderBySeed<'t>(&'t ModelTables);

impl<'de> DeserializeSeed<'de> for OrderBySeed<'_> {
    type Value = Vec<OrderByElement>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Vec<OrderByElement>, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for OrderBySeed<'_> {
    type Value = Vec<OrderByElement>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of {\"field\", \"direction\"} objects")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<OrderByElement>, A::Error> {
        let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(1));
        while let Some(element) = seq.next_element_seed(OrderByItem(self.0))? {
            out.push(element);
        }
        Ok(out)
    }
}

struct OrderByItem<'t>(&'t ModelTables);

impl<'de> DeserializeSeed<'de> for OrderByItem<'_> {
    type Value = OrderByElement;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<OrderByElement, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for OrderByItem<'_> {
    type Value = OrderByElement;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a {\"field\", \"direction\"} object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OrderByElement, A::Error> {
        let tables = self.0;
        let orderable = || {
            quoted_list(
                tables
                    .fields
                    .0
                    .keys()
                    .enumerate()
                    .filter(|(index, _)| tables.order_fields.contains(*index))
                    .map(|(_, name)| name.as_str()),
            )
        };
        let mut field = None;
        let mut direction = OrderByDirection::Asc;
        while let Some(Key(key)) = map.next_key()? {
            match &*key {
                "field" => {
                    let Key(name) = map.next_value()?;
                    let index = tables
                        .fields
                        .0
                        .get_index_of(&*name)
                        .filter(|index| tables.order_fields.contains(*index))
                        .ok_or_else(|| {
                            A::Error::custom(format!(
                                "`order_by` cannot sort by `{name}`; the fields it sorts by are {}",
                                orderable()
                            ))
                        })?;
                    field = Some(index);
                }
                "direction" => {
                    let Key(value) = map.next_value()?;
                    direction = match &*value {
                        "asc" => OrderByDirection::Asc,
                        "desc" => OrderByDirection::Desc,
                        _ => {
                            return Err(A::Error::custom(format!(
                                "`order_by` has no direction `{value}`; the directions are \"asc\", \"desc\""
                            )));
                        }
                    };
                }
                _ => {
                    return Err(A::Error::custom(format!(
                        "`order_by` has no key `{key}`; its keys are \"field\", \"direction\""
                    )));
                }
            }
        }
        let field = field.ok_or_else(|| {
            A::Error::custom(format!(
                "an `order_by` element needs a `field`, one of {}",
                orderable()
            ))
        })?;
        Ok(OrderByElement {
            operand: field_operand(&tables.fields, field),
            direction,
        })
    }
}

/// `limit` or `offset`: a whole number. The maximum is checked by the caller.
struct CountSeed(&'static str);

impl<'de> DeserializeSeed<'de> for CountSeed {
    type Value = u64;
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<u64, D::Error> {
        deserializer.deserialize_u64(self)
    }
}

impl Visitor<'_> for CountSeed {
    type Value = u64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` to be a whole number, 0 or more", self.0)
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
        Ok(value)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<u64, E> {
        u64::try_from(value).map_err(|_| {
            E::custom(format!(
                "`{}` is {value}; it must be a whole number, 0 or more",
                self.0
            ))
        })
    }
}

/// `include`: relationship name to its selection.
struct IncludesSeed<'t>(&'t IncludeTable);

impl<'de> DeserializeSeed<'de> for IncludesSeed<'_> {
    type Value = Vec<IncludeCall>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Vec<IncludeCall>, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for IncludesSeed<'_> {
    type Value = Vec<IncludeCall>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of relationships")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<IncludeCall>, A::Error> {
        let mut out: Vec<IncludeCall> = Vec::with_capacity(map.size_hint().unwrap_or(1));
        while let Some(Key(name)) = map.next_key()? {
            let Some((index, relationship, include)) = self.0.0.get_full(&*name) else {
                return Err(A::Error::custom(format!(
                    "unknown include `{name}`; the includes are {}",
                    quoted_list(self.0.0.keys().map(RelationshipName::as_str))
                )));
            };
            if out.iter().any(|call| call.index == index) {
                return Err(A::Error::custom(format!("include `{name}` is given twice")));
            }
            out.push(map.next_value_seed(IncludeSeed {
                index,
                name: relationship,
                include,
            })?);
        }
        Ok(out)
    }
}

/// One include's selection: `fields`, and for an array relationship `where`,
/// `order_by`, `limit` and `offset` over its target.
struct IncludeSeed<'t> {
    index: usize,
    name: &'t RelationshipName,
    include: &'t Include,
}

impl<'de> DeserializeSeed<'de> for IncludeSeed<'_> {
    type Value = IncludeCall;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<IncludeCall, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for IncludeSeed<'_> {
    type Value = IncludeCall;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "an object selecting from include `{}`", self.name)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<IncludeCall, A::Error> {
        let tables = &*self.include.tables;
        let array = self.include.array;
        let mut call = IncludeCall {
            index: self.index,
            fields: None,
            filter: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None,
        };
        let mut given = 0u8;
        while let Some(Key(name)) = map.next_key()? {
            let argument = match &*name {
                "fields" if !tables.fields.0.is_empty() => FIELDS,
                "where" if array && !tables.filters.fields.is_empty() => WHERE,
                "order_by" if array && !tables.order_fields.is_empty() => ORDER_BY,
                "limit" if array => LIMIT,
                "offset" if array => OFFSET,
                _ => {
                    let mut allowed = Vec::new();
                    if !tables.fields.0.is_empty() {
                        allowed.push("fields");
                    }
                    if array {
                        if !tables.filters.fields.is_empty() {
                            allowed.push("where");
                        }
                        if !tables.order_fields.is_empty() {
                            allowed.push("order_by");
                        }
                        allowed.extend(["limit", "offset"]);
                    }
                    return Err(A::Error::custom(format!(
                        "include `{}` has no argument `{name}`; its arguments are {}",
                        self.name,
                        quoted_list(allowed.into_iter())
                    )));
                }
            };
            if given & argument != 0 {
                return Err(A::Error::custom(format!(
                    "argument `{name}` of include `{}` is given twice",
                    self.name
                )));
            }
            given |= argument;
            match argument {
                FIELDS => call.fields = Some(map.next_value_seed(FieldsSeed(&tables.fields))?),
                WHERE => {
                    call.filter = map.next_value_seed(WhereSeed {
                        tables,
                        relationships: None,
                        required: None,
                    })?;
                }
                ORDER_BY => call.order_by = map.next_value_seed(OrderBySeed(tables))?,
                LIMIT => {
                    let limit = map.next_value_seed(CountSeed("limit"))?;
                    tables.limits.limit(Some(limit)).map_err(|message| {
                        A::Error::custom(format!("include `{}`: {message}", self.name))
                    })?;
                    call.limit = Some(limit);
                }
                _ => call.offset = Some(map.next_value_seed(CountSeed("offset"))?),
            }
        }
        Ok(call)
    }
}

/// `args`: the model's arguments, as literals checked against their types.
struct ArgsSeed<'t>(&'t ArgTable);

impl<'de> DeserializeSeed<'de> for ArgsSeed<'_> {
    type Value = IndexMap<ArgumentName, Value>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<IndexMap<ArgumentName, Value>, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ArgsSeed<'_> {
    type Value = IndexMap<ArgumentName, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of the model's arguments")
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<IndexMap<ArgumentName, Value>, A::Error> {
        let mut out = IndexMap::with_capacity(self.0.0.len());
        while let Some(Key(name)) = map.next_key()? {
            let Some(arg) = self.0.0.iter().find(|arg| arg.name.as_str() == name) else {
                return Err(A::Error::custom(format!(
                    "the model has no argument `{name}`; its arguments are {}",
                    quoted_list(self.0.0.iter().map(|arg| arg.name.as_str()))
                )));
            };
            if out.contains_key(&arg.name) {
                return Err(A::Error::custom(format!("`args.{name}` is given twice")));
            }
            let value = map.next_value_seed(LiteralSeed {
                value_type: &arg.value_type,
                place: Place::ModelArgument(&name),
            })?;
            out.insert(arg.name.clone(), Value::Literal(value));
        }
        if let Some(missing) = self
            .0
            .0
            .iter()
            .find(|arg| arg.required() && !out.contains_key(&arg.name))
        {
            return Err(A::Error::custom(format!(
                "`args.{}` is required",
                missing.name
            )));
        }
        Ok(out)
    }
}

#[path = "decode_command.rs"]
mod command;

#[path = "decode_aggregate.rs"]
mod aggregate;

#[path = "decode_compact.rs"]
mod compact;

#[cfg(test)]
#[path = "decode_tests.rs"]
mod tests;
