//! The row tools' decoder at its seam (ADR 0016, internal seam 2): argument
//! bytes in, a `QueryRequest` out, compared with a hand-written one; the
//! guardrails; every call the input schemas describe; and the invariant test,
//! which plans a minimal call of every query and get tool of every role.
//! All offline: planning does no I/O.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hasura_authn_core::Session;
use indexmap::IndexMap;
use open_dds::arguments::ArgumentName;
use open_dds::identifier::Identifier;
use open_dds::models::ModelName;
use open_dds::models::OrderByDirection;
use open_dds::permissions::Role;
use open_dds::query::{
    Alias, BooleanExpression, ComparisonOperator, ModelSelection, ModelTarget, ObjectFieldOperand,
    ObjectFieldSelection, ObjectFieldTarget, ObjectSubSelection, Operand, OrderByElement, Query,
    QueryRequest, QueryRequestV1, RelationshipSelection, RelationshipTarget, Value,
};
use open_dds::relationships::RelationshipName;
use open_dds::types::{FieldName, OperatorName};
use rowset_writer::{Cardinality, FieldSource, RootShape};
use serde_json::{Value as Json, json};

use super::{Decoded, DecodedCall, QUERY_ALIAS, ToolError};
use crate::catalog::Catalog;
use crate::settings::McpSettings;
use crate::tools::{CompiledTool, ModelTool, ValueType};

// ---------------------------------------------------------------------------
// Fixtures

pub(super) fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub(super) fn read_json(path: &Path) -> Json {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path:?}: {e}"))
}

/// The subgraphs of every file under one version, as the latency harness
/// composes a workload's metadata.
pub(super) fn compose(files: &[PathBuf]) -> Json {
    let mut version = None;
    let mut subgraphs = Vec::new();
    for file in files {
        let document = read_json(file);
        version.get_or_insert_with(|| document["version"].clone());
        if let Some(these) = document["subgraphs"].as_array() {
            subgraphs.extend(these.iter().cloned());
        }
    }
    json!({ "version": version.expect("a file"), "subgraphs": subgraphs })
}

/// The chinook workload's metadata: the reference query's, with permission
/// filters and relationships over several roles.
pub(super) fn chinook() -> Json {
    let workload = read_json(&repo().join("crates/latency-harness/workloads/chinook.json"));
    let files: Vec<PathBuf> = workload["stack"]["engine"]["metadata"]
        .as_array()
        .expect("the workload's metadata files")
        .iter()
        .map(|file| repo().join(file.as_str().expect("a path")))
        .collect();
    compose(&files)
}

/// The JSON:API golden tests' metadata: 19 models, 30 relationships, three roles.
pub(super) fn relationships() -> Json {
    read_json(&repo().join("crates/jsonapi/tests/static/metadata.json"))
}

/// An engine fixture whose model takes a required argument.
pub(super) fn model_arguments() -> Json {
    let tests = repo().join("crates/engine/tests/execute");
    compose(&[
        tests.join("models/select_many/select_with_args/metadata.json"),
        tests.join("common_metadata/postgres_connector_ndc_v02_schema.json"),
    ])
}

pub(super) struct Built {
    pub(super) metadata: metadata_resolve::Metadata,
    pub(super) catalog: Catalog,
}

pub(super) fn build(metadata: &Json) -> Built {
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
    pub(super) fn tool(&self, role: &str, name: &str) -> &CompiledTool {
        self.catalog
            .role(&Role::new(role))
            .tools
            .get(name)
            .unwrap_or_else(|| panic!("role {role} has no tool {name}"))
    }

    fn model_tool(&self, role: &str, name: &str) -> &Arc<ModelTool> {
        match self.tool(role, name) {
            CompiledTool::Query(tool) | CompiledTool::GetByKey(tool, _) => tool,
            _ => panic!("{name} is not a row tool"),
        }
    }

    /// The `tools/list` entries of `role`.
    fn listed(&self, role: &Role) -> Vec<Json> {
        let body: Json = serde_json::from_slice(&self.catalog.role(role).tools_list.body)
            .expect("the tools/list body is JSON");
        body["tools"].as_array().expect("a tools array").clone()
    }

    pub(super) fn plan(&self, role: &Role, request: &QueryRequest) -> Result<(), String> {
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

/// A session of `role` as `resolve_session` makes it: the role is a session
/// variable too, which the planner's permission rules read; and the session
/// variables the fixtures' permission filters read.
pub(super) fn session(role: &Role) -> Session {
    let mut variables = serde_json::Map::new();
    variables.insert(
        mokeql_brand::ROLE_SESSION_VARIABLE.to_owned(),
        json!({"Unparsed": role.to_string()}),
    );
    for fixture_variable in ["x-hasura-track-id", "x-hasura-user-id"] {
        variables.insert(fixture_variable.to_owned(), json!({"Unparsed": "1"}));
    }
    Session {
        role: role.clone(),
        variables: serde_json::from_value(Json::Object(variables)).expect("session variables"),
    }
}

fn decode(tool: &CompiledTool, arguments: &Json) -> Result<DecodedCall, ToolError> {
    tool.decode(arguments.to_string().as_bytes())
        .map(Decoded::into_call)
}

fn decoded(tool: &CompiledTool, arguments: &Json) -> QueryRequest {
    decode(tool, arguments)
        .unwrap_or_else(|error| panic!("{arguments} does not decode: {error}"))
        .request
}

fn error(tool: &CompiledTool, arguments: &Json) -> String {
    match decode(tool, arguments) {
        Ok(call) => panic!("{arguments} decodes: {:?}", call.request),
        Err(error) => error.message().to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Hand-written requests

pub(super) fn ident(name: &str) -> Identifier {
    Identifier::new(name).expect("an identifier")
}

fn field(name: &str) -> (Alias, ObjectSubSelection) {
    (
        Alias::new(ident(name)),
        ObjectSubSelection::Field(ObjectFieldSelection {
            target: ObjectFieldTarget {
                field_name: FieldName::new(ident(name)),
                arguments: IndexMap::new(),
            },
            selection: None,
        }),
    )
}

pub(super) fn fields(names: &[&str]) -> IndexMap<Alias, ObjectSubSelection> {
    names.iter().map(|name| field(name)).collect()
}

fn operand(name: &str) -> Operand {
    Operand::Field(ObjectFieldOperand {
        target: Box::new(ObjectFieldTarget {
            field_name: FieldName::new(ident(name)),
            arguments: IndexMap::new(),
        }),
        nested: None,
    })
}

fn compare(name: &str, operator: ComparisonOperator, value: Json) -> BooleanExpression {
    BooleanExpression::Comparison {
        operand: operand(name),
        operator,
        argument: Box::new(Value::Literal(value)),
    }
}

fn eq(name: &str, value: Json) -> BooleanExpression {
    compare(name, ComparisonOperator::Equals, value)
}

fn custom(name: &str, operator: &str, value: Json) -> BooleanExpression {
    compare(
        name,
        ComparisonOperator::Custom(OperatorName::new(operator.into())),
        value,
    )
}

fn order(name: &str, direction: OrderByDirection) -> OrderByElement {
    OrderByElement {
        operand: operand(name),
        direction,
    }
}

fn relationship(
    name: &str,
    selection: IndexMap<Alias, ObjectSubSelection>,
    target: impl FnOnce(&mut RelationshipTarget),
) -> (Alias, ObjectSubSelection) {
    let mut relationship_target = RelationshipTarget {
        relationship_name: RelationshipName::new(ident(name)),
        arguments: IndexMap::new(),
        filter: None,
        order_by: Vec::new(),
        limit: None,
        offset: None,
    };
    target(&mut relationship_target);
    (
        Alias::new(ident(name)),
        ObjectSubSelection::Relationship(RelationshipSelection {
            target: relationship_target,
            selection: Some(selection),
        }),
    )
}

/// `query` on chinook's `Albums` model (subgraph `default`), with `target` changed.
fn albums(
    selection: IndexMap<Alias, ObjectSubSelection>,
    target: impl FnOnce(&mut ModelTarget),
) -> QueryRequest {
    let mut model_target = ModelTarget {
        subgraph: open_dds::identifier::SubgraphName::new_without_validation("default"),
        model_name: ModelName::new(ident("Albums")),
        arguments: IndexMap::new(),
        filter: None,
        order_by: Vec::new(),
        limit: Some(50),
        offset: None,
    };
    target(&mut model_target);
    QueryRequest::V1(QueryRequestV1 {
        queries: IndexMap::from_iter([(
            Alias::new(ident(QUERY_ALIAS)),
            Query::Model(ModelSelection {
                target: model_target,
                selection,
            }),
        )]),
    })
}

/// The keys of a shape, with each relationship's keys after it.
fn shape_keys(shape: &RootShape) -> (Vec<String>, Cardinality) {
    let RootShape::Rows { shape, cardinality } = shape else {
        panic!("a rows shape");
    };
    let mut keys = Vec::new();
    for (key, source) in shape.fields() {
        match source {
            FieldSource::Column(column) => {
                assert_eq!(column.as_str(), key, "a field is read from its alias");
                keys.push(key.to_owned());
            }
            FieldSource::Relationship {
                column,
                shape,
                cardinality,
            } => {
                assert_eq!(column.as_str(), key);
                let inner: Vec<&str> = shape.fields().map(|(key, _)| key).collect();
                keys.push(format!("{key}{cardinality:?}{inner:?}"));
            }
            other => panic!("unexpected source {other:?}"),
        }
    }
    (keys, *cardinality)
}

// ---------------------------------------------------------------------------
// Decode tests: arguments in, a hand-written `QueryRequest` out

#[test]
fn a_call_with_no_arguments_takes_every_field_and_the_default_limit() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    let call = decode(tool, &json!({})).unwrap();
    assert_eq!(
        call.request,
        albums(fields(&["AlbumId", "Title", "ArtistId"]), |_| {})
    );
    // The precompiled default shape, not one built for the call.
    assert!(Arc::ptr_eq(
        &call.shape,
        &built.model_tool("admin", "query_albums").default_rows
    ));
    assert_eq!(
        shape_keys(&call.shape),
        (
            vec!["AlbumId".into(), "Title".into(), "ArtistId".into()],
            Cardinality::Many
        )
    );
}

#[test]
fn every_query_argument_decodes() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    let call = decode(
        tool,
        &json!({
            "fields": ["Title", "AlbumId", "Title"],
            "where": {
                "Title": {"_ilike": "%a%"},
                "Artist": {"Name": {"_eq": "AC/DC"}},
            },
            "order_by": [
                {"field": "Title", "direction": "desc"},
                {"field": "AlbumId"},
            ],
            "limit": 10,
            "offset": 5,
            "include": {
                "Tracks": {
                    "fields": ["Name"],
                    "where": {"Name": {"_eq": "x"}},
                    "order_by": [{"field": "Name", "direction": "asc"}],
                    "limit": 3,
                    "offset": 1,
                },
                "Artist": {"fields": ["Name"]},
            },
            "artist_id": 1,
        }),
    )
    .unwrap();
    let mut selection = fields(&["Title", "AlbumId"]);
    selection.extend([
        relationship("Tracks", fields(&["Name"]), |target| {
            target.filter = Some(eq("Name", json!("x")));
            target.order_by = vec![order("Name", OrderByDirection::Asc)];
            target.limit = Some(3);
            target.offset = Some(1);
        }),
        relationship("Artist", fields(&["Name"]), |_| {}),
    ]);
    assert_eq!(
        call.request,
        albums(selection, |target| {
            target.filter = Some(BooleanExpression::And(vec![
                custom("Title", "_ilike", json!("%a%")),
                BooleanExpression::Relationship {
                    operand: None,
                    relationship_name: RelationshipName::new(ident("Artist")),
                    predicate: Box::new(eq("Name", json!("AC/DC"))),
                },
                eq("ArtistId", json!(1)),
            ]));
            target.order_by = vec![
                order("Title", OrderByDirection::Desc),
                order("AlbumId", OrderByDirection::Asc),
            ];
            target.limit = Some(10);
            target.offset = Some(5);
        })
    );
    assert_eq!(
        shape_keys(&call.shape),
        (
            vec![
                "Title".into(),
                "AlbumId".into(),
                r#"TracksMany["Name"]"#.into(),
                r#"ArtistOne["Name"]"#.into(),
            ],
            Cardinality::Many
        )
    );
}

#[test]
fn each_operator_maps_to_the_comparison_operator_the_planner_resolves() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    let filter = |arguments: Json| match decoded(tool, &arguments) {
        QueryRequest::V1(request) => match request.queries.into_values().next() {
            Some(Query::Model(selection)) => selection.target.filter,
            _ => panic!("one model query"),
        },
    };
    // `_eq_opendd` is mapped to the connector's `_eq`; `_eq` on text is `_eq` itself.
    assert_eq!(
        filter(json!({"where": {"AlbumId": {"_eq_opendd": 3}}})),
        Some(eq("AlbumId", json!(3)))
    );
    assert_eq!(
        filter(json!({"where": {"Title": {"_eq": "a"}}})),
        Some(eq("Title", json!("a")))
    );
    assert_eq!(
        filter(json!({"where": {"Title": {"_ilike": "a"}}})),
        Some(custom("Title", "_ilike", json!("a")))
    );
    assert_eq!(
        filter(json!({"where": {"Title": {"_is_null": true}}})),
        Some(BooleanExpression::IsNull(operand("Title")))
    );
    assert_eq!(
        filter(json!({"where": {"Title": {"_is_null": false}}})),
        Some(BooleanExpression::Not(Box::new(BooleanExpression::IsNull(
            operand("Title")
        ))))
    );
    // Two operators on one field are two conjuncts.
    assert_eq!(
        filter(json!({"where": {"Title": {"_eq": "a", "_ilike": "b"}}})),
        Some(BooleanExpression::And(vec![
            eq("Title", json!("a")),
            custom("Title", "_ilike", json!("b")),
        ]))
    );
    // An empty `where` is no filter.
    assert_eq!(filter(json!({"where": {}})), None);
}

/// Pins the mapping against `plan/src/filter.rs`: `Equals` plans to the same
/// connector operator as the metadata operator it stands for, and every
/// operator of every comparable field plans (that half is in
/// `every_call_the_schemas_describe_decodes_and_plans`).
#[test]
fn equals_plans_like_the_equality_operator_it_replaces() {
    let built = build(&chinook());
    let role = Role::new("admin");
    for (arguments, field, operator) in [
        (
            json!({"where": {"AlbumId": {"_eq_opendd": 3}}}),
            "AlbumId",
            "_eq_opendd",
        ),
        (json!({"where": {"Title": {"_eq": "a"}}}), "Title", "_eq"),
    ] {
        let tool = built.tool("admin", "query_albums");
        let request = decoded(tool, &arguments);
        let QueryRequest::V1(v1) = &request;
        let Some(Query::Model(selection)) = v1.queries.values().next() else {
            panic!("one model query");
        };
        let Some(BooleanExpression::Comparison { argument, .. }) = &selection.target.filter else {
            panic!("one comparison");
        };
        let Value::Literal(value) = &**argument else {
            panic!("a literal");
        };
        let as_custom = albums(fields(&["AlbumId", "Title", "ArtistId"]), |target| {
            target.filter = Some(custom(field, operator, value.clone()));
        });
        let plan = |request: &QueryRequest| {
            format!(
                "{:?}",
                plan::plan_query_request(
                    request,
                    &built.metadata,
                    &session(&role),
                    &reqwest::header::HeaderMap::new(),
                )
                .expect("plans")
            )
        };
        assert_eq!(plan(&request), plan(&as_custom), "{arguments}");
    }
}

#[test]
fn logical_operators_nest() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    let request = decoded(
        tool,
        &json!({"where": {
            "_and": [{"AlbumId": {"_eq_opendd": 1}}, {"Title": {"_eq": "a"}, "ArtistId": {"_eq_opendd": 2}}],
            "_or": [{"AlbumId": {"_eq_opendd": 3}}, {}],
            "_not": {"Tracks": {"Name": {"_eq": "x"}}},
        }}),
    );
    assert_eq!(
        request,
        albums(fields(&["AlbumId", "Title", "ArtistId"]), |target| {
            target.filter = Some(BooleanExpression::And(vec![
                BooleanExpression::And(vec![
                    eq("AlbumId", json!(1)),
                    BooleanExpression::And(vec![eq("Title", json!("a")), eq("ArtistId", json!(2))]),
                ]),
                BooleanExpression::Or(vec![
                    eq("AlbumId", json!(3)),
                    BooleanExpression::And(vec![]),
                ]),
                BooleanExpression::Not(Box::new(BooleanExpression::Relationship {
                    operand: None,
                    relationship_name: RelationshipName::new(ident("Tracks")),
                    predicate: Box::new(eq("Name", json!("x"))),
                })),
            ]));
        })
    );
}

#[test]
fn flat_arguments_are_equality_conjuncts_in_call_order() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    assert_eq!(
        decoded(tool, &json!({"artist_id": 1})),
        albums(fields(&["AlbumId", "Title", "ArtistId"]), |target| {
            target.filter = Some(eq("ArtistId", json!(1)));
        })
    );
    assert_eq!(
        decoded(
            tool,
            &json!({"album_id": 2, "where": {"Title": {"_eq": "a"}}, "artist_id": 1})
        ),
        albums(fields(&["AlbumId", "Title", "ArtistId"]), |target| {
            target.filter = Some(BooleanExpression::And(vec![
                eq("AlbumId", json!(2)),
                eq("Title", json!("a")),
                eq("ArtistId", json!(1)),
            ]));
        })
    );
}

#[test]
fn get_by_key_filters_on_every_key_field_and_takes_one_row() {
    let built = build(&chinook());
    let tool = built.tool("admin", "get_albums_by_album_id");
    let call = decode(tool, &json!({"album_id": 7})).unwrap();
    assert_eq!(
        call.request,
        albums(fields(&["AlbumId", "Title", "ArtistId"]), |target| {
            target.filter = Some(eq("AlbumId", json!(7)));
            target.limit = Some(1);
        })
    );
    assert!(Arc::ptr_eq(
        &call.shape,
        &built
            .model_tool("admin", "get_albums_by_album_id")
            .default_row
    ));

    let call = decode(
        tool,
        &json!({"fields": ["Title"], "include": {"Tracks": {"limit": 2}}, "album_id": 7}),
    )
    .unwrap();
    let mut selection = fields(&["Title"]);
    selection.extend([relationship(
        "Tracks",
        fields(&["TrackId_opendd", "Name", "AlbumId", "GenreId"]),
        |target| target.limit = Some(2),
    )]);
    assert_eq!(
        call.request,
        albums(selection, |target| {
            target.filter = Some(eq("AlbumId", json!(7)));
            target.limit = Some(1);
        })
    );
    assert_eq!(shape_keys(&call.shape).1, Cardinality::One);
}

#[test]
fn an_array_include_takes_its_targets_default_limit() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    let mut selection = fields(&["AlbumId", "Title", "ArtistId"]);
    selection.extend([
        relationship(
            "Tracks",
            fields(&["TrackId_opendd", "Name", "AlbumId", "GenreId"]),
            |target| target.limit = Some(50),
        ),
        // An object relationship has no limit.
        relationship("Artist", fields(&["ArtistId", "Name"]), |_| {}),
    ]);
    assert_eq!(
        decoded(tool, &json!({"include": {"Tracks": {}, "Artist": {}}})),
        albums(selection, |_| {})
    );
}

#[test]
fn model_arguments_decode_and_required_ones_must_be_given() {
    let built = build(&model_arguments());
    let tool = built.tool("admin", "query_articles_by_author");
    let request = decoded(tool, &json!({"args": {"author_id": 1}}));
    let QueryRequest::V1(v1) = &request;
    let Some(Query::Model(selection)) = v1.queries.values().next() else {
        panic!("one model query");
    };
    assert_eq!(
        selection.target.arguments,
        IndexMap::<_, _>::from_iter([(
            ArgumentName::new(ident("author_id")),
            Value::Literal(json!(1))
        )])
    );
    assert!(error(tool, &json!({})).contains("argument `args` is required"));
    assert!(error(tool, &json!({"args": {}})).contains("`args.author_id` is required"));
    let message = error(tool, &json!({"args": {"author": 1}}));
    assert!(
        message.contains(r#"no argument `author`; its arguments are "author_id""#),
        "{message}"
    );
    let message = error(tool, &json!({"args": {"author_id": "1"}}));
    assert!(
        message.contains("`args.author_id` takes an integer, not a string"),
        "{message}"
    );
}

/// A model with arguments and a unique identifier: its `get_*` takes `args`
/// too, so a required argument can be given and planned.
#[test]
fn get_by_key_takes_the_models_arguments() {
    let built = build(&model_arguments());
    let tool = built.tool("admin", "get_articles_by_author_by_article_id");
    let listed = built
        .listed(&Role::new("admin"))
        .into_iter()
        .find(|tool| tool["name"] == "get_articles_by_author_by_article_id")
        .expect("listed");
    assert_eq!(
        listed["inputSchema"]["required"],
        json!(["article_id", "args"])
    );
    let request = decoded(tool, &json!({"article_id": 1, "args": {"author_id": 2}}));
    let QueryRequest::V1(v1) = &request;
    let Some(Query::Model(selection)) = v1.queries.values().next() else {
        panic!("one model query");
    };
    assert_eq!(
        selection.target.arguments,
        IndexMap::<_, _>::from_iter([(
            ArgumentName::new(ident("author_id")),
            Value::Literal(json!(2))
        )])
    );
    assert_eq!(selection.target.filter, Some(eq("article_id", json!(1))));
    assert_eq!(selection.target.limit, Some(1));
    built
        .plan(&Role::new("admin"), &request)
        .expect("the call plans");
    assert!(error(tool, &json!({"article_id": 1})).contains("argument `args` is required"));
}

// ---------------------------------------------------------------------------
// Errors name the allowed values

#[test]
fn errors_name_the_allowed_values() {
    let built = build(&chinook());
    let query = built.tool("admin", "query_albums");
    let get = built.tool("admin", "get_albums_by_album_id");
    for (tool, arguments, expected) in [
        (
            query,
            json!({"field": ["Title"]}),
            r#"unknown argument `field`; the arguments are "fields", "where", "order_by", "limit", "offset", "include", "album_id", "artist_id""#,
        ),
        (
            get,
            json!({"album_id": 1, "limit": 2}),
            r#"unknown argument `limit`; the arguments are "album_id", "fields", "include""#,
        ),
        (
            query,
            json!({"fields": ["Name"]}),
            r#"unknown field `Name`; the fields are "AlbumId", "Title", "ArtistId""#,
        ),
        (
            query,
            json!({"where": {"Title": {"_like": "a"}}}),
            r#"`Title` in `where` has no operator `_like`; its operators are "_eq", "_ilike", "_is_null""#,
        ),
        (
            query,
            json!({"where": {"Name": {"_eq": "a"}}}),
            r#"`where` of Albums has no key `Name`; its keys are "AlbumId", "Title", "ArtistId", "Artist", "Tracks", "_and", "_or", "_not""#,
        ),
        (
            query,
            json!({"where": {"Artist": {"Artist": {}}}}),
            r#"`where` of Artist has no key `Artist`; its keys are "ArtistId", "Name", "_and", "_or", "_not""#,
        ),
        (
            query,
            json!({"include": {"Genre": {}}}),
            r#"unknown include `Genre`; the includes are "Artist", "Tracks""#,
        ),
        (
            query,
            json!({"include": {"Artist": {"limit": 1}}}),
            r#"include `Artist` has no argument `limit`; its arguments are "fields""#,
        ),
        (
            query,
            json!({"order_by": [{"field": "Title", "direction": "up"}]}),
            r#"`order_by` has no direction `up`; the directions are "asc", "desc""#,
        ),
        (
            query,
            json!({"order_by": [{"direction": "asc"}]}),
            r#"an `order_by` element needs a `field`, one of "AlbumId", "Title", "ArtistId""#,
        ),
        (
            query,
            json!({"where": {"AlbumId": {"_eq_opendd": "1"}}}),
            "operator `_eq_opendd` of `AlbumId` in `where` takes an integer, not a string",
        ),
        (
            query,
            json!({"artist_id": null}),
            "argument `artist_id` takes an integer, not null",
        ),
        (
            get,
            json!({"album_id": 1.5}),
            "argument `album_id` takes an integer, not a number",
        ),
        (
            query,
            json!({"limit": -1}),
            "`limit` is -1; it must be a whole number, 0 or more",
        ),
        (
            query,
            json!({"limit": "5"}),
            "expected `limit` to be a whole number, 0 or more",
        ),
        (
            query,
            json!({"fields": "Title"}),
            "expected an array of field names",
        ),
        (
            query,
            json!({"where": {"_and": {}}}),
            "expected an array of `where` objects",
        ),
        (
            query,
            json!({"where": {"Title": {"_is_null": 1}}}),
            "operator `_is_null` of `Title` in `where` takes a boolean, not a number",
        ),
        (query, json!([]), "expected an object of arguments"),
        (get, json!({}), "argument `album_id` is required"),
    ] {
        let message = error(tool, &arguments);
        assert!(
            message.contains(expected),
            "{arguments}: {message:?} does not contain {expected:?}"
        );
    }
    // A name given twice, and bytes after the object.
    let twice = query.decode(br#"{"limit":1,"limit":2}"#).unwrap_err();
    assert!(
        twice.message().contains("argument `limit` is given twice"),
        "{twice}"
    );
    let twice = query
        .decode(br#"{"artist_id":1,"artist_id":2}"#)
        .unwrap_err();
    assert!(
        twice
            .message()
            .contains("argument `artist_id` is given twice"),
        "{twice}"
    );
    let twice = query
        .decode(br#"{"include":{"Artist":{},"Artist":{}}}"#)
        .unwrap_err();
    assert!(
        twice.message().contains("include `Artist` is given twice"),
        "{twice}"
    );
    let trailing = query.decode(br"{} {}").unwrap_err();
    assert!(
        trailing.message().contains("trailing characters"),
        "{trailing}"
    );
    // Escaped names are read like plain ones.
    assert!(query.decode(br#"{"fi\u0065lds":["Titl\u0065"]}"#).is_ok());
}

// ---------------------------------------------------------------------------
// Guardrails

#[test]
fn limit_over_the_maximum_is_an_error_naming_it() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    assert!(decode(tool, &json!({"limit": 1000})).is_ok());
    assert_eq!(
        error(tool, &json!({"limit": 1001})),
        "limit 1001 is over the maximum of 1000"
    );
    let message = error(tool, &json!({"include": {"Tracks": {"limit": 1001}}}));
    assert!(
        message.contains("include `Tracks`: limit 1001 is over the maximum of 1000"),
        "{message}"
    );
}

#[test]
fn limits_follow_the_settings_and_each_include_its_target() {
    let built = build(&chinook());
    let original = built.model_tool("admin", "query_albums");
    // A hand-filled table: Albums capped at 5 with a default of 2; Tracks at 3.
    let mut tool = (**original).clone();
    let mut tables = (*tool.tables).clone();
    tables.limits.default_limit = 2;
    tables.limits.max_limit = 5;
    tool.tables = Arc::new(tables);
    let tracks = tool.includes.0.get_mut("Tracks").expect("a Tracks include");
    let mut target = (*tracks.tables).clone();
    target.limits.default_limit = 1;
    target.limits.max_limit = 3;
    tracks.tables = Arc::new(target);
    let tool = CompiledTool::Query(Arc::new(tool));

    let limits = |arguments: Json| match decoded(&tool, &arguments) {
        QueryRequest::V1(request) => match request.queries.into_values().next() {
            Some(Query::Model(selection)) => (
                selection.target.limit,
                selection
                    .selection
                    .get("Tracks")
                    .map(|tracks| match tracks {
                        ObjectSubSelection::Relationship(tracks) => tracks.target.limit,
                        _ => panic!("a relationship"),
                    }),
            ),
            _ => panic!("one model query"),
        },
    };
    assert_eq!(limits(json!({})), (Some(2), None));
    assert_eq!(
        limits(json!({"limit": 5, "include": {"Tracks": {}}})),
        (Some(5), Some(Some(1)))
    );
    assert_eq!(
        limits(json!({"include": {"Tracks": {"limit": 3}}})),
        (Some(2), Some(Some(3)))
    );
    assert_eq!(
        error(&tool, &json!({"limit": 6})),
        "limit 6 is over the maximum of 5"
    );
    assert!(
        error(&tool, &json!({"include": {"Tracks": {"limit": 4}}}))
            .contains("include `Tracks`: limit 4 is over the maximum of 3")
    );
}

/// `query_albums` with a hand-filled required filter on `ArtistId` (none
/// exist before phase 4).
fn requiring_artist_id(built: &Built) -> CompiledTool {
    let original = built.model_tool("admin", "query_albums");
    let mut tool = (**original).clone();
    let mut tables = (*tool.tables).clone();
    let field = tables.fields.0.get_index_of("ArtistId").expect("ArtistId");
    tables.limits.required_filters.insert(field);
    tool.tables = Arc::new(tables);
    CompiledTool::Query(Arc::new(tool))
}

#[test]
fn only_a_top_level_conjunct_satisfies_a_required_filter() {
    let built = build(&chinook());
    let tool = requiring_artist_id(&built);
    for satisfied in [
        json!({"artist_id": 1}),
        json!({"where": {"ArtistId": {"_eq_opendd": 1}}}),
        json!({"where": {"_and": [{"Title": {"_eq": "a"}}, {"_and": [{"ArtistId": {"_eq_opendd": 1}}]}]}}),
        json!({"where": {"ArtistId": {"_is_null": true}}}),
    ] {
        assert!(decode(&tool, &satisfied).is_ok(), "{satisfied}");
    }
    for unsatisfied in [
        json!({}),
        json!({"album_id": 1}),
        json!({"where": {"ArtistId": {}}}),
        json!({"where": {"ArtistId": {"_is_null": false}}}),
        json!({"where": {"_or": [{"ArtistId": {"_eq_opendd": 1}}]}}),
        json!({"where": {"_and": [{"_or": [{"ArtistId": {"_eq_opendd": 1}}]}]}}),
        json!({"where": {"_not": {"ArtistId": {"_eq_opendd": 1}}}}),
        json!({"where": {"Artist": {"ArtistId": {"_eq_opendd": 1}}}}),
        json!({"include": {"Tracks": {"where": {"AlbumId": {"_eq_opendd": 1}}}}}),
    ] {
        assert_eq!(
            error(&tool, &unsatisfied),
            "this tool needs a filter on `ArtistId`: give it as a flat argument or in `where`, \
             outside `_or` and `_not`",
            "{unsatisfied}"
        );
    }
}

#[test]
fn get_by_key_and_includes_ignore_required_filters() {
    let built = build(&chinook());
    let CompiledTool::Query(tool) = requiring_artist_id(&built) else {
        unreachable!()
    };
    // The key bounds the result to one row.
    assert!(
        CompiledTool::GetByKey(tool.clone(), 0)
            .decode(br#"{"album_id":1}"#)
            .is_ok()
    );
    // An include's rows are bounded by its parent row: a Tracks requirement
    // does not apply to the Tracks include of Albums.
    let mut albums = (*tool).clone();
    let tracks = albums
        .includes
        .0
        .get_mut("Tracks")
        .expect("a Tracks include");
    let mut target = (*tracks.tables).clone();
    target.limits.required_filters.insert(0);
    tracks.tables = Arc::new(target);
    let albums = CompiledTool::Query(Arc::new(albums));
    assert!(
        albums
            .decode(br#"{"artist_id":1,"include":{"Tracks":{}}}"#)
            .is_ok()
    );
}

// ---------------------------------------------------------------------------
// Every call the schemas describe decodes, and plans

/// A value the JSON Schema `schema` accepts.
fn sample(schema: &Json) -> Json {
    if let Some(values) = schema["enum"].as_array() {
        return values[0].clone();
    }
    let json_type = match &schema["type"] {
        Json::Array(types) => types[0].as_str().unwrap_or(""),
        Json::String(json_type) => json_type.as_str(),
        _ => return json!(1),
    };
    match json_type {
        "integer" => json!(1),
        "number" => json!(1.5),
        "string" => json!("a"),
        "boolean" => json!(true),
        "array" => json!([sample(&schema["items"])]),
        "object" => Json::Object(
            strings(&schema["required"])
                .into_iter()
                .map(|name| (name.to_owned(), sample(&schema["properties"][name])))
                .collect(),
        ),
        other => panic!("unexpected type {other}"),
    }
}

/// The `$defs` entry `reference` points at.
fn def<'s>(schema: &'s Json, reference: &Json) -> &'s Json {
    let name = reference["$ref"]
        .as_str()
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        .unwrap_or_else(|| panic!("a $defs reference: {reference}"));
    &schema["$defs"][name]
}

fn strings(value: &Json) -> Vec<&str> {
    value
        .as_array()
        .map(|values| values.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default()
}

/// One `where` object per key and operator `where_schema` lists: each field
/// with each operator, `_is_null`, each relationship with each of its target's
/// fields, and the logical operators.
fn where_calls(schema: &Json, where_schema: &Json, depth: u8) -> Vec<Json> {
    let mut calls = Vec::new();
    let properties = where_schema["properties"].as_object().expect("properties");
    for (key, property) in properties {
        match key.as_str() {
            "_and" | "_or" => calls.push(json!({ key: [{}] })),
            "_not" => calls.push(json!({ key: {} })),
            _ => {
                let target = def(schema, property);
                let operators = target["properties"].as_object().expect("properties");
                if operators.contains_key("_is_null") {
                    for (operator, operator_schema) in operators {
                        calls.push(json!({ key: { operator: sample(operator_schema) } }));
                    }
                } else {
                    assert!(depth == 0, "a relationship predicate goes one level deep");
                    calls.push(json!({ key: {} }));
                    for nested in where_calls(schema, target, depth + 1) {
                        calls.push(json!({ key: nested }));
                    }
                }
            }
        }
    }
    calls
}

/// Calls of `tool` built from its schema's enums and properties: one per
/// field, sort key and direction, include and its arguments, `where` key and
/// operator, flat argument and bound of `limit`, each beside the required ones.
fn schema_calls(tool: &Json) -> Vec<Json> {
    let schema = &tool["inputSchema"];
    let properties = schema["properties"].as_object().expect("properties");
    let mut base = serde_json::Map::new();
    for required in strings(&schema["required"]) {
        base.insert(required.to_owned(), sample(&properties[required]));
    }
    let call = |key: &str, value: Json| {
        let mut call = base.clone();
        call.insert(key.to_owned(), value);
        Json::Object(call)
    };
    let mut calls = vec![Json::Object(base.clone())];
    for (name, property) in properties {
        match name.as_str() {
            "fields" => {
                for field in strings(&property["items"]["enum"]) {
                    calls.push(call(name, json!([field])));
                }
            }
            "order_by" => {
                for field in strings(&property["items"]["properties"]["field"]["enum"]) {
                    for direction in ["asc", "desc"] {
                        calls.push(call(
                            name,
                            json!([{"field": field, "direction": direction}]),
                        ));
                    }
                }
            }
            "where" => {
                for where_call in where_calls(schema, def(schema, property), 0) {
                    calls.push(call(name, where_call));
                }
            }
            "limit" => {
                calls.push(call(name, property["default"].clone()));
                calls.push(call(name, property["maximum"].clone()));
            }
            "offset" => calls.push(call(name, json!(0))),
            "include" => {
                for (relationship, selection) in
                    property["properties"].as_object().expect("properties")
                {
                    calls.push(call(name, json!({ relationship: {} })));
                    let arguments = selection["properties"].as_object().expect("properties");
                    for (argument, argument_schema) in arguments {
                        let values: Vec<Json> = match argument.as_str() {
                            "fields" => strings(&argument_schema["items"]["enum"])
                                .into_iter()
                                .map(|field| json!([field]))
                                .collect(),
                            "where" => where_calls(schema, def(schema, argument_schema), 1),
                            "order_by" => {
                                strings(&argument_schema["items"]["properties"]["field"]["enum"])
                                    .into_iter()
                                    .map(|field| json!([{"field": field, "direction": "desc"}]))
                                    .collect()
                            }
                            "limit" => vec![argument_schema["maximum"].clone()],
                            "offset" => vec![json!(2)],
                            other => panic!("unexpected include argument {other}"),
                        };
                        for value in values {
                            calls.push(call(name, json!({ relationship: { argument: value } })));
                        }
                    }
                }
            }
            "args" => {
                let mut args = serde_json::Map::new();
                for (arg, arg_schema) in property["properties"].as_object().expect("properties") {
                    args.insert(arg.clone(), sample(arg_schema));
                }
                calls.push(call(name, Json::Object(args)));
            }
            // A flat or key argument.
            _ => calls.push(call(name, sample(property))),
        }
    }
    calls
}

#[test]
fn every_call_the_schemas_describe_decodes_and_plans() {
    let mut checked = 0;
    for metadata in [chinook(), relationships(), model_arguments()] {
        let built = build(&metadata);
        for role in &built.metadata.roles {
            for listed in built.listed(role) {
                let name = listed["name"].as_str().expect("a name");
                let tool = &built.catalog.role(role).tools[name];
                if !matches!(tool, CompiledTool::Query(_) | CompiledTool::GetByKey(..)) {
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
    assert!(checked > 500, "only {checked} calls");
}

// ---------------------------------------------------------------------------
// The invariant: every query and get tool of every role plans

/// A value of `value_type`.
pub(super) fn value_of(value_type: &ValueType) -> Json {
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

/// The smallest call a tool takes: its required arguments and nothing else.
fn minimal_call(tool: &CompiledTool) -> Json {
    let (model, key) = match tool {
        CompiledTool::Query(model) => (model, None),
        CompiledTool::GetByKey(model, key) => (model, Some(*key)),
        _ => unreachable!("only row tools"),
    };
    let mut call = serde_json::Map::new();
    if let Some(key) = key {
        for (name, field) in &model.keys[key].args {
            call.insert(
                name.to_string(),
                value_of(&model.tables.field_types[*field]),
            );
        }
    }
    let required: serde_json::Map<String, Json> = model
        .args
        .0
        .iter()
        .filter(|arg| arg.required())
        .map(|arg| (arg.name.to_string(), value_of(&arg.value_type)))
        .collect();
    if !required.is_empty() {
        call.insert("args".to_owned(), Json::Object(required));
    }
    Json::Object(call)
}

#[test]
fn a_minimal_call_of_every_query_and_get_tool_of_every_role_plans() {
    for (fixture, metadata, at_least) in [
        ("chinook", chinook(), 20),
        ("relationships", relationships(), 20),
        ("model arguments", model_arguments(), 2),
    ] {
        let built = build(&metadata);
        let mut checked = 0;
        for role in &built.metadata.roles {
            for (name, tool) in &built.catalog.role(role).tools {
                if !matches!(tool, CompiledTool::Query(_) | CompiledTool::GetByKey(..)) {
                    continue;
                }
                let arguments = minimal_call(tool);
                let call = decode(tool, &arguments).unwrap_or_else(|error| {
                    panic!("{fixture}, role {role}, {name}: {arguments} does not decode: {error}")
                });
                built.plan(role, &call.request).unwrap_or_else(|error| {
                    panic!("{fixture}, role {role}, {name}: {arguments} does not plan: {error}")
                });
                checked += 1;
            }
        }
        assert!(checked >= at_least, "{fixture}: only {checked} tools");
    }
}

// ---------------------------------------------------------------------------
// The reference call of the benches

/// The MCP twin of `albums_artist_50`, as `benches/decode.rs` and
/// `benches/iai_mcp_decode.rs` send it.
#[test]
fn the_reference_call_decodes_to_the_reference_query() {
    let built = build(&chinook());
    let tool = built.tool("admin", "query_albums");
    let call = tool
        .decode(br#"{"fields":["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}}"#)
        .unwrap()
        .into_call();
    let mut selection = fields(&["AlbumId", "Title"]);
    selection.extend([relationship(
        "Artist",
        fields(&["ArtistId", "Name"]),
        |_| {},
    )]);
    assert_eq!(
        call.request,
        albums(selection, |target| {
            target.order_by = vec![order("AlbumId", OrderByDirection::Asc)];
        })
    );
    built
        .plan(&Role::new("admin"), &call.request)
        .expect("the reference call plans");
}

#[path = "decoded_calls_tests.rs"]
mod decoded_calls;
