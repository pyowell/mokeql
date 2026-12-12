//! Each tool's `tools/list` entry: name, title, description, a JSON Schema
//! 2020-12 `inputSchema` and the annotations (ADR 0016, "Input schemas").
//!
//! Written straight to bytes from the tool's tables, with no `serde_json::Value`
//! in between: the catalog of a 500-model graph has thousands of tools per
//! role, and the build has a time budget (ADR 0017). `where`, the include
//! selections and the comparison operators of each scalar type are `$defs` of
//! the tool's own schema, limited to what that tool reaches; includes and
//! relationship predicates go one level deep. Every tool is read-only and
//! closed-world; none has an `outputSchema` in v1.

use std::borrow::Cow;
use std::io::Write as _;

use metadata_resolve::{Qualified, QualifiedBaseType, QualifiedTypeName, QualifiedTypeReference};
use open_dds::aggregates::AggregationFunctionName;
use open_dds::models::ModelName;
use open_dds::types::{FieldName, InbuiltType};

use crate::tools::{
    AggregateTool, ArgTable, CommandTool, CompiledTool, Ctx, FieldTable, IncludeTable, Limits,
    ModelTables, ModelTool, ValueType,
};
use crate::visibility::Filtered;

/// The annotations of every tool.
pub(crate) const ANNOTATIONS: &[u8] = br#"{"readOnlyHint":true,"openWorldHint":false}"#;

/// Writes one `tools/list` entry for `tool`.
pub(crate) fn write_tool(
    out: &mut Vec<u8>,
    ctx: &mut Ctx<'_>,
    name: &str,
    tool: &CompiledTool,
    description: Option<&str>,
    context: Option<&Filtered>,
) {
    let (title, generated) = match tool {
        CompiledTool::Query(model) => {
            let model = model.tables.target.name.as_str();
            (
                format!("Query {model}"),
                format!("Rows of the {model} model."),
            )
        }
        CompiledTool::GetByKey(model, key) => {
            let fields = key_fields(model, *key);
            let model = model.tables.target.name.as_str();
            (
                format!("Get {model} by {}", fields.join(", ")),
                format!("One row of {model} by {}, or null.", fields.join(" and ")),
            )
        }
        CompiledTool::Aggregate(aggregate) => {
            let model = aggregate.model.tables.target.name.as_str();
            (
                format!("Aggregate {model}"),
                format!("Aggregates of {model} rows, optionally grouped."),
            )
        }
        CompiledTool::Command(command) => {
            let command = command.target.name.as_str();
            (command.to_owned(), format!("Calls the {command} function."))
        }
        CompiledTool::ListModels(_)
        | CompiledTool::DescribeModel(_)
        | CompiledTool::CompactQuery(_)
        | CompiledTool::CallCommand(_) => {
            unreachable!("compact mode's tools are written by compact.rs")
        }
    };
    let combined = crate::visibility::description(description, context.map(|c| c.summary.as_str()));
    let description = match combined.as_deref() {
        Some(text) => ctx.describe(name, "description", text),
        None => Cow::Owned(generated),
    };

    let mut entry = Object::new(out);
    entry.str("name", name);
    entry.str("title", &title);
    entry.str("description", &description);
    let mut schema = Schema::new(entry.key("inputSchema"), context);
    match tool {
        CompiledTool::Query(model) => query_schema(&mut schema, ctx, name, model),
        CompiledTool::GetByKey(model, key) => get_schema(&mut schema, ctx, name, model, *key),
        CompiledTool::Aggregate(aggregate) => aggregate_schema(&mut schema, ctx, name, aggregate),
        CompiledTool::Command(command) => command_schema(&mut schema, ctx, name, command),
        CompiledTool::ListModels(_)
        | CompiledTool::DescribeModel(_)
        | CompiledTool::CompactQuery(_)
        | CompiledTool::CallCommand(_) => {}
    }
    schema.end();
    entry.raw("annotations", ANNOTATIONS);
    entry.end();
}

fn key_fields(model: &ModelTool, key: usize) -> Vec<&str> {
    model.keys[key]
        .args
        .iter()
        .map(|(_, field)| model.tables.fields.name(*field))
        .collect()
}

/// The top-level filter of a query or aggregate. Keep the help beside the
/// reference so clients can describe the option without expanding `$defs`.
fn where_property(schema: &mut Schema<'_>, ctx: &mut Ctx<'_>, tool: &str, model: &ModelTool) {
    let tables = &*model.tables;
    if where_def(&mut schema.defs, tables, "where", Some(model)) {
        let mut property = schema.properties.object("where");
        property.str("$ref", "#/$defs/where");
        let description = if tables.filters.logical_operators {
            "Filter by model fields using operators on the model card and _and/_or/_not."
        } else {
            "Filter by model fields using operators on the model card."
        };
        if tables.limits.required_filters.is_empty() {
            property.str("description", description);
        } else {
            let names = tables
                .limits
                .required_filters
                .iter()
                .map(|i| tables.fields.name(i))
                .collect::<Vec<_>>()
                .join(", ");
            property.str(
                "description",
                &ctx.describe(
                    tool,
                    "where",
                    &format!("Required root filters: {names}. {description}"),
                ),
            );
        }
        property.end();
    }
}

const ROW_OFFSET: &str = "Rows to skip.";

fn query_schema(schema: &mut Schema<'_>, ctx: &mut Ctx<'_>, tool: &str, model: &ModelTool) {
    let tables = &*model.tables;
    fields_property(schema, ctx, tool, &tables.fields);
    where_property(schema, ctx, tool, model);
    order_by_property(
        &mut schema.properties,
        tables,
        Some("Sort by field (default asc)."),
    );
    limit_property(
        &mut schema.properties,
        &tables.limits,
        Some("Max rows to return."),
    );
    offset_property(&mut schema.properties, Some(ROW_OFFSET));
    include_property(schema, ctx, tool, &model.includes);
    model_args_property(schema, ctx, tool, model);
    for (argument, field) in &model.flat_args.0 {
        let name = tables.fields.name(*field);
        let mut property = schema.properties.object(argument);
        value_keys(&mut property, &tables.field_types[*field]);
        property.str("description", &format!("Rows whose {name} equals this."));
        property.end();
    }
}

fn get_schema(
    schema: &mut Schema<'_>,
    ctx: &mut Ctx<'_>,
    tool: &str,
    model: &ModelTool,
    key: usize,
) {
    let tables = &*model.tables;
    for (argument, field) in &model.keys[key].args {
        let name = tables.fields.name(*field);
        let mut property = schema.properties.object(argument);
        value_keys(&mut property, &tables.field_types[*field]);
        property.str("description", &format!("The {name} of the row."));
        property.end();
        schema.required.push(argument.to_string());
    }
    fields_property(schema, ctx, tool, &tables.fields);
    include_property(schema, ctx, tool, &model.includes);
    model_args_property(schema, ctx, tool, model);
}

/// `args`: the model's own arguments, required when one of them is. A
/// `get_<model>_by_<key>` needs them as much as `query_<model>`.
fn model_args_property(schema: &mut Schema<'_>, ctx: &mut Ctx<'_>, tool: &str, model: &ModelTool) {
    if model.args.0.is_empty() {
        return;
    }
    let mut args = schema.properties.object("args");
    args_schema(&mut args, ctx, tool, &model.args);
    args.str("description", "Arguments of the model.");
    args.end();
    if model.args.any_required() {
        schema.required.push("args".to_owned());
    }
}

fn aggregate_schema(
    schema: &mut Schema<'_>,
    ctx: &mut Ctx<'_>,
    tool: &str,
    aggregate: &AggregateTool,
) {
    let tables = &*aggregate.model.tables;
    let functions = &aggregate.functions;

    // One alternative for `count` of rows, and one per set of fields that
    // allow the same functions.
    let mut alternatives: Vec<Vec<u8>> = Vec::new();
    if functions.count {
        alternatives.push(
            br#"{"type":"object","properties":{"function":{"const":"count"}},"required":["function"],"additionalProperties":false}"#
                .to_vec(),
        );
    }
    let mut groups: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    for field in &functions.fields {
        let mut names: Vec<&str> = field
            .functions
            .iter()
            .map(AggregationFunctionName::as_str)
            .collect();
        if field.count_distinct {
            names.push("count_distinct");
        }
        let field = tables.fields.name(field.field);
        match groups.iter_mut().find(|(group, _)| *group == names) {
            Some((_, fields)) => fields.push(field),
            None => groups.push((names, vec![field])),
        }
    }
    for (names, fields) in &groups {
        let mut alternative = Vec::new();
        let mut object = Object::new(&mut alternative);
        object.raw("type", br#""object""#);
        let mut properties = object.object("properties");
        let mut function = properties.object("function");
        string_array(function.key("enum"), names.iter().copied());
        function.end();
        let mut field = properties.object("field");
        string_array(field.key("enum"), fields.iter().copied());
        field.end();
        properties.end();
        object.raw("required", br#"["function","field"]"#);
        object.raw("additionalProperties", b"false");
        object.end();
        alternatives.push(alternative);
    }

    let mut aggregates = schema.properties.object("aggregates");
    aggregates.raw("type", br#""array""#);
    aggregates.raw("minItems", b"1");
    let items = aggregates.key("items");
    if let [only] = alternatives.as_slice() {
        items.extend_from_slice(only);
    } else {
        let mut any_of = Object::new(items);
        let list = any_of.key("anyOf");
        list.push(b'[');
        for (i, alternative) in alternatives.iter().enumerate() {
            if i > 0 {
                list.push(b',');
            }
            list.extend_from_slice(alternative);
        }
        list.push(b']');
        any_of.end();
    }
    if functions.count {
        aggregates.str("description", "Aggregates to compute (default: count).");
    } else {
        aggregates.str("description", "Aggregates to compute.");
        schema.required.push("aggregates".to_owned());
    }
    aggregates.end();

    where_property(schema, ctx, tool, &aggregate.model);
    if aggregate.group_by && !tables.fields.0.is_empty() {
        let mut group_by = schema.properties.object("group_by");
        group_by.raw("type", br#""array""#);
        let mut items = group_by.object("items");
        string_array(
            items.key("enum"),
            tables.fields.0.keys().map(FieldName::as_str),
        );
        items.end();
        group_by.str("description", "Fields to group by.");
        group_by.end();
        // The default limit applies to the groups only: without `group_by`,
        // every row is aggregated unless the call gives a limit. So the
        // default is in the description, not a `default` a client would
        // fill into an ungrouped call.
        let limit = schema.properties.key("limit");
        write!(
            limit,
            r#"{{"type":"integer","minimum":0,"maximum":{},"description":"Groups to return (default: {}); without group_by, rows to aggregate (default: all)."}}"#,
            tables.limits.max_limit, tables.limits.default_limit
        )
        .expect("writing to a Vec");
        offset_property(
            &mut schema.properties,
            Some("Rows to skip, or groups with group_by."),
        );
    } else {
        let limit = schema.properties.key("limit");
        write!(
            limit,
            r#"{{"type":"integer","minimum":0,"maximum":{},"description":"Rows to aggregate (default: all)."}}"#,
            tables.limits.max_limit
        )
        .expect("writing to a Vec");
        offset_property(&mut schema.properties, Some(ROW_OFFSET));
    }
    model_args_property(schema, ctx, tool, &aggregate.model);
}

fn command_schema(schema: &mut Schema<'_>, ctx: &mut Ctx<'_>, tool: &str, command: &CommandTool) {
    for arg in &command.args.0 {
        let mut property = schema.properties.object(arg.name.as_str());
        value_keys(&mut property, &arg.value_type);
        if let Some(text) = &arg.description {
            let text = ctx.describe(tool, &format!("argument {}", arg.name), text);
            property.str("description", &text);
        }
        property.end();
        if arg.required() {
            schema.required.push(arg.name.to_string());
        }
    }
    if command.fields_argument
        && let Some(fields) = &command.output_fields
    {
        fields_property(schema, ctx, tool, fields);
    }
}

/// `fields`: which fields to return, from the role-visible ones.
fn fields_property(schema: &mut Schema<'_>, ctx: &mut Ctx<'_>, tool: &str, fields: &FieldTable) {
    if let Some(mut property) = fields_array(&mut schema.properties, fields) {
        let help = "Fields to return; default all.";
        if let Some(context) = schema.context.filter(|c| !c.fields.is_empty()) {
            // Keep one extra character so describe can report a real cut.
            let notes = context.fields.iter().flat_map(|(field, note)| {
                " ".chars()
                    .chain(field.as_str().chars())
                    .chain(": ".chars())
                    .chain(note.chars())
            });
            let text: String = help
                .chars()
                .chain(notes)
                .take(ctx.settings.max_description_chars.saturating_add(1))
                .collect();
            property.str("description", &ctx.describe(tool, "fields", &text));
        } else {
            property.str("description", help);
        }
        property.end();
    }
}

/// `fields` of an include: the same list, without the description.
fn fields_list(properties: &mut Object<'_>, fields: &FieldTable) {
    if let Some(property) = fields_array(properties, fields) {
        property.end();
    }
}

fn fields_array<'p>(properties: &'p mut Object<'_>, fields: &FieldTable) -> Option<Object<'p>> {
    if fields.0.is_empty() {
        return None;
    }
    let mut property = properties.object("fields");
    property.raw("type", br#""array""#);
    let mut items = property.object("items");
    string_array(items.key("enum"), fields.0.keys().map(FieldName::as_str));
    items.end();
    Some(property)
}

/// `order_by`: `[{field, direction}]` over the orderable fields.
fn order_by_property(
    properties: &mut Object<'_>,
    tables: &ModelTables,
    description: Option<&'static str>,
) {
    if tables.order_fields.is_empty() {
        return;
    }
    let mut property = properties.object("order_by");
    property.raw("type", br#""array""#);
    let mut items = property.object("items");
    items.raw("type", br#""object""#);
    let mut element = items.object("properties");
    let mut field = element.object("field");
    string_array(
        field.key("enum"),
        tables
            .fields
            .0
            .keys()
            .enumerate()
            .filter(|(index, _)| tables.order_fields.contains(*index))
            .map(|(_, name)| name.as_str()),
    );
    field.end();
    element.raw("direction", br#"{"enum":["asc","desc"]}"#);
    element.end();
    items.raw("required", br#"["field"]"#);
    items.raw("additionalProperties", b"false");
    items.end();
    property.end_with_description(description);
}

/// Row limit with the default and maximum the decoder enforces.
fn limit_property(properties: &mut Object<'_>, limits: &Limits, description: Option<&'static str>) {
    let mut limit = properties.object("limit");
    limit.raw("type", br#""integer""#);
    limit.raw("minimum", b"0");
    write!(limit.key("maximum"), "{}", limits.max_limit).expect("writing to a Vec");
    write!(limit.key("default"), "{}", limits.default_limit).expect("writing to a Vec");
    limit.end_with_description(description);
}

fn offset_property(properties: &mut Object<'_>, description: Option<&'static str>) {
    let mut offset = properties.object("offset");
    offset.raw("type", br#""integer""#);
    offset.raw("minimum", b"0");
    offset.end_with_description(description);
}

/// `include`: one `$defs` entry per relationship, one level deep.
fn include_property(
    schema: &mut Schema<'_>,
    ctx: &mut Ctx<'_>,
    tool: &str,
    includes: &IncludeTable,
) {
    if includes.0.is_empty() {
        return;
    }
    let defs = &mut schema.defs;
    let mut property = schema.properties.object("include");
    property.raw("type", br#""object""#);
    let mut relationships = property.object("properties");
    // Each selection is written in place: a tool names a relationship once.
    for (name, include) in &includes.0 {
        let mut selection = relationships.object(name.as_str());
        selection.raw("type", br#""object""#);
        if let Some(note) = schema.context.and_then(|c| c.relationships.get(name)) {
            selection.str("description", &ctx.describe(tool, "include", note));
        }
        let mut fields = selection.object("properties");
        fields_list(&mut fields, &include.tables.fields);
        if include.array {
            let target_where = defs.where_name(&include.tables.target);
            if where_def(defs, &include.tables, &target_where, None) {
                let reference = fields.key("where");
                write_ref(reference, &target_where);
            }
            order_by_property(&mut fields, &include.tables, None);
            limit_property(&mut fields, &include.tables.limits, None);
            offset_property(&mut fields, None);
        }
        fields.end();
        selection.raw("additionalProperties", b"false");
        selection.end();
    }
    relationships.end();
    property.raw("additionalProperties", b"false");
    property.str("description", "Related rows to return.");
    property.end();
}

/// Adds `$defs/<name>`, the `where` of `tables`, unless it is there already.
/// With `model`, the relationships `where` may cross are keys too, each to the
/// target's own `where` (one level). False when there is nothing to filter on.
fn where_def(defs: &mut Defs, tables: &ModelTables, name: &str, model: Option<&ModelTool>) -> bool {
    if defs.contains(name) {
        return true;
    }
    let mut relationships: Vec<(&str, String)> = Vec::new();
    if let Some(model) = model {
        for (relationship, target) in &model.relationship_filters {
            let target_where = defs.where_name(&target.target);
            if where_def(defs, target, &target_where, None) {
                relationships.push((relationship.as_str(), target_where));
            }
        }
    }
    if tables.filters.fields.is_empty() && relationships.is_empty() {
        return false;
    }

    let mut body = Vec::new();
    let mut object = Object::new(&mut body);
    object.raw("type", br#""object""#);
    let mut properties = object.object("properties");
    for filter in &tables.filters.fields {
        let (field, field_type) = tables
            .fields
            .0
            .get_index(filter.field)
            .expect("a field index");
        let mut comparison = Vec::new();
        let mut operators = Object::new(&mut comparison);
        operators.raw("type", br#""object""#);
        let mut each = operators.object("properties");
        for operator in filter.operators.iter() {
            let mut schema = each.object(operator.name.as_str());
            value_keys(&mut schema, &operator.argument);
            schema.end();
        }
        each.raw("_is_null", br#"{"type":"boolean"}"#);
        each.end();
        operators.raw("additionalProperties", b"false");
        operators.end();
        let def = defs.comparison(&type_name(field_type), comparison);
        write_ref(properties.key(field.as_str()), &def);
    }
    for (relationship, target_where) in &relationships {
        write_ref(properties.key(relationship), target_where);
    }
    if tables.filters.logical_operators {
        let mut and = Vec::new();
        and.extend_from_slice(br#"{"type":"array","items":"#);
        write_ref(&mut and, name);
        and.push(b'}');
        properties.raw("_and", &and);
        properties.raw("_or", &and);
        write_ref(properties.key("_not"), name);
    }
    properties.end();
    object.raw("additionalProperties", b"false");
    object.end();
    defs.insert(name.to_owned(), body);
    true
}

/// The properties of a model's or command's arguments, as an open object.
fn args_schema(object: &mut Object<'_>, ctx: &mut Ctx<'_>, tool: &str, args: &ArgTable) {
    object.raw("type", br#""object""#);
    let mut properties = object.object("properties");
    let mut required = Vec::new();
    for arg in &args.0 {
        let mut property = properties.object(arg.name.as_str());
        value_keys(&mut property, &arg.value_type);
        if let Some(text) = &arg.description {
            let text = ctx.describe(tool, &format!("argument {}", arg.name), text);
            property.str("description", &text);
        }
        property.end();
        if arg.required() {
            required.push(arg.name.as_str());
        }
    }
    properties.end();
    if !required.is_empty() {
        string_array(object.key("required"), required.into_iter());
    }
    object.raw("additionalProperties", b"false");
}

/// The JSON Schema keys of a value of `value_type`, into an open object: the
/// same [`ValueType`] the decoder checks a value against.
fn value_keys(object: &mut Object<'_>, value_type: &ValueType) {
    let json_type: &[u8] = match value_type {
        ValueType::Any => return,
        ValueType::List(inner) => {
            object.raw("type", br#""array""#);
            let mut items = object.object("items");
            value_keys(&mut items, inner);
            items.end();
            return;
        }
        ValueType::Enum(values) => {
            object.raw("type", br#""string""#);
            string_array(object.key("enum"), values.iter().map(String::as_str));
            return;
        }
        ValueType::Boolean => br#""boolean""#,
        ValueType::Integer => br#""integer""#,
        ValueType::Number => br#""number""#,
        ValueType::String => br#""string""#,
        // Sent as JSON strings by some connectors, numbers by others.
        ValueType::IntegerOrString => br#"["integer","string"]"#,
        ValueType::NumberOrString => br#"["number","string"]"#,
        ValueType::Object => br#""object""#,
    };
    object.raw("type", json_type);
}

/// A short name for the comparison `$defs` of a field's type.
fn type_name(type_reference: &QualifiedTypeReference) -> String {
    match &type_reference.underlying_type {
        QualifiedBaseType::List(inner) => format!("{}_list", type_name(inner)),
        QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(inbuilt)) => match inbuilt {
            InbuiltType::ID => "ID",
            InbuiltType::Int => "Int",
            InbuiltType::Float => "Float",
            InbuiltType::Boolean => "Boolean",
            InbuiltType::String => "String",
        }
        .to_owned(),
        QualifiedBaseType::Named(QualifiedTypeName::Custom(name)) => name
            .name
            .to_string()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect(),
    }
}

/// An input schema being written: properties now, `required` and `$defs` at the end.
struct Schema<'o> {
    context: Option<&'o Filtered>,
    properties: Object<'o>,
    required: Vec<String>,
    defs: Defs,
}

impl<'o> Schema<'o> {
    fn new(out: &'o mut Vec<u8>, context: Option<&'o Filtered>) -> Self {
        out.extend_from_slice(br#"{"type":"object","properties":"#);
        out.push(b'{');
        Schema {
            context,
            properties: Object { out, empty: true },
            required: Vec::new(),
            defs: Defs::default(),
        }
    }

    fn end(self) {
        let Schema {
            properties,
            required,
            defs,
            ..
        } = self;
        let out = properties.out;
        out.push(b'}');
        if !required.is_empty() {
            out.extend_from_slice(br#","required":"#);
            string_array(out, required.iter().map(String::as_str));
        }
        out.extend_from_slice(br#","additionalProperties":false"#);
        if !defs.entries.is_empty() {
            out.extend_from_slice(br#","$defs":{"#);
            for (i, (name, body)) in defs.entries.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                string(out, name);
                out.push(b':');
                out.extend_from_slice(body);
            }
            out.push(b'}');
        }
        out.push(b'}');
    }
}

/// The `$defs` of one tool, in the order they were first needed.
#[derive(Default)]
struct Defs {
    entries: Vec<(String, Vec<u8>)>,
    /// The `$defs` name of each target model's `where`.
    wheres: Vec<(Qualified<ModelName>, String)>,
}

impl Defs {
    /// The `$defs` name of `target`'s `where`: `<Model>_where`, numbered
    /// when a model of another subgraph has the same name.
    fn where_name(&mut self, target: &Qualified<ModelName>) -> String {
        if let Some((_, name)) = self.wheres.iter().find(|(model, _)| model == target) {
            return name.clone();
        }
        let base = format!("{}_where", target.name);
        let mut name = base.clone();
        let mut n = 2;
        while self.wheres.iter().any(|(_, taken)| *taken == name) {
            name = format!("{base}{n}");
            n += 1;
        }
        self.wheres.push((target.clone(), name.clone()));
        name
    }

    fn contains(&self, name: &str) -> bool {
        self.entries.iter().any(|(entry, _)| entry == name)
    }

    fn insert(&mut self, name: String, body: Vec<u8>) {
        if !self.contains(&name) {
            self.entries.push((name, body));
        }
    }

    /// The name of a comparison `$defs` entry with this body: an existing one,
    /// or `<type>_cmp` (numbered when another type of the same name differs).
    fn comparison(&mut self, type_name: &str, body: Vec<u8>) -> String {
        let base = format!("{type_name}_cmp");
        if let Some((name, _)) = self
            .entries
            .iter()
            .find(|(name, entry)| *entry == body && name.starts_with(&base))
        {
            return name.clone();
        }
        let mut name = base.clone();
        let mut n = 2;
        while self.contains(&name) {
            name = format!("{base}{n}");
            n += 1;
        }
        self.entries.push((name.clone(), body));
        name
    }
}

/// A JSON object being written, member by member.
pub(crate) struct Object<'o> {
    out: &'o mut Vec<u8>,
    empty: bool,
}

impl<'o> Object<'o> {
    pub(crate) fn new(out: &'o mut Vec<u8>) -> Self {
        out.push(b'{');
        Object { out, empty: true }
    }

    /// Starts a member: writes its key, and returns where its value goes.
    pub(crate) fn key(&mut self, key: &str) -> &mut Vec<u8> {
        if self.empty {
            self.empty = false;
        } else {
            self.out.push(b',');
        }
        string(self.out, key);
        self.out.push(b':');
        self.out
    }

    fn raw(&mut self, key: &str, value: &[u8]) {
        self.key(key).extend_from_slice(value);
    }

    pub(crate) fn str(&mut self, key: &str, value: &str) {
        let out = self.key(key);
        string(out, value);
    }

    fn object(&mut self, key: &str) -> Object<'_> {
        Object::new(self.key(key))
    }

    /// Only top-level options need help text. Omit it inside `include`.
    fn end_with_description(mut self, description: Option<&'static str>) {
        if let Some(text) = description {
            self.str("description", text);
        }
        self.end();
    }

    pub(crate) fn end(self) {
        self.out.push(b'}');
    }
}

fn string(out: &mut Vec<u8>, value: &str) {
    serde_json::to_writer(&mut *out, value).expect("writing a string to a Vec");
}

fn string_array<'s>(out: &mut Vec<u8>, values: impl Iterator<Item = &'s str>) {
    out.push(b'[');
    for (i, value) in values.enumerate() {
        if i > 0 {
            out.push(b',');
        }
        string(out, value);
    }
    out.push(b']');
}

fn write_ref(out: &mut Vec<u8>, def: &str) {
    out.extend_from_slice(br##"{"$ref":"#/$defs/"##);
    // A `$defs` name is an OpenDD name plus a suffix: no `~` or `/` to escape
    // in the pointer, and nothing JSON needs escaped.
    out.extend_from_slice(def.as_bytes());
    out.extend_from_slice(br#""}"#);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_write_members_in_order() {
        let mut out = Vec::new();
        let mut object = Object::new(&mut out);
        object.str("a", "x\"y");
        let mut inner = object.object("b");
        inner.raw("c", b"1");
        inner.end();
        string_array(object.key("d"), ["e", "f"].into_iter());
        object.end();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            r#"{"a":"x\"y","b":{"c":1},"d":["e","f"]}"#
        );
    }
}
