//! `aggregate_<model>`'s decoder at its seam: argument bytes in, a
//! `QueryRequest` and its output shape out; the errors; the guardrails; every
//! call the aggregate tools' input schemas describe; and the invariant test
//! for aggregate tools: a minimal call of every aggregate tool of every role
//! decodes and plans. All offline: planning does no I/O.
//!
//! Fixtures: the engine's `aggregates/root_field/filtering` metadata
//! (`Invoice` on ndc-postgres, roles `admin` and `user`, which does not see
//! `BillingCountry`; ndc-postgres does not group, so its tool has no
//! `group_by`), its `simple_select` variant (no `where`), and this ticket's
//! `Actors` on the custom connector (`crates/engine/tests/mcp_aggregates`),
//! which groups.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hasura_authn_core::Session;
use indexmap::IndexMap;
use open_dds::identifier::Identifier;
use open_dds::permissions::Role;
use open_dds::query::{
    Aggregate, AggregationFunction, BooleanExpression, Dimension, ModelDimensions, Name,
    ObjectFieldOperand, ObjectFieldTarget, Operand, Query, QueryRequest,
};
use open_dds::types::FieldName;
use rowset_writer::{AggregateField, RootShape};
use serde_json::{Value as Json, json};

use super::super::{Decoded, DecodedCall, QUERY_ALIAS, ToolError};
use crate::catalog::Catalog;
use crate::settings::McpSettings;
use crate::tools::{AggregateTool, CompiledTool, ValueType};

// ---------------------------------------------------------------------------
// Fixtures

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn compose(files: &[&str]) -> Json {
    let mut version = None;
    let mut subgraphs = Vec::new();
    for file in files {
        let path = repo().join(file);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
        let document: Json =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path:?}: {e}"));
        version.get_or_insert_with(|| document["version"].clone());
        if let Some(these) = document["subgraphs"].as_array() {
            subgraphs.extend(these.iter().cloned());
        }
    }
    json!({ "version": version.expect("a file"), "subgraphs": subgraphs })
}

/// `Invoice` on ndc-postgres with a boolean expression: `where` is offered.
fn invoice() -> Json {
    compose(&[
        "crates/engine/tests/execute/aggregates/root_field/filtering/metadata.json",
        "crates/engine/tests/execute/aggregates/common_metadata/pg_types.json",
        "crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v02_schema.json",
        "crates/engine/tests/execute/aggregates/root_field/filtering/metadata_ndc_v02.json",
    ])
}

/// `Invoice` without a boolean expression: no `where`.
fn invoice_simple() -> Json {
    compose(&[
        "crates/engine/tests/execute/aggregates/root_field/simple_select/metadata.json",
        "crates/engine/tests/execute/aggregates/common_metadata/pg_types.json",
        "crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v02_schema.json",
        "crates/engine/tests/execute/aggregates/root_field/simple_select/metadata_ndc_v02.json",
    ])
}

/// `Actors` on the custom connector, which groups.
fn actors() -> Json {
    compose(&[
        "crates/engine/tests/mcp_aggregates/actors.json",
        "crates/engine/tests/execute/common_metadata/custom_connector_v02_schema.json",
    ])
}

struct Built {
    metadata: metadata_resolve::Metadata,
    catalog: Catalog,
}

fn build(metadata: &Json) -> Built {
    let metadata =
        open_dds::Metadata::from_json_str(&metadata.to_string()).expect("the metadata parses");
    let (metadata, _) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    let (catalog, _) = Catalog::new(&metadata, &McpSettings::default());
    Built { metadata, catalog }
}

impl Built {
    fn tool(&self, role: &str, name: &str) -> &CompiledTool {
        self.catalog
            .role(&Role::new(role))
            .tools
            .get(name)
            .unwrap_or_else(|| panic!("role {role} has no tool {name}"))
    }

    fn listed(&self, role: &Role) -> Vec<Json> {
        let body: Json = serde_json::from_slice(&self.catalog.role(role).tools_list.body)
            .expect("the tools/list body is JSON");
        body["tools"].as_array().expect("a tools array").clone()
    }

    fn plan(&self, role: &Role, request: &QueryRequest) -> Result<(), String> {
        plan::plan_query_request(
            request,
            &self.metadata,
            &session(role),
            &reqwest::header::HeaderMap::new(),
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
}

/// A session of `role` as `resolve_session` makes it (see `decode_tests.rs`).
fn session(role: &Role) -> Session {
    let mut variables = serde_json::Map::new();
    variables.insert(
        mokeql_brand::ROLE_SESSION_VARIABLE.to_owned(),
        json!({"Unparsed": role.to_string()}),
    );
    Session {
        role: role.clone(),
        variables: serde_json::from_value(Json::Object(variables)).expect("session variables"),
    }
}

fn decode(tool: &CompiledTool, arguments: &Json) -> Result<DecodedCall, ToolError> {
    tool.decode(arguments.to_string().as_bytes())
        .map(Decoded::into_call)
}

fn decoded(tool: &CompiledTool, arguments: &Json) -> DecodedCall {
    decode(tool, arguments).unwrap_or_else(|error| panic!("{arguments} does not decode: {error}"))
}

fn error(tool: &CompiledTool, arguments: &Json) -> String {
    match decode(tool, arguments) {
        Ok(call) => panic!("{arguments} decodes: {:?}", call.request),
        Err(error) => error.message().to_owned(),
    }
}

/// The one query of a decoded call.
fn query(call: &DecodedCall) -> &Query {
    let QueryRequest::V1(request) = &call.request;
    assert_eq!(request.queries.len(), 1);
    let (alias, query) = request.queries.first().expect("one query");
    assert_eq!(alias.as_str(), QUERY_ALIAS);
    query
}

fn operand(name: &str) -> Operand {
    Operand::Field(ObjectFieldOperand {
        target: Box::new(ObjectFieldTarget {
            field_name: FieldName::new(Identifier::new(name).expect("an identifier")),
            arguments: IndexMap::new(),
        }),
        nested: None,
    })
}

fn custom(function: &str, field: &str) -> Aggregate {
    Aggregate {
        function: AggregationFunction::Custom {
            name: open_dds::aggregates::AggregationFunctionName::new(
                Identifier::new(function).expect("an identifier"),
            ),
        },
        operand: Some(operand(field)),
    }
}

fn count() -> Aggregate {
    Aggregate {
        function: AggregationFunction::Count {},
        operand: None,
    }
}

fn selection(entries: Vec<(&str, Aggregate)>) -> IndexMap<Name, Aggregate> {
    entries
        .into_iter()
        .map(|(name, aggregate)| (Name::from(name), aggregate))
        .collect()
}

/// The output keys of an aggregates shape: each is the alias it reads.
fn aggregate_keys(shape: &rowset_writer::AggregateShape) -> Vec<String> {
    shape
        .fields()
        .map(|(key, source)| {
            let AggregateField::Value(name) = source else {
                panic!("unexpected source {source:?}");
            };
            assert_eq!(name.as_str(), key, "an aggregate is read from its alias");
            key.to_owned()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Decode tests

#[test]
fn no_arguments_count_every_row() {
    let built = build(&invoice());
    let tool = built.tool("admin", "aggregate_invoice");
    let call = decoded(tool, &json!({}));
    let Query::ModelAggregate(aggregate) = query(&call) else {
        panic!("a ModelAggregate: {:?}", call.request);
    };
    assert_eq!(aggregate.selection, selection(vec![("count", count())]));
    assert_eq!(aggregate.target.model_name.as_str(), "Invoice");
    assert_eq!(aggregate.target.filter, None);
    // No default limit: every row the role sees is aggregated.
    assert_eq!(aggregate.target.limit, None);
    assert_eq!(aggregate.target.offset, None);
    let RootShape::Aggregates(shape) = &*call.shape else {
        panic!("an aggregates shape");
    };
    assert_eq!(aggregate_keys(shape), ["count"]);
}

#[test]
fn each_function_maps_to_an_aggregate_named_after_it_and_its_field() {
    let built = build(&invoice());
    let tool = built.tool("admin", "aggregate_invoice");
    let call = decoded(
        tool,
        &json!({"aggregates": [
            {"function": "count"},
            {"function": "_sum", "field": "Total"},
            {"function": "count_distinct", "field": "BillingCountry"},
            {"function": "_max", "field": "InvoiceDate"},
            {"field": "Total", "function": "_sum"},
        ]}),
    );
    let Query::ModelAggregate(aggregate) = query(&call) else {
        panic!("a ModelAggregate");
    };
    assert_eq!(
        aggregate.selection,
        selection(vec![
            ("count", count()),
            ("_sum_Total", custom("_sum", "Total")),
            (
                "count_distinct_BillingCountry",
                Aggregate {
                    function: AggregationFunction::CountDistinct {},
                    operand: Some(operand("BillingCountry")),
                },
            ),
            ("_max_InvoiceDate", custom("_max", "InvoiceDate")),
        ]),
        "an entry given twice is kept once"
    );
    let RootShape::Aggregates(shape) = &*call.shape else {
        panic!("an aggregates shape");
    };
    assert_eq!(
        aggregate_keys(shape),
        [
            "count",
            "_sum_Total",
            "count_distinct_BillingCountry",
            "_max_InvoiceDate"
        ]
    );
    built
        .plan(&Role::new("admin"), &call.request)
        .expect("the call plans");
}

#[test]
fn where_limit_and_offset_bound_the_rows_aggregated() {
    let built = build(&invoice());
    let tool = built.tool("admin", "aggregate_invoice");
    let call = decoded(
        tool,
        &json!({"where": {"BillingCountry": {"_eq": "USA"}}, "limit": 10, "offset": 5}),
    );
    let Query::ModelAggregate(aggregate) = query(&call) else {
        panic!("a ModelAggregate");
    };
    assert!(
        matches!(
            &aggregate.target.filter,
            Some(BooleanExpression::Comparison { operand: o, .. }) if *o == operand("BillingCountry")
        ),
        "{:?}",
        aggregate.target.filter
    );
    assert_eq!(aggregate.target.limit, Some(10));
    assert_eq!(aggregate.target.offset, Some(5));
    built
        .plan(&Role::new("admin"), &call.request)
        .expect("the call plans");
}

#[test]
fn group_by_makes_model_groups_with_the_default_limit_on_the_groups() {
    let built = build(&actors());
    let tool = built.tool("admin", "aggregate_actors");
    let call = decoded(
        tool,
        &json!({
            "group_by": ["movie_id", "movie_id"],
            "aggregates": [{"function": "count"}, {"function": "_max", "field": "id"}],
            "where": {"name": {"_eq": "Peter"}},
        }),
    );
    let Query::ModelGroups(groups) = query(&call) else {
        panic!("a ModelGroups: {:?}", call.request);
    };
    assert_eq!(
        groups.selection,
        selection(vec![("count", count()), ("_max_id", custom("_max", "id"))])
    );
    assert_eq!(
        groups.dimensions,
        ModelDimensions {
            dimensions: IndexMap::from_iter([(
                Name::from("movie_id"),
                Dimension::Field {
                    column: operand("movie_id"),
                    extraction: None,
                },
            )]),
            limit: Some(50),
            offset: None,
        },
        "a field given twice is grouped by once"
    );
    // Every row is grouped; the limit is the groups'.
    assert_eq!(groups.target.limit, None);
    assert_eq!(groups.target.offset, None);
    assert!(groups.target.filter.is_some());
    let RootShape::Groups(shape) = &*call.shape else {
        panic!("a groups shape");
    };
    assert_eq!(shape.dimensions(), ["movie_id"]);
    assert_eq!(aggregate_keys(shape.aggregates()), ["count", "_max_id"]);
    built
        .plan(&Role::new("admin"), &call.request)
        .expect("the call plans");

    let call = decoded(
        tool,
        &json!({"group_by": ["name", "movie_id"], "limit": 3, "offset": 1}),
    );
    let Query::ModelGroups(groups) = query(&call) else {
        panic!("a ModelGroups");
    };
    assert_eq!(
        groups
            .dimensions
            .dimensions
            .keys()
            .map(Name::as_str)
            .collect::<Vec<_>>(),
        ["name", "movie_id"]
    );
    assert_eq!(groups.dimensions.limit, Some(3));
    assert_eq!(groups.dimensions.offset, Some(1));
    assert_eq!(groups.selection, selection(vec![("count", count())]));
    built
        .plan(&Role::new("admin"), &call.request)
        .expect("the call plans");

    // An empty `group_by` groups by nothing: the call is not grouped.
    let call = decoded(tool, &json!({"group_by": []}));
    assert!(matches!(query(&call), Query::ModelAggregate(_)));
    assert!(matches!(&*call.shape, RootShape::Aggregates(_)));
}

#[test]
fn group_by_is_offered_only_where_the_connector_groups() {
    let built = build(&actors());
    let CompiledTool::Aggregate(AggregateTool { group_by, .. }) =
        built.tool("admin", "aggregate_actors")
    else {
        panic!("an aggregate tool");
    };
    assert!(group_by);
    let built = build(&invoice());
    let tool = built.tool("admin", "aggregate_invoice");
    let CompiledTool::Aggregate(AggregateTool { group_by, .. }) = tool else {
        panic!("an aggregate tool");
    };
    assert!(!group_by);
    assert!(
        error(tool, &json!({"group_by": ["Total"]})).starts_with(
            "unknown argument `group_by`; the arguments are \"aggregates\", \"where\", \"limit\", \"offset\""
        )
    );
    for listed in built.listed(&Role::new("admin")) {
        assert!(
            listed["inputSchema"]["properties"]
                .get("group_by")
                .is_none(),
            "{listed}"
        );
    }
}

#[test]
fn errors_name_the_allowed_values() {
    let built = build(&invoice());
    let tool = built.tool("admin", "aggregate_invoice");
    let actors_built = build(&actors());
    let actors = actors_built.tool("admin", "aggregate_actors");
    for (tool, arguments, expected) in [
        (
            tool,
            json!({"aggregates": [{"function": "_avg", "field": "Total"}]}),
            "field `Total` has no aggregate `_avg`; its aggregates are \"_sum\", \"_min\", \"_max\", \"_stddev\", \"count_distinct\"",
        ),
        (
            tool,
            json!({"aggregates": [{"function": "_sum", "field": "Nope"}]}),
            "`aggregates` has no field `Nope`; the fields it aggregates are \"BillingAddress\"",
        ),
        (
            tool,
            json!({"aggregates": [{"function": "_sum"}]}),
            "aggregate `_sum` needs a `field`; only \"count\" counts rows without one",
        ),
        (
            tool,
            json!({"aggregates": [{"field": "Total"}]}),
            "an `aggregates` entry needs a `function`, one of \"count\", \"_min\", \"_max\", \"count_distinct\", \"_sum\", \"_stddev\"",
        ),
        (
            tool,
            json!({"aggregates": [{"function": "count", "as": "n"}]}),
            "an `aggregates` entry has no key `as`; its keys are \"function\", \"field\"",
        ),
        (
            tool,
            json!({"aggregates": []}),
            "`aggregates` is empty; give at least one aggregate",
        ),
        (
            tool,
            json!({"aggregates": {"function": "count"}}),
            "invalid type: map, expected an array of {\"function\", \"field\"} objects",
        ),
        (
            tool,
            json!({"fields": ["Total"]}),
            "unknown argument `fields`; the arguments are \"aggregates\", \"where\", \"limit\", \"offset\"",
        ),
        (
            tool,
            json!({"limit": 1001}),
            "limit 1001 is over the maximum of 1000",
        ),
        (
            tool,
            json!({"where": {"Nope": {"_eq": 1}}}),
            "`where` of Invoice has no key `Nope`",
        ),
        (
            actors,
            json!({"group_by": ["age"]}),
            "unknown field `age`; the fields are \"id\", \"name\", \"movie_id\"",
        ),
        (
            actors,
            json!({"group_by": ["movie_id"], "limit": 1001}),
            "limit 1001 is over the maximum of 1000",
        ),
    ] {
        let message = error(tool, &arguments);
        assert!(
            message.starts_with(expected),
            "{arguments}: {message:?} does not start with {expected:?}"
        );
    }
    // Names given twice (raw bytes: `json!` keeps one of two equal keys).
    for (tool, arguments, expected) in [
        (
            tool,
            &br#"{"aggregates":[{"function":"count","function":"count"}]}"#[..],
            "`function` is given twice in an `aggregates` entry",
        ),
        (
            actors,
            &br#"{"limit":1,"limit":2}"#[..],
            "argument `limit` is given twice",
        ),
        (
            actors,
            &br#"{"group_by":["id"],"group_by":["id"]}"#[..],
            "argument `group_by` is given twice",
        ),
    ] {
        let message = tool
            .decode(arguments)
            .expect_err("refused")
            .message()
            .to_owned();
        assert!(message.starts_with(expected), "{message:?}");
    }
}

#[test]
fn a_role_aggregates_only_the_fields_it_sees() {
    let built = build(&invoice());
    let tool = built.tool("user", "aggregate_invoice");
    let message = error(
        tool,
        &json!({"aggregates": [{"function": "count_distinct", "field": "BillingCountry"}]}),
    );
    assert!(
        message.starts_with("`aggregates` has no field `BillingCountry`"),
        "{message}"
    );
    let call = decoded(
        tool,
        &json!({"aggregates": [{"function": "_sum", "field": "Total"}]}),
    );
    built
        .plan(&Role::new("user"), &call.request)
        .expect("the call plans");
}

/// `aggregate_actors` with a hand-filled required filter on `movie_id` (none
/// exist before phase 4).
fn requiring_movie_id(built: &Built) -> CompiledTool {
    let CompiledTool::Aggregate(original) = built.tool("admin", "aggregate_actors") else {
        panic!("an aggregate tool");
    };
    let mut model = (*original.model).clone();
    let mut tables = (*model.tables).clone();
    let field = tables.fields.0.get_index_of("movie_id").expect("movie_id");
    tables.limits.required_filters.insert(field);
    model.tables = Arc::new(tables);
    CompiledTool::Aggregate(AggregateTool {
        model: Arc::new(model),
        ..original.clone()
    })
}

#[test]
fn required_filters_apply_with_and_without_group_by() {
    let built = build(&actors());
    let tool = requiring_movie_id(&built);
    for satisfied in [
        json!({"where": {"movie_id": {"_eq": 1}}}),
        json!({"where": {"_and": [{"movie_id": {"_eq": 1}}]}, "group_by": ["name"]}),
    ] {
        assert!(decode(&tool, &satisfied).is_ok(), "{satisfied}");
    }
    for unsatisfied in [
        json!({}),
        json!({"group_by": ["movie_id"]}),
        json!({"where": {"_or": [{"movie_id": {"_eq": 1}}]}}),
        json!({"where": {"_not": {"movie_id": {"_eq": 1}}}}),
    ] {
        assert_eq!(
            error(&tool, &unsatisfied),
            "this tool needs a filter on `movie_id`: give it in `where`, outside `_or` and `_not`",
            "{unsatisfied}"
        );
    }
}

// ---------------------------------------------------------------------------
// Calls the schemas describe, and the invariant

/// One call per entry the schema's `aggregates` describes (each function of
/// each field, and `count`), one per `group_by` field, and the limits.
fn schema_calls(tool: &Json) -> Vec<Json> {
    let properties = &tool["inputSchema"]["properties"];
    let items = &properties["aggregates"]["items"];
    let alternatives: Vec<&Json> = match items["anyOf"].as_array() {
        Some(alternatives) => alternatives.iter().collect(),
        None => vec![items],
    };
    let strings = |value: &Json| -> Vec<String> {
        value
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.as_str().expect("a string").to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut calls = Vec::new();
    for alternative in alternatives {
        let function = &alternative["properties"]["function"];
        if let Some(only) = function["const"].as_str() {
            calls.push(json!({"aggregates": [{"function": only}]}));
            continue;
        }
        for name in strings(&function["enum"]) {
            for field in strings(&alternative["properties"]["field"]["enum"]) {
                calls.push(json!({"aggregates": [{"function": name, "field": field}]}));
            }
        }
    }
    for field in strings(&properties["group_by"]["items"]["enum"]) {
        calls.push(json!({"group_by": [field], "limit": properties["limit"]["maximum"]}));
    }
    calls.push(json!({"limit": properties["limit"]["maximum"], "offset": 1}));
    calls
}

#[test]
fn every_call_the_aggregate_schemas_describe_decodes_and_plans() {
    let mut checked = 0;
    for metadata in [invoice(), invoice_simple(), actors()] {
        let built = build(&metadata);
        for role in &built.metadata.roles {
            for listed in built.listed(role) {
                let name = listed["name"].as_str().expect("a name");
                let tool = &built.catalog.role(role).tools[name];
                if !matches!(tool, CompiledTool::Aggregate(_)) {
                    continue;
                }
                for arguments in schema_calls(&listed) {
                    let call = decode(tool, &arguments).unwrap_or_else(|error| {
                        panic!("role {role}, {name}: {arguments} does not decode: {error}")
                    });
                    built.plan(role, &call.request).unwrap_or_else(|error| {
                        panic!("role {role}, {name}: {arguments} does not plan: {error}")
                    });
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 60, "only {checked} calls");
}

/// A value of `value_type`, for a required model argument.
fn value_of(value_type: &ValueType) -> Json {
    match value_type {
        ValueType::Any | ValueType::Integer | ValueType::IntegerOrString => json!(1),
        ValueType::Number | ValueType::NumberOrString => json!(1.5),
        ValueType::Boolean => json!(true),
        ValueType::String => json!("a"),
        ValueType::Enum(values) => json!(values[0]),
        ValueType::Object => json!({}),
        ValueType::List(inner) => json!([value_of(inner)]),
    }
}

/// The invariant, for aggregate tools: a minimal call (its required
/// arguments only; `aggregates` when the model has no row count) decodes and
/// plans, and so does the same call grouped by the first field where the tool
/// offers `group_by`.
#[test]
fn a_minimal_call_of_every_aggregate_tool_of_every_role_plans() {
    let mut checked = 0;
    for (fixture, metadata) in [
        ("invoice", invoice()),
        ("invoice simple", invoice_simple()),
        ("actors", actors()),
    ] {
        let built = build(&metadata);
        for role in &built.metadata.roles {
            for (name, tool) in &built.catalog.role(role).tools {
                let CompiledTool::Aggregate(aggregate) = tool else {
                    continue;
                };
                let mut call = serde_json::Map::new();
                if !aggregate.functions.count {
                    let first = &aggregate.functions.fields[0];
                    let function = first
                        .functions
                        .first()
                        .map_or("count_distinct", |f| f.as_str());
                    call.insert(
                        "aggregates".to_owned(),
                        json!([{
                            "function": function,
                            "field": aggregate.model.tables.fields.name(first.field),
                        }]),
                    );
                }
                let required: serde_json::Map<String, Json> = aggregate
                    .model
                    .args
                    .0
                    .iter()
                    .filter(|arg| arg.required())
                    .map(|arg| (arg.name.to_string(), value_of(&arg.value_type)))
                    .collect();
                if !required.is_empty() {
                    call.insert("args".to_owned(), Json::Object(required));
                }
                let mut calls = vec![Json::Object(call.clone())];
                if aggregate.group_by {
                    call.insert(
                        "group_by".to_owned(),
                        json!([aggregate.model.tables.fields.name(0)]),
                    );
                    calls.push(Json::Object(call));
                }
                for arguments in calls {
                    let decoded = decode(tool, &arguments).unwrap_or_else(|error| {
                        panic!(
                            "{fixture}, role {role}, {name}: {arguments} does not decode: {error}"
                        )
                    });
                    built.plan(role, &decoded.request).unwrap_or_else(|error| {
                        panic!("{fixture}, role {role}, {name}: {arguments} does not plan: {error}")
                    });
                    checked += 1;
                }
            }
        }
    }
    // admin and user of each fixture, and the grouped calls of `Actors`.
    assert!(checked >= 8, "only {checked} calls");
}
