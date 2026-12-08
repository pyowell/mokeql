//! Compact mode's decoders at their seam: argument bytes in, a request (or a
//! prebuilt result) out. The guardrail walk of `query` at every level, what
//! a role cannot see refused, the output shapes compiled from a request
//! nested two levels deep, `describe_model` equal to the model card,
//! `call_command` equal to the per-model function tool in any member order,
//! and the invariant: a minimal `query` of every model every role sees plans.
//! All offline: planning does no I/O.

use std::sync::Arc;

use open_dds::permissions::Role;
use open_dds::query::QueryRequest;
use rowset_writer::{Cardinality, FieldSource, OutputShape, RootShape};
use serde_json::{Value as Json, json};

use super::super::command::tests::functions;
use super::super::tests::{Built, build, chinook, model_arguments, relationships, value_of};
use super::super::{Decoded, QueriesCall, ToolError};
use crate::catalog::Catalog;
use crate::compact::QueryTables;
use crate::names::snake_case;
use crate::settings::{McpSettings, ToolMode};
use crate::tools::{CompiledTool, FieldSet, Limits};

/// A fixture's per-model catalog (`built`) and its catalog in compact mode.
struct Compact {
    built: Built,
    compact: Catalog,
}

fn compact_with(metadata: &Json, settings: &McpSettings) -> Compact {
    let built = build(metadata);
    let (compact, _) = Catalog::new(&built.metadata, settings);
    Compact { built, compact }
}

fn compact(metadata: &Json) -> Compact {
    compact_with(
        metadata,
        &McpSettings {
            tool_mode: ToolMode::Compact,
            ..McpSettings::default()
        },
    )
}

impl Compact {
    fn tool(&self, role: &str, name: &str) -> &CompiledTool {
        self.compact
            .role(&Role::new(role))
            .tools
            .get(name)
            .unwrap_or_else(|| panic!("role {role} has no compact tool {name}"))
    }

    fn call(&self, role: &str, name: &str, arguments: &Json) -> Result<Decoded, ToolError> {
        self.tool(role, name)
            .decode(arguments.to_string().as_bytes())
    }

    fn query(&self, role: &str, request: &Json) -> Result<QueriesCall, ToolError> {
        match self.call(role, "query", &json!({ "request": request }))? {
            Decoded::Queries(queries) => Ok(queries),
            other => panic!("query decoded to {other:?}"),
        }
    }

    fn refused(&self, role: &str, request: &Json) -> String {
        match self.query(role, request) {
            Ok(call) => panic!("{request} decodes: {:?}", call.request),
            Err(error) => error.message().to_owned(),
        }
    }

    fn plan(&self, role: &str, request: &QueryRequest) -> Result<(), String> {
        self.built.plan(&Role::new(role), request)
    }
}

fn field(name: &str) -> Json {
    json!({ "field": { "fieldName": name } })
}

/// A model query of the chinook fixture's subgraph.
fn model(name: &str, body: &Json) -> Json {
    let mut query = json!({ "subgraph": "default", "modelName": name });
    for (key, value) in body.as_object().expect("an object") {
        query[key] = value.clone();
    }
    json!({ "model": query })
}

fn request(queries: &Json) -> Json {
    json!({ "version": "v1", "queries": queries })
}

/// The output keys of an object shape, with each relationship's own keys and
/// cardinality.
fn keys(shape: &OutputShape) -> Json {
    Json::Array(
        shape
            .fields()
            .map(|(key, source)| match source {
                FieldSource::Column(column) => {
                    assert_eq!(column.as_str(), key, "a column is read under its alias");
                    json!(key)
                }
                FieldSource::Relationship {
                    column,
                    shape,
                    cardinality,
                } => {
                    assert_eq!(column.as_str(), key);
                    json!({ key: keys(shape), "many": *cardinality == Cardinality::Many })
                }
                FieldSource::Aggregates { column, shape } => {
                    assert_eq!(column.as_str(), key);
                    json!({ key: shape.fields().map(|(name, _)| name).collect::<Vec<_>>() })
                }
                other => panic!("unexpected source {other:?}"),
            })
            .collect(),
    )
}

/// The MCP twin of the latency harness's `artists_albums_tracks`: two levels
/// of array relationships, which per-model tools cannot express.
fn artists_albums_tracks() -> Json {
    request(&json!({ "artists": model("Artist", &json!({
        "orderBy": [{ "operand": field("ArtistId"), "direction": "Asc" }],
        "limit": 10,
        "selection": {
            "ArtistId": field("ArtistId"),
            "Name": field("Name"),
            "Albums": { "relationship": {
                "relationshipName": "Albums",
                "selection": {
                    "AlbumId": field("AlbumId"),
                    "Title": field("Title"),
                    "Tracks": { "relationship": {
                        "relationshipName": "Tracks",
                        "selection": {
                            "TrackId_opendd": field("TrackId_opendd"),
                            "Name": field("Name"),
                        },
                    } },
                },
            } },
        },
    })) }))
}

// ---------------------------------------------------------------------------
// query: shapes and default limits

#[test]
fn a_query_two_levels_deep_gets_default_limits_its_shape_and_plans() {
    let fixture = compact(&chinook());
    let call = fixture
        .query("admin", &artists_albums_tracks())
        .expect("the query decodes");

    // Each array relationship gets the default limit; the root keeps its own.
    let mut expected = artists_albums_tracks();
    let albums =
        &mut expected["queries"]["artists"]["model"]["selection"]["Albums"]["relationship"];
    albums["limit"] = json!(50);
    albums["selection"]["Tracks"]["relationship"]["limit"] = json!(50);
    let expected: QueryRequest = serde_json::from_value(expected).expect("a request");
    assert_eq!(call.request, expected);

    let [(alias, output)] = &call.outputs[..] else {
        panic!("one output: {:?}", call.outputs);
    };
    assert_eq!(alias.as_str(), "artists");
    let RootShape::Rows { shape, cardinality } = &output.shape else {
        panic!("rows: {:?}", output.shape);
    };
    assert_eq!(*cardinality, Cardinality::Many);
    assert_eq!(
        keys(shape),
        json!(["ArtistId", "Name", { "Albums": ["AlbumId", "Title", {
            "Tracks": ["TrackId_opendd", "Name"], "many": true,
        }], "many": true }])
    );
    fixture
        .plan("admin", &call.request)
        .expect("the request plans");
}

#[test]
fn several_queries_keep_their_aliases_order_and_kinds() {
    let fixture = compact(&chinook());
    let call = fixture
        .query(
            "admin",
            &request(&json!({
                "tracks": model("Tracks", &json!({
                    "selection": {
                        "id": field("TrackId_opendd"),
                        "album": { "relationship": {
                            "relationshipName": "Album",
                            "selection": { "title": field("Title") },
                        } },
                    },
                })),
                "count": { "modelAggregate": {
                    "subgraph": "default", "modelName": "Albums",
                    "selection": { "how_many": { "function": { "count": {} } } },
                } },
                "per_artist": { "modelGroups": {
                    "subgraph": "default", "modelName": "Albums",
                    "selection": { "albums": { "function": { "count": {} } } },
                    "dimensions": { "dimensions": {
                        "artist": { "field": { "column": { "field": { "fieldName": "ArtistId" } } } },
                    } },
                } },
            })),
        )
        .expect("the queries decode");
    let aliases: Vec<&str> = call
        .outputs
        .iter()
        .map(|(alias, _)| alias.as_str())
        .collect();
    assert_eq!(aliases, ["tracks", "count", "per_artist"]);

    let RootShape::Rows { shape, .. } = &call.outputs[0].1.shape else {
        panic!("rows");
    };
    // An object relationship is one row, and keeps no limit of its own.
    assert_eq!(
        keys(shape),
        json!(["id", { "album": ["title"], "many": false }])
    );
    let open_dds::query::QueryRequest::V1(v1) = &call.request;
    let open_dds::query::Query::Model(tracks) = &v1.queries[0] else {
        panic!("a model query");
    };
    assert_eq!(tracks.target.limit, Some(50));
    let open_dds::query::ObjectSubSelection::Relationship(album) = &tracks.selection[1] else {
        panic!("a relationship");
    };
    assert_eq!(album.target.limit, None);

    let RootShape::Aggregates(aggregates) = &call.outputs[1].1.shape else {
        panic!("aggregates");
    };
    assert_eq!(
        aggregates.fields().map(|(key, _)| key).collect::<Vec<_>>(),
        ["how_many"]
    );
    let RootShape::Groups(groups) = &call.outputs[2].1.shape else {
        panic!("groups");
    };
    assert_eq!(groups.dimensions(), ["artist"]);
    let open_dds::query::Query::ModelGroups(per_artist) = &v1.queries[2] else {
        panic!("a groups query");
    };
    assert_eq!(
        per_artist.dimensions.limit,
        Some(50),
        "groups get the default limit"
    );
    for (_, output) in &call.outputs[1..] {
        assert!(matches!(
            output.process_response_as,
            plan_types::ProcessResponseAs::Aggregates
        ));
    }
}

// ---------------------------------------------------------------------------
// The guardrail walk

#[test]
fn a_limit_over_the_maximum_is_refused_at_every_level() {
    let fixture = compact(&chinook());
    let over = |path: &[&str]| {
        let mut request = artists_albums_tracks();
        let mut target = &mut request["queries"]["artists"]["model"];
        for step in path {
            target = &mut target["selection"][*step]["relationship"];
        }
        target["limit"] = json!(1001);
        fixture.refused("admin", &request)
    };
    for path in [&[][..], &["Albums"], &["Albums", "Tracks"]] {
        assert_eq!(
            over(path),
            "query `artists`: limit 1001 is over the maximum of 1000",
            "{path:?}"
        );
    }
    let at_most = artists_albums_tracks();
    let mut at_most = at_most;
    at_most["queries"]["artists"]["model"]["limit"] = json!(1000);
    fixture
        .query("admin", &at_most)
        .expect("the maximum itself is fine");

    let groups = request(&json!({ "g": { "modelGroups": {
        "subgraph": "default", "modelName": "Albums",
        "selection": { "n": { "function": { "count": {} } } },
        "dimensions": { "dimensions": {
            "artist": { "field": { "column": { "field": { "fieldName": "ArtistId" } } } },
        }, "limit": 5000 },
    } } }));
    assert_eq!(
        fixture.refused("admin", &groups),
        "query `g`: limit 5000 is over the maximum of 1000"
    );
    let aggregate = request(&json!({ "a": { "modelAggregate": {
        "subgraph": "default", "modelName": "Albums", "limit": 2000,
        "selection": { "n": { "function": { "count": {} } } },
    } } }));
    assert_eq!(
        fixture.refused("admin", &aggregate),
        "query `a`: limit 2000 is over the maximum of 1000"
    );
}

#[test]
fn limits_follow_the_settings() {
    let fixture = compact_with(
        &chinook(),
        &McpSettings {
            tool_mode: ToolMode::Compact,
            default_limit: 7,
            max_limit: 9,
            ..McpSettings::default()
        },
    );
    let call = fixture
        .query(
            "admin",
            &request(
                &json!({ "a": model("Albums", &json!({ "selection": { "t": field("Title") } })) }),
            ),
        )
        .expect("decodes");
    let open_dds::query::QueryRequest::V1(v1) = &call.request;
    let open_dds::query::Query::Model(albums) = &v1.queries[0] else {
        panic!("a model query");
    };
    assert_eq!(albums.target.limit, Some(7));
    let mut over = artists_albums_tracks();
    over["queries"]["artists"]["model"]["limit"] = json!(10);
    assert_eq!(
        fixture.refused("admin", &over),
        "query `artists`: limit 10 is over the maximum of 9"
    );
}

/// The compact `query` tool of `admin` with a hand-filled required filter on
/// `Albums.ArtistId` (none exist before phase 4).
fn requiring_artist_id(fixture: &Compact) -> CompiledTool {
    let CompiledTool::CompactQuery(tables) = fixture.tool("admin", "query") else {
        panic!("a compact query tool");
    };
    let mut tables: QueryTables = (**tables).clone();
    let albums = tables
        .models
        .iter_mut()
        .find(|(name, _)| name.name.as_str() == "Albums")
        .map(|(_, model)| model)
        .expect("Albums");
    let mut limits: Limits = (*albums.limits).clone();
    let mut required = FieldSet::default();
    required.insert(albums.fields.get_index_of("ArtistId").expect("ArtistId"));
    limits.required_filters = required;
    albums.limits = Arc::new(limits);
    CompiledTool::CompactQuery(Arc::new(tables))
}

#[test]
fn a_required_filter_needs_a_top_level_conjunct_of_a_root_query() {
    let fixture = compact(&chinook());
    let tool = requiring_artist_id(&fixture);
    let comparison = |field_name: &str| {
        json!({ "comparison": {
            "operand": { "field": { "fieldName": field_name } },
            "operator": "_eq",
            "argument": { "literal": 1 },
        } })
    };
    let albums = |filter: Option<Json>| {
        let mut body = json!({ "selection": { "t": field("Title") } });
        if let Some(filter) = filter {
            body["filter"] = filter;
        }
        json!({ "request": request(&json!({ "a": model("Albums", &body) })) })
    };
    let decode = |arguments: &Json| tool.decode(arguments.to_string().as_bytes());
    for satisfied in [
        comparison("ArtistId"),
        json!({ "and": [comparison("Title"), { "and": [comparison("ArtistId")] }] }),
        json!({ "isNull": { "field": { "fieldName": "ArtistId" } } }),
    ] {
        assert!(
            decode(&albums(Some(satisfied.clone()))).is_ok(),
            "{satisfied}"
        );
    }
    for unsatisfied in [
        None,
        Some(comparison("Title")),
        Some(json!({ "or": [comparison("ArtistId")] })),
        Some(json!({ "not": comparison("ArtistId") })),
        Some(json!({ "relationship": {
            "relationship_name": "Artist",
            "predicate": comparison("ArtistId"),
        } })),
    ] {
        let error = decode(&albums(unsatisfied.clone())).expect_err("refused");
        assert_eq!(
            error.message(),
            "query `a`: model `Albums` needs a filter on `ArtistId`: compare it in `filter`, \
             outside `or` and `not`",
            "{unsatisfied:?}"
        );
    }
    // A relationship to Albums is bounded by its parent row: no required filter.
    let artists = json!({ "request": request(&json!({ "a": model("Artist", &json!({
        "selection": { "albums": { "relationship": {
            "relationshipName": "Albums", "selection": { "t": field("Title") },
        } } },
    })) })) });
    assert!(decode(&artists).is_ok());
}

#[test]
fn what_the_role_cannot_see_and_malformed_requests_are_refused() {
    let fixture = compact(&chinook());
    let refused = |role: &str, queries: Json| fixture.refused(role, &request(&queries));
    // `user_relationship` may select tracks only.
    assert_eq!(
        refused(
            "user_relationship",
            json!({ "a": model("Albums", &json!({ "selection": { "t": field("Title") } })) })
        ),
        "query `a`: this role can read no model `Albums` of subgraph `default`; \
         list_models names its models"
    );
    assert_eq!(
        refused(
            "user_relationship",
            json!({ "t": model("Tracks", &json!({ "selection": {
                "album": { "relationship": {
                    "relationshipName": "Album", "selection": { "t": field("Title") },
                } },
            } })) })
        ),
        "query `t`: `Tracks` has no relationship `Album`; it has no relationship this role can follow"
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "a": { "model": { "subgraph": "other", "modelName": "Albums", "selection": {} } } })
        ),
        "query `a`: this role can read no model `Albums` of subgraph `other`; \
         list_models names its models"
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "a": model("Albums", &json!({ "selection": { "x": field("Nope") } })) })
        ),
        "query `a`: `Albums` has no field `Nope` this role can read; describe_model lists its fields"
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "a": model("Albums", &json!({ "selection": { "x": { "relationship": {
                "relationshipName": "Nope", "selection": {},
            } } } })) })
        ),
        "query `a`: `Albums` has no relationship `Nope`; its relationships are \"Artist\", \"Tracks\""
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "a": model("Albums", &json!({ "selection": {} })) })
        ),
        "query `a`: the selection on `Albums` is empty; name at least one field"
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "a": model("Albums", &json!({ "selection": { "x": { "relationship": {
                "relationshipName": "Artist",
            } } } })) })
        ),
        "query `a`: relationship `Artist` of `Albums` needs a `selection`"
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "a": model("Albums", &json!({ "selection": { "x": {
                "field": { "fieldName": "Title", "selection": { "y": field("Title") } },
            } } })) })
        ),
        "query `a`: field `Title` of `Albums` takes no `selection`"
    );
    assert_eq!(
        refused(
            "admin",
            json!({ "c": { "command": { "subgraph": "default", "commandName": "get_x" } } })
        ),
        "query `c`: a command is not a query here; call it with call_command"
    );
    assert_eq!(
        refused("admin", json!({})),
        "`request.queries` is empty; give at least one query"
    );

    // Arguments: only `request`, which must be a QueryRequest.
    let error = |arguments: Json| match fixture.call("admin", "query", &arguments) {
        Ok(decoded) => panic!("{arguments} decodes: {decoded:?}"),
        Err(error) => error.message().to_owned(),
    };
    assert!(error(json!({})).starts_with("argument `request` is required"));
    assert!(
        error(json!({ "request": request(&json!({})), "limit": 1 }))
            .starts_with("unknown argument `limit`; the arguments are \"request\"")
    );
    assert!(error(json!({ "request": { "version": "v9", "queries": {} } })).contains("v9"));
}

// ---------------------------------------------------------------------------
// The invariant: a minimal query of every model of every role plans

#[test]
fn a_minimal_query_of_every_model_of_every_role_plans() {
    for (name, metadata, at_least) in [
        ("chinook", chinook(), 10),
        ("relationships", relationships(), 20),
        ("model arguments", model_arguments(), 1),
    ] {
        let fixture = compact(&metadata);
        let mut checked = 0;
        for role in &fixture.built.metadata.roles {
            let CompiledTool::CompactQuery(tables) = fixture.tool(role.0.as_str(), "query") else {
                panic!("a compact query tool");
            };
            for (model_name, model) in &tables.models {
                let Some(first) = model.fields.first() else {
                    continue;
                };
                let mut body = json!({ "selection": { "f": field(first.as_str()) } });
                // The model's required arguments, as the per-model tool lists them.
                let per_model = fixture
                    .built
                    .catalog
                    .role(role)
                    .tools
                    .get(format!("query_{}", snake_case(model_name.name.as_str())).as_str());
                if let Some(CompiledTool::Query(tool)) = per_model {
                    let arguments: serde_json::Map<String, Json> = tool
                        .args
                        .0
                        .iter()
                        .filter(|arg| arg.required())
                        .map(|arg| {
                            (
                                arg.name.to_string(),
                                json!({ "literal": value_of(&arg.value_type) }),
                            )
                        })
                        .collect();
                    body["arguments"] = Json::Object(arguments);
                }
                let mut query = json!({
                    "subgraph": model_name.subgraph.to_string(),
                    "modelName": model_name.name.as_str(),
                });
                for (key, value) in body.as_object().unwrap() {
                    query[key] = value.clone();
                }
                let request = request(&json!({ "q": { "model": query } }));
                let call = fixture
                    .query(role.0.as_str(), &request)
                    .unwrap_or_else(|error| {
                        panic!(
                            "{name}, role {role}, {model_name}: {request} does not decode: {error}"
                        )
                    });
                fixture
                    .plan(role.0.as_str(), &call.request)
                    .unwrap_or_else(|error| {
                        panic!(
                            "{name}, role {role}, {model_name}: {request} does not plan: {error}"
                        )
                    });
                checked += 1;
            }
        }
        assert!(checked >= at_least, "{name}: only {checked} models");
    }
}

// ---------------------------------------------------------------------------
// list_models and describe_model

fn text(result: &[u8]) -> String {
    let result: Json = serde_json::from_slice(result).expect("a JSON result");
    assert_eq!(result["resultType"], "complete");
    result["content"][0]["text"]
        .as_str()
        .expect("one text block")
        .to_owned()
}

#[test]
fn describe_model_returns_each_card_and_list_models_names_them() {
    let fixture = compact(&chinook());
    for role in &fixture.built.metadata.roles {
        let role = role.0.as_str();
        let Ok(Decoded::Prebuilt(list)) = fixture.call(role, "list_models", &json!({})) else {
            panic!("list_models is prebuilt");
        };
        let list = text(&list);
        let resources = &fixture.compact.role(&Role::new(role)).resources;
        let mut cards = 0;
        for (uri, read) in resources {
            let Some(name) = uri.strip_prefix("mokeql://model/") else {
                continue;
            };
            assert!(list.contains(&format!("- `{name}`")), "{role}: {list}");
            let Ok(Decoded::Prebuilt(card)) =
                fixture.call(role, "describe_model", &json!({ "model": name }))
            else {
                panic!("describe_model is prebuilt");
            };
            let read: Json = serde_json::from_slice(&read.body).expect("a resource");
            assert_eq!(
                text(&card),
                read["contents"][0]["text"].as_str().expect("the card"),
                "{role} {name}"
            );
            cards += 1;
        }
        assert!(cards > 0, "{role} describes no model");
        assert!(
            list.contains("All of them are in subgraph `default`."),
            "{list}"
        );
    }

    let error = |role: &str, tool: &str, arguments: Json| {
        fixture
            .call(role, tool, &arguments)
            .expect_err("refused")
            .message()
            .to_owned()
    };
    assert!(
        error(
            "user_relationship",
            "describe_model",
            json!({ "model": "Albums" })
        )
        .starts_with("unknown model `Albums`; the models are \"Tracks\""),
    );
    assert!(
        error("admin", "describe_model", json!({})).starts_with("argument `model` is required")
    );
    assert!(
        error("admin", "list_models", json!({ "model": "Albums" }))
            .starts_with("unknown argument `model`; this tool takes no arguments")
    );

    // Past the threshold the names are not listed in the error either.
    let large = compact_with(
        &chinook(),
        &McpSettings {
            tool_mode: ToolMode::Compact,
            compact_threshold: 1,
            ..McpSettings::default()
        },
    );
    let message = large
        .call("admin", "describe_model", &json!({ "model": "Nope" }))
        .expect_err("refused")
        .message()
        .to_owned();
    assert!(
        message
            .starts_with("unknown model `Nope`; list_models names the models this role can read"),
        "{message}"
    );
}

// ---------------------------------------------------------------------------
// call_command

#[test]
fn call_command_decodes_as_the_function_tool_in_any_member_order() {
    let fixture = compact(&functions());
    let per_model = |name: &str, arguments: &Json| {
        let decoded = fixture
            .built
            .tool("admin", name)
            .decode(arguments.to_string().as_bytes())
            .expect("the function tool decodes")
            .into_call();
        (decoded.request, format!("{:?}", decoded.shape))
    };
    let compact = |text: &str| {
        let decoded = fixture
            .tool("admin", "call_command")
            .decode(text.as_bytes())
            .unwrap_or_else(|error| panic!("{text}: {error}"))
            .into_call();
        (decoded.request, format!("{:?}", decoded.shape))
    };
    let expected = per_model(
        "get_actor_by_id",
        &json!({ "actor_id": 3, "fields": ["movie_id"] }),
    );
    for text in [
        r#"{"command":"get_actor_by_id","arguments":{"actor_id":3},"fields":["movie_id"]}"#,
        r#"{"arguments":{"actor_id":3},"fields":["movie_id"],"command":"get_actor_by_id"}"#,
        r#"{"fields":["movie_id"],"command":"get_actor_by_id","arguments":{"actor_id":3}}"#,
    ] {
        assert_eq!(compact(text), expected, "{text}");
    }
    assert_eq!(
        compact(r#"{"command":"get_latest_actor_id"}"#),
        per_model("get_latest_actor_id", &json!({}))
    );

    let error = |text: &str| match fixture
        .tool("admin", "call_command")
        .decode(text.as_bytes())
    {
        Ok(decoded) => panic!("{text} decodes: {decoded:?}"),
        Err(error) => error.message().to_owned(),
    };
    assert!(error("{}").starts_with("argument `command` is required"));
    let procedure = error(r#"{"command":"noop_procedure"}"#);
    assert!(
        procedure.starts_with("unknown command `noop_procedure`; the commands are \"")
            && procedure.contains("\"get_actor_by_id\"")
            && !procedure.contains("\"noop_procedure\""),
        "procedures are never callable: {procedure}"
    );
    assert!(
        error(r#"{"arguments":{"movie_id":1},"command":"get_actor_by_id"}"#)
            .starts_with("unknown argument `movie_id`; the arguments are \"actor_id\"")
    );
    assert!(
        error(r#"{"command":"get_actor_by_id"}"#).starts_with("argument `actor_id` is required")
    );
    for text in [
        r#"{"command":"get_latest_actor_id","fields":["x"]}"#,
        r#"{"fields":["x"],"command":"get_latest_actor_id"}"#,
    ] {
        assert!(
            error(text).starts_with(
                "command `get_latest_actor_id` takes no `fields`: it returns no object"
            ),
            "{text}"
        );
    }
    assert!(
        error(r#"{"command":"get_actor_by_id","command":"get_actor_by_id"}"#)
            .starts_with("argument `command` is given twice")
    );
    assert!(error(r#"{"name":1}"#).starts_with("unknown argument `name`"));

    // `user` may call two functions only.
    let user = fixture.tool("user", "call_command");
    assert!(
        user.decode(br#"{"command":"get_latest_actor_id"}"#)
            .expect_err("not callable")
            .message()
            .starts_with("unknown command `get_latest_actor_id`")
    );
}
