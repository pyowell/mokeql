//! Compiled per-model tools: the tables each tool is decoded with (ADR 0016,
//! "Compiled tools: a typed decoder per tool"), built once per role in
//! `Catalog::new` from the role's [`RoleView`].
//!
//! The JSON Schema of each tool is written from these same tables
//! (`schema.rs`), so a schema cannot list something the decoder (#97) refuses,
//! or the reverse. Decoding and calling are not here yet.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use indexmap::IndexMap;
use metadata_resolve::{Qualified, QualifiedTypeReference, RelationshipTarget};
use open_dds::aggregates::AggregationFunctionName;
use open_dds::arguments::ArgumentName;
use open_dds::commands::CommandName;
use open_dds::data_connector::DataConnectorName;
use open_dds::models::ModelName;
use open_dds::permissions::Role;
use open_dds::relationships::RelationshipName;
use open_dds::types::{FieldName, OperatorName};

use crate::catalog::Warning;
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
}

/// What a per-model tool is decoded with.
#[derive(Debug)]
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
}

/// A model's tables: what a tool reads of it, and what an include of it reads.
#[derive(Debug)]
pub(crate) struct ModelTables {
    pub target: Qualified<ModelName>,
    /// The connector the model reads through, for the JSON types of custom scalars.
    pub data_connector: Qualified<DataConnectorName>,
    pub fields: FieldTable,
    pub filters: FilterTable,
    /// The fields `order_by` may name, as indexes into `fields`.
    pub order_fields: FieldSet,
    pub limits: Limits,
}

/// The role-visible fields, in declared order; a field's index is its position.
#[derive(Debug, Default)]
pub(crate) struct FieldTable(pub IndexMap<FieldName, QualifiedTypeReference>);

impl FieldTable {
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
#[derive(Debug, Default)]
pub(crate) struct FilterTable {
    /// In declared order.
    pub fields: Vec<FieldFilter>,
    /// Whether `_and`, `_or` and `_not` are allowed.
    pub logical_operators: bool,
}

#[derive(Debug)]
pub(crate) struct FieldFilter {
    /// Index into the [`FieldTable`].
    pub field: usize,
    /// The operators of the field's boolean expression type, each with its argument type.
    pub operators: Arc<BTreeMap<OperatorName, QualifiedTypeReference>>,
    /// Whether the connector compares it with equality.
    #[allow(dead_code, reason = "read by the decoder (#97)")]
    pub equality: bool,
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
}

/// Flat equality arguments: argument name to field index.
#[derive(Debug, Default)]
pub(crate) struct FlatArgs(pub IndexMap<Box<str>, usize>);

/// Relationships `include` may name.
#[derive(Debug, Default)]
pub(crate) struct IncludeTable(pub IndexMap<RelationshipName, Include>);

#[derive(Debug)]
pub(crate) struct Include {
    /// An array relationship takes `where`, `order_by`, `limit` and `offset`;
    /// an object relationship only `fields`.
    pub array: bool,
    pub tables: Arc<ModelTables>,
}

/// Row limits and required filters, checked during the decode. Filled from
/// `McpSettings` until AgentContext and McpConfig exist (phase 4).
#[derive(Debug, Clone)]
pub(crate) struct Limits {
    pub default_limit: u32,
    pub max_limit: u32,
    /// Fields a top-level conjunct must compare. None before phase 4.
    #[allow(dead_code, reason = "read by the decoder (#97)")]
    pub required_filters: FieldSet,
}

/// Arguments of a model or a command, in declared order.
#[derive(Debug, Default)]
pub(crate) struct ArgTable(pub Vec<Arg>);

#[derive(Debug)]
pub(crate) struct Arg {
    pub name: ArgumentName,
    pub argument_type: QualifiedTypeReference,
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
#[derive(Debug)]
pub(crate) struct UniqueKey {
    /// Argument name and field index, in the identifier's order.
    pub args: Vec<(Box<str>, usize)>,
}

/// `aggregate_<model>`: the model's tables and the functions its AggregateExpression allows.
#[derive(Debug, Clone)]
pub(crate) struct AggregateTool {
    pub model: Arc<ModelTool>,
    pub functions: Arc<AggregateTable>,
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
    pub data_connector: Qualified<DataConnectorName>,
    pub args: ArgTable,
    /// The visible fields of the object it returns; `None` for a scalar result.
    pub output_fields: Option<FieldTable>,
    /// Whether the tool takes `fields`: it returns an object, and no argument
    /// of the command is named `fields`.
    pub fields_argument: bool,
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
    fn push(&mut self, name: &str, tool: CompiledTool, json: &[u8]) {
        self.list
            .push(if self.tools.is_empty() { b'[' } else { b',' });
        self.list.extend_from_slice(json);
        self.tools.insert(name.into(), tool);
    }
}

/// The tools of one model, built once and shared by every role that sees the
/// model the same way: the same fields, relationships (and their targets'
/// fields) and arguments. Roles mostly fall into a few such views, so this
/// keeps the catalog build from growing with the number of roles. Anything
/// else the tools are built from (limits, descriptions, operators) is the same
/// for every role; a per-role value added later must join [`model_key`].
pub(crate) struct BuiltModel {
    /// Each tool, with its `tools/list` entry.
    tools: Vec<(String, CompiledTool, Vec<u8>)>,
    /// The warnings of the build, given again to each role that reuses it.
    warnings: Vec<Warning>,
}

/// [`BuiltModel`]s by the view they were built from ([`model_key`]).
pub(crate) type ModelCache = HashMap<String, BuiltModel>;

/// Everything of a role's view that a model's tools are built from: the
/// model, its visible fields, its relationships with each target's visible
/// fields, and its unpreset arguments.
fn model_key(view: &RoleView<'_>, model: &ModelView<'_>) -> String {
    use std::fmt::Write;
    let mut key = String::with_capacity(256);
    let _ = write!(key, "{}", model.model.model.name);
    let fields = |key: &mut String, model: &ModelView<'_>| {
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
    key
}

/// Compiles every per-model tool the role's view allows, and writes the
/// `tools` array of its `tools/list` result. A model whose view another role
/// already had reuses that role's tools from `cache`.
pub(crate) fn compile(ctx: &mut Ctx<'_>, view: &RoleView<'_>, cache: &mut ModelCache) -> RoleTools {
    let limits = Limits {
        default_limit: ctx.settings.default_limit,
        max_limit: ctx.settings.max_limit,
        required_filters: FieldSet::default(),
    };
    let mut tables: Vec<Option<Arc<ModelTables>>> = vec![None; view.models.len()];

    let mut out = RoleTools {
        tools: IndexMap::new(),
        list: Vec::with_capacity(1536 * 2 * view.models.len() + 2),
    };
    for (index, model) in view.models.iter().enumerate() {
        let built = cache
            .entry(model_key(view, model))
            .or_insert_with(|| build_model(ctx, view, index, &mut tables, &limits));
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
            schema::write_tool(&mut json, ctx, &name, &tool, command.description.as_deref());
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
    view: &RoleView<'_>,
    tables: &mut [Option<Arc<ModelTables>>],
    index: usize,
    limits: &Limits,
) -> Arc<ModelTables> {
    tables[index]
        .get_or_insert_with(|| Arc::new(model_tables(&view.models[index], limits)))
        .clone()
}

/// Builds the tools of `view.models[index]` and their `tools/list` entries.
fn build_model(
    ctx: &mut Ctx<'_>,
    view: &RoleView<'_>,
    index: usize,
    tables: &mut [Option<Arc<ModelTables>>],
    limits: &Limits,
) -> BuiltModel {
    let mut warnings = BTreeSet::new();
    let ctx = &mut Ctx {
        metadata: ctx.metadata,
        role: ctx.role,
        settings: ctx.settings,
        warnings: &mut warnings,
    };
    let model = &view.models[index];
    let own = tables_of(view, tables, index, limits);
    let targets: Vec<Arc<ModelTables>> = model
        .relationships
        .iter()
        .map(|relationship| tables_of(view, tables, relationship.target_model, limits))
        .collect();
    let snake = snake_case(model.model.model.name.name.as_str());
    let tool = Arc::new(model_tool(ctx, model, &own, &targets, &snake));

    let mut tools = vec![(
        format!("query_{snake}"),
        CompiledTool::Query(tool.clone()),
        model.model.description.as_deref(),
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
            }),
            None,
        ));
    }
    let tools = tools
        .into_iter()
        .map(|(name, tool, description)| {
            let mut json = Vec::with_capacity(2048);
            schema::write_tool(&mut json, ctx, &name, &tool, description);
            (name, tool, json)
        })
        .collect();
    BuiltModel {
        tools,
        warnings: warnings.into_iter().collect(),
    }
}

fn model_tables(model: &ModelView<'_>, limits: &Limits) -> ModelTables {
    let mut filters = FilterTable {
        fields: Vec::new(),
        logical_operators: model.logical_operators,
    };
    let mut order_fields = FieldSet::default();
    for (index, field) in model.fields.iter().enumerate() {
        if let Some(comparison) = field.comparison {
            filters.fields.push(FieldFilter {
                field: index,
                operators: comparison.operators.clone(),
                equality: field.equality,
            });
        }
        if field.orderable {
            order_fields.insert(index);
        }
    }
    ModelTables {
        target: model.model.model.name.clone(),
        data_connector: model.source.data_connector.name.clone(),
        fields: FieldTable::new(&model.fields),
        filters,
        order_fields,
        limits: limits.clone(),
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

    ModelTool {
        tables: own.clone(),
        relationship_filters,
        flat_args,
        includes,
        args: arg_table(&model.arguments),
        keys,
    }
}

fn arg_table(arguments: &[ArgumentView<'_>]) -> ArgTable {
    ArgTable(
        arguments
            .iter()
            .map(|argument| Arg {
                name: argument.name.clone(),
                argument_type: argument.argument_type.clone(),
                description: argument.description.map(ToOwned::to_owned),
            })
            .collect(),
    )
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

fn command_tool(ctx: &mut Ctx<'_>, function: &FunctionView<'_>) -> CommandTool {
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
    CommandTool {
        fields_argument: function.output_fields.is_some() && !clash,
        target: command.name.clone(),
        data_connector: command
            .source
            .as_ref()
            .map(|source| source.data_connector.name.clone())
            .expect("a function view has a source"),
        args: arg_table(&function.arguments),
        output_fields: function.output_fields.as_deref().map(FieldTable::new),
    }
}
