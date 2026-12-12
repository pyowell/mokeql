//! Compact mode's decoders (ADR 0016, the compact rows of "How each tool maps
//! to `QueryRequest`", and "Guardrails"):
//!
//! - `list_models` takes no arguments; `describe_model` takes `model`, a
//!   model name of the role. Both answer from prebuilt bytes.
//! - `call_command` takes `command`, a function of the role, with its
//!   `arguments` and `fields`, read by the per-model command tool's own
//!   pieces ([`CommandArguments`], `FieldsSeed`, `CommandTool::call`). When
//!   `command` comes after them in the object, they are kept as raw JSON and
//!   read once `command` is known.
//! - `query` takes `request`, an OpenDD `QueryRequest`, decoded with
//!   upstream's own derive. [`QueryTables::check`] then walks it once: each
//!   `ModelTarget` and `RelationshipTarget` gets the same `Limits` checks the
//!   per-model tools make (a missing limit gets the default, one over the
//!   maximum is refused, required filters of a root model), every model,
//!   field and relationship must be one the role sees, `Query::Command` is
//!   refused, and each query's output shape is compiled from its selection,
//!   nested as deep as the request goes.

use std::fmt;

use indexmap::IndexMap;
use open_dds::query::{
    Aggregate, BooleanExpression, ModelTarget, Name, ObjectFieldOperand, ObjectSubSelection,
    Operand, Query, QueryRequest,
};
use open_dds::types::FieldName;
use plan_types::ProcessResponseAs;
use rowset_writer::{
    AggregateField, AggregateShape, Cardinality, FieldSource, GroupsShape, OutputShape, RootShape,
};
use serde::de::{self, DeserializeSeed, Error as _, MapAccess, Visitor};
use serde_json::value::RawValue;

use super::aggregate::{AGGREGATES_KEY, GROUP_KEY};
use super::command::{CommandArguments, CommandCall};
use super::{
    DecodedCall, FieldsSeed, Key, QueriesCall, QueryOutput, ToolError, given_twice, to_usize,
};
use crate::compact::{CallCommand, CompactModel, DescribeModel, QueryTables};
use crate::tools::{CommandTool, FieldSet, quoted_list};

/// The arguments of a tool that takes none: `{}`.
pub(super) struct NoArguments;

impl<'de> DeserializeSeed<'de> for NoArguments {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for NoArguments {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an empty object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        match map.next_key::<Key<'de>>()? {
            Some(Key(name)) => Err(A::Error::custom(format!(
                "unknown argument `{name}`; this tool takes no arguments"
            ))),
            None => Ok(()),
        }
    }
}

/// `describe_model`'s arguments: `{"model": "<name>"}`, to the model's card.
pub(super) struct DescribeArgs<'t>(pub &'t DescribeModel);

impl<'de> DeserializeSeed<'de> for DescribeArgs<'_> {
    type Value = Result<bytes::Bytes, ToolError>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for DescribeArgs<'_> {
    type Value = Result<bytes::Bytes, ToolError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut card = None;
        while let Some(Key(name)) = map.next_key()? {
            if name != "model" {
                return Err(A::Error::custom(format!(
                    "unknown argument `{name}`; the arguments are \"model\""
                )));
            }
            if card.is_some() {
                return Err(given_twice(&name));
            }
            let Key(model) = map.next_value()?;
            card = Some(
                self.0
                    .cards
                    .get(&*model)
                    .cloned()
                    .ok_or_else(|| A::Error::custom(unknown_model(self.0, &model)))?,
            );
        }
        Ok(card.ok_or_else(|| ToolError::new("argument `model` is required")))
    }
}

fn unknown_model(tool: &DescribeModel, model: &str) -> String {
    if tool.enumerated {
        format!(
            "unknown model `{model}`; the models are {}",
            quoted_list(tool.cards.keys())
        )
    } else {
        format!("unknown model `{model}`; list_models names the models this role can read")
    }
}

/// `call_command`'s arguments: `command`, `arguments` and `fields`.
pub(super) struct CallCommandArgs<'t>(pub &'t CallCommand);

impl<'de> DeserializeSeed<'de> for CallCommandArgs<'_> {
    type Value = Result<DecodedCall, ToolError>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

/// A member read before `command`: decoded once the command is known.
enum Pending<'de, T> {
    None,
    Raw(&'de RawValue),
    Read(T),
}

impl<T> Pending<'_, T> {
    fn is_given(&self) -> bool {
        !matches!(self, Pending::None)
    }
}

impl<'de> Visitor<'de> for CallCommandArgs<'_> {
    type Value = Result<DecodedCall, ToolError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut command: Option<&CommandTool> = None;
        let mut arguments = Pending::None;
        let mut fields = Pending::None;
        while let Some(Key(name)) = map.next_key()? {
            match &*name {
                "command" => {
                    if command.is_some() {
                        return Err(given_twice(&name));
                    }
                    let Key(value) = map.next_value()?;
                    command = Some(
                        self.0
                            .commands
                            .get(&*value)
                            .ok_or_else(|| A::Error::custom(unknown_command(self.0, &value)))?,
                    );
                }
                "arguments" => {
                    if arguments.is_given() {
                        return Err(given_twice(&name));
                    }
                    arguments = match command {
                        Some(tool) => Pending::Read(map.next_value_seed(CommandArguments(tool))?),
                        None => Pending::Raw(map.next_value()?),
                    };
                }
                "fields" => {
                    if fields.is_given() {
                        return Err(given_twice(&name));
                    }
                    fields = match command {
                        Some(tool) => {
                            Pending::Read(read_fields(tool, |seed| map.next_value_seed(seed))?)
                        }
                        None => Pending::Raw(map.next_value()?),
                    };
                }
                _ => {
                    return Err(A::Error::custom(format!(
                        "unknown argument `{name}`; the arguments are \"command\", \"arguments\", \"fields\""
                    )));
                }
            }
        }
        let Some(tool) = command else {
            return Ok(Err(ToolError::new("argument `command` is required")));
        };
        let arguments = match arguments {
            Pending::None => IndexMap::new(),
            Pending::Read(arguments) => arguments,
            Pending::Raw(raw) => from_raw(raw, CommandArguments(tool)).map_err(A::Error::custom)?,
        };
        let fields = match fields {
            Pending::None => None,
            Pending::Read(fields) => Some(fields),
            Pending::Raw(raw) => {
                Some(read_fields(tool, |seed| from_raw(raw, seed)).map_err(A::Error::custom)?)
            }
        };
        Ok(tool.call(CommandCall { arguments, fields }))
    }
}

fn unknown_command(tool: &CallCommand, command: &str) -> String {
    if tool.commands.is_empty() {
        format!("unknown command `{command}`; this role can call no command")
    } else if tool.enumerated {
        format!(
            "unknown command `{command}`; the commands are {}",
            quoted_list(tool.commands.keys())
        )
    } else {
        format!("unknown command `{command}`; list_models names the commands this role can call")
    }
}

/// `fields` of `tool`, read by `read`: an error when the command returns no
/// object to choose from.
fn read_fields<E: de::Error>(
    tool: &CommandTool,
    read: impl FnOnce(FieldsSeed<'_>) -> Result<Vec<usize>, E>,
) -> Result<Vec<usize>, E> {
    match &tool.output_fields {
        Some(output) if tool.takes_fields() => read(FieldsSeed(output)),
        _ => Err(E::custom(format!(
            "command `{}` takes no `fields`: it returns no object",
            tool.target.name
        ))),
    }
}

fn from_raw<'de, S: DeserializeSeed<'de>>(
    raw: &'de RawValue,
    seed: S,
) -> Result<S::Value, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let value = seed.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

/// `query`'s arguments: `{"request": <QueryRequest>}`.
pub(super) struct QueryArgs;

impl<'de> DeserializeSeed<'de> for QueryArgs {
    type Value = QueryRequest;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<QueryRequest, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for QueryArgs {
    type Value = QueryRequest;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<QueryRequest, A::Error> {
        let mut request = None;
        while let Some(Key(name)) = map.next_key()? {
            if name != "request" {
                return Err(A::Error::custom(format!(
                    "unknown argument `{name}`; the arguments are \"request\""
                )));
            }
            if request.is_some() {
                return Err(given_twice(&name));
            }
            request = Some(map.next_value()?);
        }
        request.ok_or_else(|| A::Error::custom("argument `request` is required"))
    }
}

impl QueryTables {
    /// The guardrail walk over a decoded request, and each query's output
    /// shape. Fills in the default limits it applies.
    pub(crate) fn check(&self, mut request: QueryRequest) -> Result<QueriesCall, ToolError> {
        let QueryRequest::V1(v1) = &mut request;
        if v1.queries.is_empty() {
            return Err(ToolError::new(
                "`request.queries` is empty; give at least one query",
            ));
        }
        let mut outputs = Vec::with_capacity(v1.queries.len());
        for (alias, query) in &mut v1.queries {
            let output = self
                .check_query(query)
                .map_err(|message| ToolError::new(format!("query `{alias}`: {message}")))?;
            outputs.push((alias.clone(), output));
        }
        Ok(QueriesCall { request, outputs })
    }

    fn check_query(&self, query: &mut Query) -> Result<QueryOutput, String> {
        match query {
            Query::Model(selection) => {
                let model = self.root(&mut selection.target)?;
                let limit = model.limits.limit(selection.target.limit.map(to_u64))?;
                selection.target.limit = Some(to_usize(limit));
                let shape = self.object_shape(model, &mut selection.selection)?;
                Ok(QueryOutput {
                    shape: RootShape::Rows {
                        shape,
                        cardinality: Cardinality::Many,
                    },
                    process_response_as: ProcessResponseAs::Array { is_nullable: false },
                })
            }
            Query::ModelAggregate(selection) => {
                let model = self.root(&mut selection.target)?;
                if self.check_exposure {
                    self.check_aggregates(model, &selection.selection)?;
                }
                Ok(QueryOutput {
                    shape: RootShape::Aggregates(aggregate_shape(&selection.selection)?),
                    process_response_as: ProcessResponseAs::Aggregates,
                })
            }
            Query::ModelGroups(selection) => {
                let model = self.root(&mut selection.target)?;
                let dimensions = &mut selection.dimensions;
                if self.check_exposure {
                    self.check_aggregates(model, &selection.selection)?;
                    for open_dds::query::Dimension::Field { column, .. } in
                        dimensions.dimensions.values()
                    {
                        self.check_operand(Some(model), column)?;
                    }
                }
                let limit = model.limits.limit(dimensions.limit.map(to_u64))?;
                dimensions.limit = Some(to_usize(limit));
                if dimensions.dimensions.is_empty() {
                    return Err("`dimensions` is empty; give at least one".to_owned());
                }
                let names = dimensions
                    .dimensions
                    .keys()
                    .map(|name| name.as_str().to_owned())
                    .collect();
                Ok(QueryOutput {
                    shape: RootShape::Groups(GroupsShape::new(
                        GROUP_KEY,
                        names,
                        AGGREGATES_KEY,
                        aggregate_shape(&selection.selection)?,
                    )),
                    process_response_as: ProcessResponseAs::Aggregates,
                })
            }
            Query::Command(_) => {
                Err("a command is not a query here; call it with call_command".to_owned())
            }
        }
    }

    /// The model a root query reads, its required filters checked, and a
    /// limit given in its target checked against the maximum.
    fn root(&self, target: &mut ModelTarget) -> Result<&CompactModel, String> {
        let model = self.model_named(&target.subgraph, &target.model_name)?;
        if self.check_exposure {
            self.check_inputs(
                model,
                &target.arguments,
                target.filter.as_ref(),
                &target.order_by,
            )?;
        }
        if let Some(limit) = target.limit {
            model.limits.limit(Some(to_u64(limit)))?;
        }
        if !model.limits.required_filters.is_empty() {
            let mut compared = FieldSet::default();
            if let Some(filter) = &target.filter {
                mark_compared(filter, model, &mut compared);
            }
            model
                .limits
                .check_required_filters(&compared)
                .map_err(|field| {
                    format!(
                        "model `{}` needs a filter on `{}`: compare it in `filter`, outside `or` and `not`",
                        target.model_name,
                        model.fields.get_index(field).map_or("", FieldName::as_str)
                    )
                })?;
        }
        Ok(model)
    }

    fn model_named(
        &self,
        subgraph: &open_dds::identifier::SubgraphName,
        name: &open_dds::models::ModelName,
    ) -> Result<&CompactModel, String> {
        self.models
            .get(&metadata_resolve::Qualified::new(
                subgraph.clone(),
                name.clone(),
            ))
            .ok_or_else(|| {
                format!(
                    "this role can read no model `{name}` of subgraph `{subgraph}`; \
                     list_models names its models"
                )
            })
    }

    /// The output object of `selection` on a row of `model`, checking each
    /// field and relationship, and each relationship's limit, on the way.
    fn object_shape(
        &self,
        model: &CompactModel,
        selection: &mut IndexMap<open_dds::query::Alias, ObjectSubSelection>,
    ) -> Result<OutputShape, String> {
        if selection.is_empty() {
            return Err(format!(
                "the selection on `{}` is empty; name at least one field",
                model.name
            ));
        }
        let mut shape = Vec::with_capacity(selection.len());
        for (alias, sub) in selection {
            let column = alias.as_str().into();
            let source = match sub {
                ObjectSubSelection::Field(field) => {
                    if self.check_exposure {
                        self.check_arguments(&field.target.arguments)?;
                    }
                    let name = &field.target.field_name;
                    if !model.fields.contains(name) {
                        return Err(format!(
                            "`{}` has no field `{name}` this role can read; describe_model lists its fields",
                            model.name
                        ));
                    }
                    if field.selection.is_some() {
                        return Err(format!(
                            "field `{name}` of `{}` takes no `selection`",
                            model.name
                        ));
                    }
                    FieldSource::Column(column)
                }
                ObjectSubSelection::Relationship(relationship) => {
                    let target = &mut relationship.target;
                    let (array, target_model) = self.relationship(model, target)?;
                    if array {
                        let limit = target_model.limits.limit(target.limit.map(to_u64))?;
                        target.limit = Some(to_usize(limit));
                    }
                    let Some(sub_selection) = relationship.selection.as_mut() else {
                        return Err(format!(
                            "relationship `{}` of `{}` needs a `selection`",
                            target.relationship_name, model.name
                        ));
                    };
                    FieldSource::Relationship {
                        column,
                        shape: self.object_shape(target_model, sub_selection)?,
                        cardinality: if array {
                            Cardinality::Many
                        } else {
                            Cardinality::One
                        },
                    }
                }
                ObjectSubSelection::RelationshipAggregate(relationship) => {
                    let (_, target_model) = self.relationship(model, &relationship.target)?;
                    if self.check_exposure {
                        self.check_aggregates(target_model, &relationship.selection)?;
                    }
                    if let Some(limit) = relationship.target.limit {
                        target_model.limits.limit(Some(to_u64(limit)))?;
                    }
                    FieldSource::Aggregates {
                        column,
                        shape: aggregate_shape(&relationship.selection)?,
                    }
                }
            };
            shape.push((alias.to_string(), source));
        }
        Ok(OutputShape::object(shape))
    }

    /// A relationship of `model` the role sees: whether it is an array, and its target.
    fn relationship(
        &self,
        model: &CompactModel,
        target: &open_dds::query::RelationshipTarget,
    ) -> Result<(bool, &CompactModel), String> {
        let (array, related) = self.related(model, &target.relationship_name)?;
        if self.check_exposure {
            self.check_inputs(
                related,
                &target.arguments,
                target.filter.as_ref(),
                &target.order_by,
            )?;
        }
        Ok((array, related))
    }

    fn related(
        &self,
        model: &CompactModel,
        name: &open_dds::relationships::RelationshipName,
    ) -> Result<(bool, &CompactModel), String> {
        let relationship = model.relationships.get(name).ok_or_else(|| {
            if model.relationships.is_empty() {
                format!(
                    "`{}` has no relationship `{name}`; it has no relationship this role can follow",
                    model.name
                )
            } else {
                format!(
                    "`{}` has no relationship `{name}`; its relationships are {}",
                    model.name,
                    quoted_list(model.relationships.keys().map(open_dds::relationships::RelationshipName::as_str))
                )
            }
        })?;
        let target_model = self
            .models
            .get(&relationship.target)
            .expect("a visible relationship's target is a visible model");
        Ok((relationship.array, target_model))
    }
}

// The planner checks OpenDD permissions. MCP exposure can be narrower, so
// check relationship paths even when they do not appear in the output.
impl QueryTables {
    fn check_inputs(
        &self,
        model: &CompactModel,
        arguments: &IndexMap<open_dds::arguments::ArgumentName, open_dds::query::Value>,
        filter: Option<&BooleanExpression>,
        order: &[open_dds::query::OrderByElement],
    ) -> Result<(), String> {
        self.check_arguments(arguments)?;
        if let Some(filter) = filter {
            self.check_filter(Some(model), filter)?;
        }
        for element in order {
            self.check_operand(Some(model), &element.operand)?;
        }
        Ok(())
    }

    fn check_arguments(
        &self,
        arguments: &IndexMap<open_dds::arguments::ArgumentName, open_dds::query::Value>,
    ) -> Result<(), String> {
        for argument in arguments.values() {
            if let open_dds::query::Value::BooleanExpression(expr) = argument {
                self.check_filter(None, expr)?;
            }
        }
        Ok(())
    }

    fn check_aggregates(
        &self,
        model: &CompactModel,
        aggregates: &IndexMap<Name, Aggregate>,
    ) -> Result<(), String> {
        for operand in aggregates.values().filter_map(|a| a.operand.as_ref()) {
            self.check_operand(Some(model), operand)?;
        }
        Ok(())
    }

    // A nested field or argument has no model in the catalog. In that
    // context a relationship cannot be established as exposed.
    fn check_operand(&self, model: Option<&CompactModel>, operand: &Operand) -> Result<(), String> {
        let (nested, context) = match operand {
            Operand::Field(field) => {
                self.check_arguments(&field.target.arguments)?;
                (field.nested.as_deref(), None)
            }
            Operand::Relationship(rel) => {
                let (_, target) = self.relationship(
                    model.ok_or("no exposed model for relationship")?,
                    &rel.target,
                )?;
                (rel.nested.as_deref(), Some(target))
            }
            Operand::RelationshipAggregate(rel) => {
                let (_, target) = self.relationship(
                    model.ok_or("no exposed model for relationship")?,
                    &rel.target,
                )?;
                (rel.aggregate.operand.as_ref(), Some(target))
            }
        };
        if let Some(nested) = nested {
            self.check_operand(context, nested)?;
        }
        Ok(())
    }

    fn check_filter(
        &self,
        model: Option<&CompactModel>,
        expr: &BooleanExpression,
    ) -> Result<(), String> {
        use BooleanExpression as Expr;
        match expr {
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.check_filter(model, item)?;
                }
            }
            Expr::Not(item) => self.check_filter(model, item)?,
            Expr::IsNull(operand) => self.check_operand(model, operand)?,
            Expr::Comparison {
                operand, argument, ..
            } => {
                self.check_operand(model, operand)?;
                if let open_dds::query::Value::BooleanExpression(item) = argument.as_ref() {
                    self.check_filter(None, item)?;
                }
            }
            Expr::Relationship {
                operand,
                relationship_name,
                predicate,
            } => {
                let parent = model
                    .filter(|_| operand.is_none())
                    .ok_or("no exposed model for relationship")?;
                let (_, target) = self.related(parent, relationship_name)?;
                self.check_filter(Some(target), predicate)?;
            }
            Expr::Exists {
                operand, predicate, ..
            } => {
                if let Some(operand) = operand {
                    self.check_operand(model, operand)?;
                }
                self.check_filter(None, predicate)?;
            }
        }
        Ok(())
    }
}

/// Marks the fields that a top-level conjunct of `filter` compares (reached
/// through `and` only): a comparison or an `isNull`, as the per-model tools
/// count them for required filters.
fn mark_compared(filter: &BooleanExpression, model: &CompactModel, compared: &mut FieldSet) {
    match filter {
        BooleanExpression::And(conjuncts) => {
            for conjunct in conjuncts {
                mark_compared(conjunct, model, compared);
            }
        }
        BooleanExpression::Comparison {
            operand:
                Operand::Field(ObjectFieldOperand {
                    target,
                    nested: None,
                }),
            ..
        }
        | BooleanExpression::IsNull(Operand::Field(ObjectFieldOperand {
            target,
            nested: None,
        })) => {
            if let Some(index) = model.fields.get_index_of(&target.field_name) {
                compared.insert(index);
            }
        }
        _ => {}
    }
}

/// The output object of an aggregate selection: one key per aggregate, read
/// from the aggregate of the same name.
fn aggregate_shape(selection: &IndexMap<Name, Aggregate>) -> Result<AggregateShape, String> {
    if selection.is_empty() {
        return Err("the aggregate selection is empty; give at least one aggregate".to_owned());
    }
    Ok(AggregateShape::object(
        selection
            .keys()
            .map(|name| {
                (
                    name.as_str().to_owned(),
                    AggregateField::Value(name.as_str().into()),
                )
            })
            .collect(),
    ))
}

fn to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "decode_compact_tests.rs"]
mod tests;
