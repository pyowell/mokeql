//! Compiled per-model tools: the tables each tool is decoded with (ADR 0016,
//! "Compiled tools: a typed decoder per tool"), built once per role in
//! `Catalog::new` from the role's [`RoleView`].
//!
//! The JSON Schema of each tool is written from these same tables
//! (`schema.rs`), so a schema cannot list something the decoder (`decode.rs`)
//! refuses, or the reverse.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bytes::Bytes;
use indexmap::IndexMap;
use metadata_resolve::{
    Qualified, QualifiedBaseType, QualifiedTypeName, QualifiedTypeReference, RelationshipTarget,
};
use open_dds::aggregates::AggregationFunctionName;
use open_dds::arguments::ArgumentName;
use open_dds::commands::CommandName;
use open_dds::data_connector::DataConnectorName;
use open_dds::models::ModelName;
use open_dds::permissions::Role;
use open_dds::query::ComparisonOperator;
use open_dds::relationships::RelationshipName;
use open_dds::types::{FieldName, InbuiltType, OperatorName};
use plan_types::{CommandReturnKind, ProcessResponseAs};
use rowset_writer::{
    Cardinality, CommandShape, FieldSource, OutputShape, ResponseConfig, RootShape,
};

use crate::catalog::Warning;
use crate::compact::{CallCommand, DescribeModel, QueryTables};
use crate::names::{MAX_TOOL_NAME, cut, snake_case};
use crate::schema;
use crate::settings::McpSettings;
use crate::visibility::{ArgumentView, FunctionView, ModelView, RoleView, VisibleField, is_array};

/// The fixed arguments of the per-model tools. A flat argument or a key
/// argument with one of these names is not generated.
pub(crate) const FIXED_ARGUMENTS: [&str; 9] = [
    "fields",
    "where",
    "order_by",
    "limit",
    "offset",
    "include",
    "args",
    "aggregates",
    "group_by",
];

/// One tool of a role's catalog.
#[derive(Debug, Clone)]
pub(crate) enum CompiledTool {
    /// `query_<model>`.
    Query(Arc<ModelTool>),
    /// `get_<model>_by_<key>`: the index of its key in [`ModelTool::keys`].
    GetByKey(Arc<ModelTool>, usize),
    /// `aggregate_<model>`.
    Aggregate(AggregateTool),
    /// `<command>`, a function.
    Command(Arc<CommandTool>),
    /// Compact mode's `list_models`: its whole `CallToolResult`, prebuilt.
    ListModels(Bytes),
    /// Compact mode's `describe_model`: each model's card, prebuilt.
    DescribeModel(Arc<DescribeModel>),
    /// Compact mode's `query`: the tables its guardrail walk reads.
    CompactQuery(Arc<QueryTables>),
    /// Compact mode's `call_command`: the role's functions.
    CallCommand(Arc<CallCommand>),
}

/// What a per-model tool is decoded with.
#[derive(Debug, Clone)]
pub(crate) struct ModelTool {
    /// The model's own tables, shared with the tools that include or filter through it.
    pub tables: Arc<ModelTables>,
    /// Relationships `where` may cross, to the target's own tables (one level).
    pub relationship_filters: IndexMap<RelationshipName, Arc<ModelTables>>,
    /// The flat equality arguments, by argument name.
    pub flat_args: FlatArgs,
    /// Relationships `include` may name (one level).
    pub includes: IncludeTable,
    /// The model's arguments the role gives (`args`).
    pub args: ArgTable,
    /// The unique identifiers the role can look rows up by.
    pub keys: Vec<UniqueKey>,
    /// The output of `query_<model>` when the call names no `fields` and no `include`.
    pub default_rows: Arc<RootShape>,
    /// The output of `get_<model>_by_<key>` when the call names no `fields` and no `include`.
    pub default_row: Arc<RootShape>,
    /// About how many bytes one row of the default output takes, for sizing a
    /// call's reply buffer before the rows are written.
    pub row_bytes: usize,
}

/// What a row's value is guessed to take per field, besides its key: a short
/// string or a number, the quotes, the colon and the comma.
const FIELD_VALUE_BYTES: usize = 16;

/// What one group of `aggregate_<model>`, or its one object of aggregates, is
/// guessed to take: a group key and a few aggregates.
const AGGREGATE_ROW_BYTES: usize = 128;

/// What one row of compact `query` or `call_command` is guessed to take: the
/// fields are known only from the call.
const COMPACT_ROW_BYTES: usize = 256;

impl CompiledTool {
    /// About how many bytes one row (or one group, or the one object of
    /// aggregates) of this tool's output takes.
    pub(crate) fn row_bytes(&self) -> usize {
        match self {
            CompiledTool::Query(tool) | CompiledTool::GetByKey(tool, _) => tool.row_bytes,
            CompiledTool::Command(tool) => tool.row_bytes,
            CompiledTool::Aggregate(_) => AGGREGATE_ROW_BYTES,
            CompiledTool::CompactQuery(_) | CompiledTool::CallCommand(_) => COMPACT_ROW_BYTES,
            // Answered from prebuilt bytes: nothing is written.
            CompiledTool::ListModels(_) | CompiledTool::DescribeModel(_) => 0,
        }
    }
}

/// A model's tables: what a tool reads of it, and what an include of it reads.
#[derive(Debug, Clone)]
pub(crate) struct ModelTables {
    pub target: Qualified<ModelName>,
    /// The connector the model reads through, for the JSON types of custom scalars.
    pub data_connector: Qualified<DataConnectorName>,
    pub fields: FieldTable,
    /// The JSON type of each field's values, by field index: what a flat or key argument takes.
    pub field_types: Vec<ValueType>,
    pub filters: FilterTable,
    /// The fields `order_by` may name, as indexes into `fields`.
    pub order_fields: FieldSet,
    pub limits: Limits,
}

/// The role-visible fields, in declared order; a field's index is its position.
#[derive(Debug, Default, Clone)]
pub(crate) struct FieldTable(pub IndexMap<FieldName, QualifiedTypeReference>);

impl FieldTable {
    /// The name of the field at `index`.
    pub fn name(&self, index: usize) -> &str {
        self.0
            .get_index(index)
            .map_or("", |(name, _)| name.as_str())
    }

    fn new(fields: &[VisibleField<'_>]) -> Self {
        Self(
            fields
                .iter()
                .map(|field| (field.name.clone(), field.definition.field_type.clone()))
                .collect(),
        )
    }
}

/// The fields `where` compares, with their operators.
#[derive(Debug, Default, Clone)]
pub(crate) struct FilterTable {
    /// In declared order, so by ascending field index.
    pub fields: Vec<FieldFilter>,
    /// Whether `_and`, `_or` and `_not` are allowed.
    pub logical_operators: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct FieldFilter {
    /// Index into the [`FieldTable`].
    pub field: usize,
    /// The operators of the field's boolean expression type, by name (so in
    /// the boolean expression type's order), each with its argument type.
    pub operators: Arc<[FilterOperator]>,
}

/// One operator `where` takes on a field.
#[derive(Debug, Clone)]
pub(crate) struct FilterOperator {
    pub name: OperatorName,
    /// The JSON type of its argument.
    pub argument: ValueType,
    /// What the decoder sends the planner: `Equals` for the operator the
    /// connector maps to its equality operator, `Custom(name)` for the others
    /// (ADR 0016, `plan/src/filter.rs`).
    pub planned: ComparisonOperator,
}

/// A set of field indexes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct FieldSet(Vec<u64>);

impl FieldSet {
    pub fn insert(&mut self, index: usize) {
        let word = index / 64;
        if self.0.len() <= word {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1 << (index % 64);
    }

    pub fn contains(&self, index: usize) -> bool {
        self.0
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|word| *word == 0)
    }

    /// The indexes in the set, ascending.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(word_index, word)| {
            (0..64)
                .filter(move |bit| word & (1u64 << bit) != 0)
                .map(move |bit| word_index * 64 + bit)
        })
    }
}

/// The JSON values an argument, a field or an operator takes: the one rule
/// both the input schemas (`schema.rs`, its `type` keys) and the decoder (its
/// type check) read. Custom scalars take the JSON type of their
/// representation on the model's connector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ValueType {
    /// Anything: JSON, geometry, or a scalar with no representation.
    Any,
    Boolean,
    Integer,
    Number,
    String,
    /// `Int64` and `BigInteger`: numbers on some connectors, strings on others.
    IntegerOrString,
    /// `BigDecimal`.
    NumberOrString,
    /// A string, one of these.
    Enum(Arc<[String]>),
    /// An object type's value.
    Object,
    List(Box<ValueType>),
}

impl ValueType {
    /// The JSON type of a value of `type_reference`.
    pub fn of(
        metadata: &metadata_resolve::Metadata,
        type_reference: &QualifiedTypeReference,
        data_connector: &Qualified<DataConnectorName>,
    ) -> ValueType {
        match &type_reference.underlying_type {
            QualifiedBaseType::List(inner) => {
                ValueType::List(Box::new(Self::of(metadata, inner, data_connector)))
            }
            QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(inbuilt)) => match inbuilt {
                InbuiltType::String | InbuiltType::ID => ValueType::String,
                InbuiltType::Int => ValueType::Integer,
                InbuiltType::Float => ValueType::Number,
                InbuiltType::Boolean => ValueType::Boolean,
            },
            QualifiedBaseType::Named(QualifiedTypeName::Custom(name)) => {
                if metadata.object_types.contains_key(name) {
                    return ValueType::Object;
                }
                let Some(scalar) = metadata.scalar_types.get(name) else {
                    return ValueType::Any;
                };
                let representation = scalar.representations.get(data_connector).or_else(|| {
                    match scalar.representations.len() {
                        1 => scalar.representations.values().next(),
                        _ => None,
                    }
                });
                representation.map_or(ValueType::Any, Self::of_representation)
            }
        }
    }

    fn of_representation(representation: &ndc_models::TypeRepresentation) -> ValueType {
        use ndc_models::TypeRepresentation as R;
        match representation {
            R::Boolean => ValueType::Boolean,
            R::String | R::UUID | R::Date | R::Timestamp | R::TimestampTZ | R::Bytes => {
                ValueType::String
            }
            R::Int8 | R::Int16 | R::Int32 => ValueType::Integer,
            R::Float32 | R::Float64 => ValueType::Number,
            R::Int64 | R::BigInteger => ValueType::IntegerOrString,
            R::BigDecimal => ValueType::NumberOrString,
            R::Enum { one_of } => ValueType::Enum(one_of.iter().cloned().collect()),
            R::Geography | R::Geometry | R::JSON => ValueType::Any,
        }
    }

    /// Whether `value` is one of these values. `null` is only `Any`'s, as the
    /// schemas say.
    pub fn accepts(&self, value: &serde_json::Value) -> bool {
        use serde_json::Value as J;
        match (self, value) {
            (ValueType::Any, _)
            | (ValueType::Boolean, J::Bool(_))
            | (ValueType::Number | ValueType::NumberOrString, J::Number(_))
            | (
                ValueType::String | ValueType::IntegerOrString | ValueType::NumberOrString,
                J::String(_),
            )
            | (ValueType::Object, J::Object(_)) => true,
            (ValueType::Integer | ValueType::IntegerOrString, J::Number(number)) => {
                number.is_i64() || number.is_u64()
            }
            (ValueType::Enum(values), J::String(value)) => values.iter().any(|v| v == value),
            (ValueType::List(inner), J::Array(items)) => {
                items.iter().all(|item| inner.accepts(item))
            }
            _ => false,
        }
    }

    /// What an error says the value must be: "an integer", "an array of strings".
    pub fn describe(&self) -> String {
        match self {
            ValueType::Any => "any value".to_owned(),
            ValueType::Boolean => "a boolean".to_owned(),
            ValueType::Integer => "an integer".to_owned(),
            ValueType::Number => "a number".to_owned(),
            ValueType::String => "a string".to_owned(),
            ValueType::IntegerOrString => "an integer or a string".to_owned(),
            ValueType::NumberOrString => "a number or a string".to_owned(),
            ValueType::Enum(values) => format!("one of {}", quoted_list(values.iter())),
            ValueType::Object => "an object".to_owned(),
            ValueType::List(inner) => {
                let inner = inner.describe();
                let inner = inner
                    .strip_prefix("an ")
                    .or_else(|| inner.strip_prefix("a "))
                    .unwrap_or(&inner);
                format!("an array of {inner}")
            }
        }
    }
}

/// `"a", "b", "c"`: how an error names the allowed values.
pub(crate) fn quoted_list<S: AsRef<str>>(values: impl Iterator<Item = S>) -> String {
    let mut out = String::new();
    for (i, value) in values.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('"');
        out.push_str(value.as_ref());
        out.push('"');
    }
    out
}

/// Flat equality arguments: argument name to field index.
#[derive(Debug, Default, Clone)]
pub(crate) struct FlatArgs(pub IndexMap<Box<str>, usize>);

/// Relationships `include` may name.
#[derive(Debug, Default, Clone)]
pub(crate) struct IncludeTable(pub IndexMap<RelationshipName, Include>);

#[derive(Debug, Clone)]
pub(crate) struct Include {
    /// An array relationship takes `where`, `order_by`, `limit` and `offset`;
    /// an object relationship only `fields`.
    pub array: bool,
    pub tables: Arc<ModelTables>,
}

/// Row limits and required filters, checked during the decode. Filled from
/// `McpSettings` for the current role.
#[derive(Debug, Clone)]
pub(crate) struct Limits {
    pub default_limit: u32,
    pub max_limit: u32,
    /// Fields a top-level conjunct must compare.
    pub required_filters: FieldSet,
}

impl Limits {
    /// The row limit a call gets: `default_limit` when it gives none, an error
    /// naming the maximum when it gives more than `max_limit`. Every limit
    /// check (a tool's, an include's, compact `query`'s) is this one.
    pub fn limit(&self, given: Option<u64>) -> Result<u64, String> {
        match given {
            None => Ok(u64::from(self.default_limit)),
            Some(limit) if limit > u64::from(self.max_limit) => Err(format!(
                "limit {limit} is over the maximum of {}",
                self.max_limit
            )),
            Some(limit) => Ok(limit),
        }
    }

    /// `Err` with the first required field that no top-level conjunct compares.
    pub fn check_required_filters(&self, compared: &FieldSet) -> Result<(), usize> {
        match self
            .required_filters
            .iter()
            .find(|field| !compared.contains(*field))
        {
            Some(field) => Err(field),
            None => Ok(()),
        }
    }
}

/// Arguments of a model or a command, in declared order.
#[derive(Debug, Default, Clone)]
pub(crate) struct ArgTable(pub Vec<Arg>);

#[derive(Debug, Clone)]
pub(crate) struct Arg {
    pub name: ArgumentName,
    pub argument_type: QualifiedTypeReference,
    /// The JSON type of its value.
    pub value_type: ValueType,
    pub description: Option<String>,
}

impl Arg {
    /// A non-nullable argument must be given.
    pub fn required(&self) -> bool {
        !self.argument_type.nullable
    }
}

impl ArgTable {
    pub fn any_required(&self) -> bool {
        self.0.iter().any(Arg::required)
    }
}

/// One unique identifier: each of its fields is a required argument.
#[derive(Debug, Clone)]
pub(crate) struct UniqueKey {
    /// Argument name and field index, in the identifier's order.
    pub args: Vec<(Box<str>, usize)>,
}

/// `aggregate_<model>`: the model's tables and the functions its AggregateExpression allows.
#[derive(Debug, Clone)]
pub(crate) struct AggregateTool {
    pub model: Arc<ModelTool>,
    pub functions: Arc<AggregateTable>,
    /// Whether the model's connector groups (`group_by`): a connector without
    /// the capability gets no `group_by` argument.
    pub group_by: bool,
}

#[derive(Debug, Default)]
pub(crate) struct AggregateTable {
    /// Whether `count` of rows is allowed.
    pub count: bool,
    /// Per aggregatable field the role sees, in declared order.
    pub fields: Vec<AggregateField>,
}

#[derive(Debug)]
pub(crate) struct AggregateField {
    pub field: usize,
    pub functions: Vec<AggregationFunctionName>,
    pub count_distinct: bool,
}

/// `<command>`: a function the role may execute.
#[derive(Debug)]
pub(crate) struct CommandTool {
    pub target: Qualified<CommandName>,
    pub args: ArgTable,
    /// The visible fields of the object it returns; `None` for a scalar result.
    pub output_fields: Option<FieldTable>,
    /// Whether the tool takes `fields`: it returns an object, and no argument
    /// of the command is named `fields`.
    pub fields_argument: bool,
    /// The output of a call that names no `fields`: every visible field of
    /// the object (or objects) it returns, or the value as it is.
    pub default_shape: Arc<RootShape>,
    /// How execution reads the function's `RowSet`, as `/graphql` reads it.
    pub process_response_as: ProcessResponseAs,
    /// About how many bytes its default output takes (one object's worth for
    /// an object or a list of them, a short value otherwise).
    pub row_bytes: usize,
}

/// What compiling a role's tools reads, and where its warnings go.
pub(crate) struct Ctx<'a> {
    pub metadata: &'a metadata_resolve::Metadata,
    pub role: &'a Role,
    pub settings: &'a McpSettings,
    pub warnings: &'a mut BTreeSet<Warning>,
}

impl Ctx<'_> {
    /// `text` cut to `max_description_chars`, with a warning when it was cut.
    pub fn describe<'t>(&mut self, tool: &str, what: &str, text: &'t str) -> Cow<'t, str> {
        let text = cut(text, self.settings.max_description_chars);
        if matches!(text, Cow::Owned(_)) {
            self.warnings.insert(Warning::DescriptionCut {
                tool: tool.to_owned(),
                what: what.to_owned(),
            });
        }
        text
    }
}

/// A role's tools, in listing order, and the JSON array of their `tools/list` entries.
pub(crate) struct RoleTools {
    pub tools: IndexMap<Box<str>, CompiledTool>,
    pub list: Vec<u8>,
}

impl RoleTools {
    /// Whether a tool named `name` may join the list: a warning, and false,
    /// when the name is too long or taken.
    fn admit(&self, ctx: &mut Ctx<'_>, name: &str) -> bool {
        if name.len() > MAX_TOOL_NAME {
            ctx.warnings.insert(Warning::ToolNameTooLong {
                role: ctx.role.clone(),
                tool: name.to_owned(),
            });
            return false;
        }
        if self.tools.contains_key(name) {
            ctx.warnings.insert(Warning::ToolNameClash {
                role: ctx.role.clone(),
                tool: name.to_owned(),
            });
            return false;
        }
        true
    }

    /// Adds a tool whose `tools/list` entry is `json`.
    pub(crate) fn push(&mut self, name: &str, tool: CompiledTool, json: &[u8]) {
        self.list
            .push(if self.tools.is_empty() { b'[' } else { b',' });
        self.list.extend_from_slice(json);
        self.tools.insert(name.into(), tool);
    }
}

/// The tools of one model, built once and shared by every role that sees the
/// model the same way: the same fields, relationships (and their targets'
/// fields) and arguments. Roles mostly fall into a few such views, so this
/// keeps the catalog build from growing with the number of roles. Roles with their own
/// McpConfig settings are isolated by [`model_key`] for both tools and cards.
pub(crate) struct BuiltModel {
    /// Each tool, with its `tools/list` entry.
    tools: Vec<(String, CompiledTool, Vec<u8>)>,
    /// The warnings of the build, given again to each role that reuses it.
    warnings: Vec<Warning>,
}

/// [`BuiltModel`]s by the view they were built from ([`model_key`]).
pub(crate) type ModelCache = HashMap<ModelKey, BuiltModel>;
pub(crate) type ModelKey = (String, Option<Arc<crate::visibility::Filtered>>);

/// Everything of a role's view that a model's tools are built from: the
/// model, its visible fields, its relationships with each target's visible
/// fields, and its unpreset arguments.
pub(crate) fn model_key(view: &RoleView<'_>, model: &ModelView<'_>) -> ModelKey {
    use std::fmt::Write;
    let mut key = String::with_capacity(256);
    let _ = write!(key, "{}", model.model.model.name);
    // The caches live for one catalog build. The override index identifies the
    // entire resolved policy (exposure, limits and descriptions) in that build.
    // Roles using the common settings keep the original key byte for byte.
    if let Some(index) = view.override_index {
        let _ = write!(key, "\u{5}{index}");
    }
    let fields = |key: &mut String, model: &ModelView<'_>| {
        if view.has_context {
            let _ = write!(
                key,
                "\u{7}{},{}",
                model.limits.default_limit, model.limits.max_limit
            );
            for index in model.limits.required_filters.iter() {
                let _ = write!(key, ",{index}");
            }
        }
        for field in &model.fields {
            key.push('\u{1}');
            key.push_str(field.name.as_str());
        }
    };
    fields(&mut key, model);
    for relationship in &model.relationships {
        let target = &view.models[relationship.target_model];
        let _ = write!(
            key,
            "\u{2}{}\u{3}{}\u{3}{}",
            relationship.name, target.model.model.name, relationship.comparable
        );
        fields(&mut key, target);
    }
    for argument in &model.arguments {
        key.push('\u{4}');
        key.push_str(argument.name.as_str());
    }
    // OpenDD descriptions can be withheld when they refer to hidden names.
    // The text itself is fixed for this metadata version.
    if view.has_context {
        key.push('\u{6}');
        for present in std::iter::once(model.description.is_some())
            .chain(model.fields.iter().map(|f| f.description.is_some()))
            .chain(model.relationships.iter().map(|r| r.description.is_some()))
            .chain(model.arguments.iter().map(|a| a.description.is_some()))
        {
            key.push(if present { '1' } else { '0' });
        }
    }
    (key, model.context.clone())
}

/// Compiles every per-model tool the role's view allows, and writes the
/// `tools` array of its `tools/list` result. A model whose view another role
/// already had reuses that role's tools from `cache`.
pub(crate) fn compile(ctx: &mut Ctx<'_>, view: &RoleView<'_>, cache: &mut ModelCache) -> RoleTools {
    let mut tables: Vec<Option<Arc<ModelTables>>> = vec![None; view.models.len()];

    let mut out = RoleTools {
        tools: IndexMap::new(),
        list: Vec::with_capacity(1536 * 2 * view.models.len() + 2),
    };
    for (index, model) in view.models.iter().enumerate() {
        let built = cache
            .entry(model_key(view, model))
            .or_insert_with(|| build_model(ctx, view, index, &mut tables));
        for warning in &built.warnings {
            ctx.warnings.insert(warning.clone().for_role(ctx.role));
        }
        for (name, tool, json) in &built.tools {
            if out.admit(ctx, name) {
                out.push(name, tool.clone(), json);
            }
        }
    }
    for function in &view.functions {
        let command = &function.command.command;
        let name = snake_case(command.name.name.as_str());
        if out.admit(ctx, &name) {
            let tool = CompiledTool::Command(Arc::new(command_tool(ctx, function)));
            let mut json = Vec::with_capacity(1024);
            schema::write_tool(
                &mut json,
                ctx,
                &name,
                &tool,
                function.description,
                function.context.as_deref(),
            );
            out.push(&name, tool, &json);
        }
    }
    if out.tools.is_empty() {
        out.list.push(b'[');
    }
    out.list.push(b']');
    out
}

/// The tables of `view.models[index]`, built on first use.
fn tables_of(
    metadata: &metadata_resolve::Metadata,
    view: &RoleView<'_>,
    tables: &mut [Option<Arc<ModelTables>>],
    index: usize,
) -> Arc<ModelTables> {
    tables[index]
        .get_or_insert_with(|| Arc::new(model_tables(metadata, &view.models[index])))
        .clone()
}

/// Builds the tools of `view.models[index]` and their `tools/list` entries.
fn build_model(
    ctx: &mut Ctx<'_>,
    view: &RoleView<'_>,
    index: usize,
    tables: &mut [Option<Arc<ModelTables>>],
) -> BuiltModel {
    let mut warnings = BTreeSet::new();
    let ctx = &mut Ctx {
        metadata: ctx.metadata,
        role: ctx.role,
        settings: ctx.settings,
        warnings: &mut warnings,
    };
    let model = &view.models[index];
    let own = tables_of(ctx.metadata, view, tables, index);
    let targets: Vec<Arc<ModelTables>> = model
        .relationships
        .iter()
        .map(|relationship| tables_of(ctx.metadata, view, tables, relationship.target_model))
        .collect();
    let snake = snake_case(model.model.model.name.name.as_str());
    let tool = Arc::new(model_tool(ctx, model, &own, &targets, &snake));

    let mut tools = vec![(
        format!("query_{snake}"),
        CompiledTool::Query(tool.clone()),
        model.description,
    )];
    for (index, key) in tool.keys.iter().enumerate() {
        let key_name = key
            .args
            .iter()
            .map(|(arg, _)| &**arg)
            .collect::<Vec<_>>()
            .join("_and_");
        tools.push((
            format!("get_{snake}_by_{key_name}"),
            CompiledTool::GetByKey(tool.clone(), index),
            None,
        ));
    }
    if let Some(functions) = aggregate_table(ctx.metadata, model, &own) {
        tools.push((
            format!("aggregate_{snake}"),
            CompiledTool::Aggregate(AggregateTool {
                model: tool,
                functions: Arc::new(functions),
                group_by: supports_grouping(model),
            }),
            None,
        ));
    }
    let tools = tools
        .into_iter()
        .map(|(name, tool, description)| {
            let mut json = Vec::with_capacity(2048);
            schema::write_tool(
                &mut json,
                ctx,
                &name,
                &tool,
                description,
                model.context.as_deref(),
            );
            (name, tool, json)
        })
        .collect();
    BuiltModel {
        tools,
        warnings: warnings.into_iter().collect(),
    }
}

fn model_tables(metadata: &metadata_resolve::Metadata, model: &ModelView<'_>) -> ModelTables {
    let data_connector = &model.source.data_connector.name;
    let mut filters = FilterTable {
        fields: Vec::new(),
        logical_operators: model.logical_operators,
    };
    let mut order_fields = FieldSet::default();
    for (index, field) in model.fields.iter().enumerate() {
        if let Some(comparison) = field.comparison {
            let operators = comparison
                .operators
                .iter()
                .map(|(name, argument_type)| FilterOperator {
                    name: name.clone(),
                    argument: ValueType::of(metadata, argument_type, data_connector),
                    planned: if field.eq_operator == Some(name) {
                        ComparisonOperator::Equals
                    } else {
                        ComparisonOperator::Custom(name.clone())
                    },
                })
                .collect();
            filters.fields.push(FieldFilter {
                field: index,
                operators,
            });
        }
        if field.orderable {
            order_fields.insert(index);
        }
    }
    ModelTables {
        target: model.model.model.name.clone(),
        data_connector: data_connector.clone(),
        fields: FieldTable::new(&model.fields),
        field_types: model
            .fields
            .iter()
            .map(|field| ValueType::of(metadata, &field.definition.field_type, data_connector))
            .collect(),
        filters,
        order_fields,
        limits: (*model.limits).clone(),
    }
}

fn model_tool(
    ctx: &mut Ctx<'_>,
    model: &ModelView<'_>,
    own: &Arc<ModelTables>,
    targets: &[Arc<ModelTables>],
    snake: &str,
) -> ModelTool {
    let relationship_filters = model
        .relationships
        .iter()
        .zip(targets)
        .filter(|(relationship, _)| relationship.comparable)
        .map(|(relationship, target)| (relationship.name.clone(), target.clone()))
        .collect();
    let includes = IncludeTable(
        model
            .relationships
            .iter()
            .zip(targets)
            .map(|(relationship, target)| {
                (
                    relationship.name.clone(),
                    Include {
                        array: is_array(relationship),
                        tables: target.clone(),
                    },
                )
            })
            .collect(),
    );

    // Flat equality arguments: the fields of the unique identifiers and the
    // source fields of the model's relationships, when `where` can compare
    // them with equality.
    let mut candidates: BTreeSet<&FieldName> = model
        .model
        .model
        .unique_identifiers
        .iter()
        .flat_map(IndexMap::keys)
        .collect();
    for relationship in model.object_type.relationship_fields.values() {
        if let RelationshipTarget::Model(target) = &relationship.target {
            candidates.extend(
                target
                    .mappings
                    .iter()
                    .map(|mapping| &mapping.source_field.field_name),
            );
        }
    }
    let query_name = format!("query_{snake}");
    let mut flat_args = FlatArgs::default();
    for (index, field) in model.fields.iter().enumerate() {
        if field.comparison.is_none() || !field.equality || !candidates.contains(field.name) {
            continue;
        }
        let argument = snake_case(field.name.as_str());
        if FIXED_ARGUMENTS.contains(&argument.as_str())
            || flat_args.0.contains_key(argument.as_str())
        {
            ctx.warnings.insert(Warning::ArgumentNameClash {
                role: ctx.role.clone(),
                tool: query_name.clone(),
                argument,
            });
            continue;
        }
        flat_args.0.insert(argument.into_boxed_str(), index);
    }

    // Unique identifiers: every field visible and comparable with equality.
    let mut keys = Vec::new();
    'keys: for identifier in &model.model.model.unique_identifiers {
        let mut args: Vec<(Box<str>, usize)> = Vec::with_capacity(identifier.len());
        for field_name in identifier.keys() {
            let Some(index) = own.fields.0.get_index_of(field_name) else {
                continue 'keys;
            };
            if !model.fields[index].equality {
                continue 'keys;
            }
            let argument = snake_case(field_name.as_str());
            if matches!(argument.as_str(), "fields" | "include")
                || args.iter().any(|(name, _)| **name == *argument)
            {
                ctx.warnings.insert(Warning::ArgumentNameClash {
                    role: ctx.role.clone(),
                    tool: format!(
                        "get_{snake}_by_{}",
                        identifier
                            .keys()
                            .map(|field| snake_case(field.as_str()))
                            .collect::<Vec<_>>()
                            .join("_and_")
                    ),
                    argument,
                });
                continue 'keys;
            }
            args.push((argument.into_boxed_str(), index));
        }
        keys.push(UniqueKey { args });
    }

    let shape = fields_shape(&own.fields);
    let row_bytes = object_bytes(&own.fields);
    ModelTool {
        tables: own.clone(),
        relationship_filters,
        flat_args,
        includes,
        args: arg_table(
            ctx.metadata,
            &model.arguments,
            model.context.as_deref(),
            &own.data_connector,
        ),
        keys,
        default_rows: Arc::new(RootShape::Rows {
            shape: shape.clone(),
            cardinality: Cardinality::Many,
        }),
        default_row: Arc::new(RootShape::Rows {
            shape,
            cardinality: Cardinality::One,
        }),
        row_bytes,
    }
}

/// The output object of every visible field, in declared order: the key is
/// the field name, which is also its alias in the `QueryRequest`, so the
/// column the planner reads it into.
pub(crate) fn fields_shape(fields: &FieldTable) -> OutputShape {
    OutputShape::object(
        fields
            .0
            .keys()
            .map(|name| (name.to_string(), FieldSource::Column(name.as_str().into())))
            .collect(),
    )
}

fn arg_table(
    metadata: &metadata_resolve::Metadata,
    arguments: &[ArgumentView<'_>],
    context: Option<&crate::visibility::Filtered>,
    data_connector: &Qualified<DataConnectorName>,
) -> ArgTable {
    ArgTable(
        arguments
            .iter()
            .map(|argument| Arg {
                name: argument.name.clone(),
                argument_type: argument.argument_type.clone(),
                value_type: ValueType::of(metadata, argument.argument_type, data_connector),
                description: crate::visibility::description(
                    argument.description,
                    context
                        .and_then(|c| c.arguments.get(argument.name))
                        .map(String::as_str),
                )
                .map(std::borrow::Cow::into_owned),
            })
            .collect(),
    )
}

/// Whether the model's connector can group (NDC `query.aggregates.group_by`).
/// The planner does not check it, so a `group_by` the catalog offered on a
/// connector without it would fail at the connector.
fn supports_grouping(model: &ModelView<'_>) -> bool {
    model.model.model.source.as_ref().is_some_and(|source| {
        source
            .data_connector
            .capabilities
            .supports_aggregates
            .as_ref()
            .is_some_and(|aggregates| aggregates.supports_grouping.is_some())
    })
}

/// The functions the model's AggregateExpression allows, per field the role sees.
fn aggregate_table(
    metadata: &metadata_resolve::Metadata,
    model: &ModelView<'_>,
    own: &ModelTables,
) -> Option<AggregateTable> {
    let expression = metadata
        .aggregate_expressions
        .get(model.model.model.aggregate_expression.as_ref()?)?;
    let mut table = AggregateTable {
        count: expression.count.enable,
        fields: Vec::new(),
    };
    for aggregatable in &expression.operand.aggregatable_fields {
        let Some(field) = own.fields.0.get_index_of(&aggregatable.field_name) else {
            continue;
        };
        let Some(field_expression) = metadata
            .aggregate_expressions
            .get(&aggregatable.aggregate_expression)
        else {
            continue;
        };
        let functions: Vec<AggregationFunctionName> = field_expression
            .operand
            .aggregation_functions
            .iter()
            .map(|function| function.name.clone())
            .collect();
        let count_distinct = field_expression.count_distinct.enable;
        if !functions.is_empty() || count_distinct {
            table.fields.push(AggregateField {
                field,
                functions,
                count_distinct,
            });
        }
    }
    (table.count || !table.fields.is_empty()).then_some(table)
}

pub(crate) fn command_tool(ctx: &mut Ctx<'_>, function: &FunctionView<'_>) -> CommandTool {
    let command = &function.command.command;
    let clash = function
        .arguments
        .iter()
        .any(|argument| argument.name.as_str() == "fields");
    if clash && function.output_fields.is_some() {
        ctx.warnings.insert(Warning::ArgumentNameClash {
            role: ctx.role.clone(),
            tool: snake_case(command.name.name.as_str()),
            argument: "fields".to_owned(),
        });
    }
    let source = command
        .source
        .as_deref()
        .expect("a function view has a source");
    let output_fields = function.output_fields.as_deref().map(FieldTable::new);
    let (return_kind, cardinality) = match command.output_type.underlying_type {
        QualifiedBaseType::List(_) => (CommandReturnKind::Array, Cardinality::Many),
        QualifiedBaseType::Named(_) => (CommandReturnKind::Object, Cardinality::One),
    };
    let response_config = source.data_connector.response_config.clone();
    let default_shape = Arc::new(command_shape(
        command,
        cardinality,
        output_fields.as_ref().map(fields_shape),
        response_config.as_deref(),
    ));
    let row_bytes = output_fields
        .as_ref()
        .map_or(FIELD_VALUE_BYTES, object_bytes);
    CommandTool {
        fields_argument: function.output_fields.is_some() && !clash,
        target: command.name.clone(),
        args: arg_table(
            ctx.metadata,
            &function.arguments,
            function.context.as_deref(),
            &source.data_connector.name,
        ),
        output_fields,
        default_shape,
        process_response_as: ProcessResponseAs::CommandResponse {
            command_name: Arc::new(command.name.clone()),
            is_nullable: command.output_type.nullable,
            return_kind,
            response_config,
        },
        row_bytes,
    }
}

/// About how many bytes one object of these fields takes, written.
fn object_bytes(fields: &FieldTable) -> usize {
    2 + fields
        .0
        .keys()
        .map(|name| name.as_str().len() + FIELD_VALUE_BYTES)
        .sum::<usize>()
}

/// The root of a function's result, as `/graphql` writes a command root
/// field: the value of the `RowSet`'s one row, through `shape` when the
/// function returns an object (or a list of them), as it is otherwise. With
/// the connector's `responseHeaders`, the value is read from its result
/// field; the headers it forwards are not sent on MCP.
fn command_shape(
    command: &metadata_resolve::Command,
    cardinality: Cardinality,
    shape: Option<OutputShape>,
    response_config: Option<&metadata_resolve::data_connectors::CommandsResponseConfig>,
) -> RootShape {
    RootShape::Command {
        command: CommandShape {
            name: command.name.to_string(),
            shape: shape.unwrap_or_else(|| OutputShape::object(Vec::new())),
            cardinality,
            nullable: command.output_type.nullable,
        },
        response_config: response_config.map(|config| ResponseConfig {
            headers_field: config.headers_field.as_str().to_owned(),
            result_field: config.result_field.as_str().to_owned(),
            forward_headers: config
                .forward_headers
                .iter()
                .map(|header| header.0.clone())
                .collect(),
        }),
    }
}
