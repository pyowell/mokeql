//! `aggregate_<model>`'s decoder (ADR 0016's tool table): the arguments
//! `aggregates`, `where`, `group_by`, `limit`, `offset` and `args` read in one
//! pass, through the same seeds as the row tools, into a `QueryRequest` and
//! the output shape `rowset-writer` writes it with.
//!
//! - Without `group_by`: `Query::ModelAggregate`, one `Aggregate` per entry
//!   of `aggregates`, named `<function>_<field>` (or `count`), and the output
//!   `{"<name>": value, …}` (`RootShape::Aggregates`). A `limit` or `offset`
//!   bounds the rows aggregated; with none, every row the role may see is.
//! - With `group_by`: `Query::ModelGroups` with one `Dimension::Field` per
//!   field and the same aggregates; `limit` (its default when absent, checked
//!   against the maximum) and `offset` go on `ModelDimensions`. The output is
//!   one `{"group_key": {"<field>": value, …}, "aggregates": {…}}` per group
//!   (`RootShape::Groups`).
//!
//! Required filters apply to both, as to `query_<model>`.

use std::fmt;

use indexmap::IndexMap;
use open_dds::arguments::ArgumentName;
use open_dds::query::{
    Aggregate, AggregationFunction, BooleanExpression, Dimension, ModelAggregateSelection,
    ModelDimensions, ModelGroupsSelection, ModelTarget, Name, Query, QueryRequest, QueryRequestV1,
    Value,
};
use plan_types::ProcessResponseAs;
use rowset_writer::{AggregateShape, GroupsShape, RootShape};
use serde::de::{self, DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};

use super::{
    ARGS, ArgsSeed, CountSeed, DecodedCall, FieldsSeed, Key, LIMIT, OFFSET, ROOT_ALIAS, ToolError,
    WHERE, WhereSeed, conjunction, field_operand, given_twice, has_where, json_error,
    required_args, to_usize,
};
use crate::tools::{AggregateTool, FieldSet, quoted_list};

// Bits of `AggregateCall::given` besides the shared ones.
const AGGREGATES: u8 = 1;
const GROUP_BY: u8 = 1 << 2;

/// The output key of each group's dimensions.
pub(crate) const GROUP_KEY: &str = "group_key";
/// The output key of each group's aggregates.
pub(crate) const AGGREGATES_KEY: &str = "aggregates";

/// The aggregate of an `aggregates` entry that names only `count`.
const COUNT: &str = "count";
/// The function every field with `countDistinct` enabled takes.
const COUNT_DISTINCT: &str = "count_distinct";

pub(super) fn decode(tool: &AggregateTool, arguments: &[u8]) -> Result<DecodedCall, ToolError> {
    let mut deserializer = serde_json::Deserializer::from_slice(arguments);
    let call = AggregateArgs(tool)
        .deserialize(&mut deserializer)
        .map_err(|error| json_error(&error))?;
    deserializer.end().map_err(|error| json_error(&error))?;
    call.finish(tool)
}

/// What a call of `aggregate_<model>` gave, as read.
pub(super) struct AggregateCall {
    given: u8,
    aggregates: Option<Vec<(Name, Aggregate)>>,
    conjuncts: Vec<BooleanExpression>,
    group_by: Option<Vec<usize>>,
    limit: Option<u64>,
    offset: Option<u64>,
    args: IndexMap<ArgumentName, Value>,
    /// The fields a top-level conjunct compares; kept only when the model has required filters.
    compared: FieldSet,
}

impl AggregateCall {
    /// Builds the request and the output shape, and checks what the decode could not.
    pub(super) fn finish(self, tool: &AggregateTool) -> Result<DecodedCall, ToolError> {
        let model = &*tool.model;
        let tables = &*model.tables;
        let limits = &tables.limits;
        if model.args.any_required() && self.given & ARGS == 0 {
            return Err(ToolError::new(format!(
                "argument `args` is required: {}",
                required_args(&model.args)
            )));
        }
        let aggregates = match self.aggregates {
            Some(aggregates) if aggregates.is_empty() => {
                return Err(ToolError::new(
                    "`aggregates` is empty; give at least one aggregate",
                ));
            }
            Some(aggregates) => aggregates,
            None if tool.functions.count => vec![(Name::from(COUNT), count())],
            None => return Err(ToolError::new("argument `aggregates` is required")),
        };
        limits
            .check_required_filters(&self.compared)
            .map_err(|field| {
                ToolError::new(format!(
                    "this tool needs a filter on `{}`: give it in `where`, outside `_or` and `_not`",
                    tables.fields.name(field)
                ))
            })?;

        let output = AggregateShape::object(
            aggregates
                .iter()
                .map(|(name, _)| {
                    (
                        name.to_string(),
                        rowset_writer::AggregateField::Value(name.as_str().into()),
                    )
                })
                .collect(),
        );
        let selection: IndexMap<Name, Aggregate> = aggregates.into_iter().collect();
        let mut target = ModelTarget {
            subgraph: tables.target.subgraph.clone(),
            model_name: tables.target.name.clone(),
            arguments: self.args,
            filter: conjunction(self.conjuncts),
            order_by: Vec::new(),
            limit: None,
            offset: None,
        };
        let (query, shape) = match self.group_by.filter(|fields| !fields.is_empty()) {
            None => {
                // The rows to aggregate: all of them unless the call says otherwise.
                if let Some(limit) = self.limit {
                    target.limit =
                        Some(to_usize(limits.limit(Some(limit)).map_err(ToolError::new)?));
                }
                target.offset = self.offset.map(to_usize);
                (
                    Query::ModelAggregate(ModelAggregateSelection { target, selection }),
                    RootShape::Aggregates(output),
                )
            }
            Some(fields) => {
                let limit = limits.limit(self.limit).map_err(ToolError::new)?;
                let names = fields
                    .iter()
                    .map(|field| tables.fields.name(*field).to_owned())
                    .collect::<Vec<_>>();
                let dimensions = fields
                    .iter()
                    .zip(&names)
                    .map(|(field, name)| {
                        (
                            Name::from(name.as_str()),
                            Dimension::Field {
                                column: field_operand(&tables.fields, *field),
                                extraction: None,
                            },
                        )
                    })
                    .collect();
                (
                    Query::ModelGroups(ModelGroupsSelection {
                        target,
                        selection,
                        dimensions: ModelDimensions {
                            dimensions,
                            limit: Some(to_usize(limit)),
                            offset: self.offset.map(to_usize),
                        },
                    }),
                    RootShape::Groups(GroupsShape::new(GROUP_KEY, names, AGGREGATES_KEY, output)),
                )
            }
        };
        Ok(DecodedCall {
            request: QueryRequest::V1(QueryRequestV1 {
                queries: IndexMap::from_iter([(ROOT_ALIAS.clone(), query)]),
            }),
            shape: std::sync::Arc::new(shape),
            process_response_as: ProcessResponseAs::Aggregates,
        })
    }
}

fn count() -> Aggregate {
    Aggregate {
        function: AggregationFunction::Count {},
        operand: None,
    }
}

/// The arguments `aggregate_<model>` takes, in its schema's order.
fn allowed_arguments(tool: &AggregateTool) -> Vec<&'static str> {
    let mut allowed = vec!["aggregates"];
    if has_where(&tool.model) {
        allowed.push("where");
    }
    if tool.group_by && !tool.model.tables.fields.0.is_empty() {
        allowed.push("group_by");
    }
    allowed.extend(["limit", "offset"]);
    if !tool.model.args.0.is_empty() {
        allowed.push("args");
    }
    allowed
}

/// The arguments object of `aggregate_<model>`.
pub(super) struct AggregateArgs<'t>(pub &'t AggregateTool);

impl<'de> DeserializeSeed<'de> for AggregateArgs<'_> {
    type Value = AggregateCall;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<AggregateCall, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for AggregateArgs<'_> {
    type Value = AggregateCall;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<AggregateCall, A::Error> {
        let tool = self.0;
        let model = &*tool.model;
        let tables = &*model.tables;
        let track = !tables.limits.required_filters.is_empty();
        let mut call = AggregateCall {
            given: 0,
            aggregates: None,
            conjuncts: Vec::new(),
            group_by: None,
            limit: None,
            offset: None,
            args: IndexMap::new(),
            compared: FieldSet::default(),
        };
        while let Some(Key(name)) = map.next_key()? {
            let argument = match &*name {
                "aggregates" => AGGREGATES,
                "where" if has_where(model) => WHERE,
                "group_by" if tool.group_by && !tables.fields.0.is_empty() => GROUP_BY,
                "limit" => LIMIT,
                "offset" => OFFSET,
                "args" if !model.args.0.is_empty() => ARGS,
                _ => {
                    return Err(A::Error::custom(format!(
                        "unknown argument `{name}`; the arguments are {}",
                        quoted_list(allowed_arguments(tool).into_iter())
                    )));
                }
            };
            if call.given & argument != 0 {
                return Err(given_twice(&name));
            }
            call.given |= argument;
            match argument {
                AGGREGATES => call.aggregates = Some(map.next_value_seed(AggregatesSeed(tool))?),
                WHERE => {
                    let conjuncts = map.next_value_seed(WhereSeed {
                        tables,
                        relationships: Some(&model.relationship_filters),
                        required: track.then_some(&mut call.compared),
                    })?;
                    call.conjuncts.extend(conjuncts);
                }
                GROUP_BY => call.group_by = Some(map.next_value_seed(FieldsSeed(&tables.fields))?),
                LIMIT => call.limit = Some(map.next_value_seed(CountSeed("limit"))?),
                OFFSET => call.offset = Some(map.next_value_seed(CountSeed("offset"))?),
                _ => call.args = map.next_value_seed(ArgsSeed(&model.args))?,
            }
        }
        Ok(call)
    }
}

/// `aggregates`: `[{function, field}]`, each named `<function>_<field>` (or
/// `count`). An entry given twice is kept once; two entries whose names
/// collide are refused.
struct AggregatesSeed<'t>(&'t AggregateTool);

impl<'de> DeserializeSeed<'de> for AggregatesSeed<'_> {
    type Value = Vec<(Name, Aggregate)>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for AggregatesSeed<'_> {
    type Value = Vec<(Name, Aggregate)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of {\"function\", \"field\"} objects")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out: Vec<(Name, Aggregate)> = Vec::with_capacity(seq.size_hint().unwrap_or(1));
        while let Some((name, aggregate)) = seq.next_element_seed(AggregateItem(self.0))? {
            match out.iter().find(|(existing, _)| *existing == name) {
                None => out.push((name, aggregate)),
                Some((_, existing)) if *existing == aggregate => {}
                Some(_) => {
                    return Err(A::Error::custom(format!(
                        "two entries of `aggregates` are both named `{name}`; ask for one of them"
                    )));
                }
            }
        }
        Ok(out)
    }
}

/// One entry of `aggregates`.
struct AggregateItem<'t>(&'t AggregateTool);

impl<'de> DeserializeSeed<'de> for AggregateItem<'_> {
    type Value = (Name, Aggregate);
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for AggregateItem<'_> {
    type Value = (Name, Aggregate);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a {\"function\", \"field\"} object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let tool = self.0;
        let tables = &*tool.model.tables;
        let functions = &*tool.functions;
        let mut function: Option<Key<'de>> = None;
        let mut field: Option<Key<'de>> = None;
        while let Some(Key(key)) = map.next_key()? {
            let slot = match &*key {
                "function" => &mut function,
                "field" => &mut field,
                _ => {
                    return Err(A::Error::custom(format!(
                        "an `aggregates` entry has no key `{key}`; its keys are \"function\", \"field\""
                    )));
                }
            };
            if slot.is_some() {
                return Err(A::Error::custom(format!(
                    "`{key}` is given twice in an `aggregates` entry"
                )));
            }
            *slot = Some(map.next_value()?);
        }
        let all_functions = || {
            let mut names: Vec<&str> = Vec::new();
            if functions.count {
                names.push(COUNT);
            }
            for field in &functions.fields {
                for function in &field.functions {
                    if !names.contains(&function.as_str()) {
                        names.push(function.as_str());
                    }
                }
                if field.count_distinct && !names.contains(&COUNT_DISTINCT) {
                    names.push(COUNT_DISTINCT);
                }
            }
            quoted_list(names.into_iter())
        };
        let Some(Key(function)) = function else {
            return Err(A::Error::custom(format!(
                "an `aggregates` entry needs a `function`, one of {}",
                all_functions()
            )));
        };
        let Some(Key(field)) = field else {
            if function == COUNT && functions.count {
                return Ok((Name::from(COUNT), count()));
            }
            return Err(A::Error::custom(if functions.count {
                format!(
                    "aggregate `{function}` needs a `field`; only \"count\" counts rows without one"
                )
            } else {
                format!("aggregate `{function}` needs a `field`")
            }));
        };
        let aggregatable = || {
            quoted_list(
                functions
                    .fields
                    .iter()
                    .map(|entry| tables.fields.name(entry.field)),
            )
        };
        let Some(entry) = functions
            .fields
            .iter()
            .find(|entry| tables.fields.name(entry.field) == field)
        else {
            return Err(A::Error::custom(format!(
                "`aggregates` has no field `{field}`; the fields it aggregates are {}",
                aggregatable()
            )));
        };
        let aggregate_function = if let Some(custom) = entry
            .functions
            .iter()
            .find(|name| name.as_str() == function)
        {
            AggregationFunction::Custom {
                name: custom.clone(),
            }
        } else if function == COUNT_DISTINCT && entry.count_distinct {
            AggregationFunction::CountDistinct {}
        } else {
            let mut names: Vec<&str> = entry
                .functions
                .iter()
                .map(open_dds::aggregates::AggregationFunctionName::as_str)
                .collect();
            if entry.count_distinct {
                names.push(COUNT_DISTINCT);
            }
            return Err(A::Error::custom(format!(
                "field `{field}` has no aggregate `{function}`; its aggregates are {}",
                quoted_list(names.into_iter())
            )));
        };
        Ok((
            Name::from(format!("{function}_{field}")),
            Aggregate {
                function: aggregate_function,
                operand: Some(field_operand(&tables.fields, entry.field)),
            },
        ))
    }
}

#[cfg(test)]
#[path = "decode_aggregate_tests.rs"]
mod tests;
