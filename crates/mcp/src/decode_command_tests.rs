//! The function tools' decoder at its seam (ADR 0016, internal seam 2):
//! argument bytes in, a `Query::Command` out, compared with a hand-written
//! one; its errors; the reuse `call_command` will make of it; the invariant
//! test for command tools (a minimal call of every function tool of every
//! role decodes and plans, as a query); and the check that no catalog of any
//! fixture lists a procedure. All offline: planning does no I/O.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use open_dds::arguments::ArgumentName;
use open_dds::commands::{CommandName, DataConnectorCommand};
use open_dds::identifier::SubgraphName;
use open_dds::query::{CommandSelection, CommandTarget, Query, QueryRequest, Value};
use plan_types::{CommandReturnKind, ProcessResponseAs};
use rowset_writer::{Cardinality, FieldSource, RootShape};
use serde::de::DeserializeSeed;
use serde_json::{Value as Json, json};

use super::super::tests::{
    Built, build, chinook, compose, fields, ident, model_arguments, relationships, repo, session,
    value_of,
};
use super::{CommandArguments, CommandCall};
use crate::decode::{DecodedCall, FieldsSeed, QUERY_ALIAS};
use crate::names::snake_case;
use crate::tools::{CommandTool, CompiledTool};

// ---------------------------------------------------------------------------
// Fixtures

/// The engine's command tests: the custom connector (whose link has
/// `responseHeaders`), functions with no argument, with arguments, returning
/// a scalar, an object, a list of scalars and an object behind the response
/// headers, and a procedure. Roles `admin`, `user`, `user_1` and `user_2`.
pub(in crate::decode) fn functions() -> Json {
    let tests = repo().join("crates/engine/tests/execute");
    compose(&[
        tests.join("common_metadata/custom_connector_v02_schema.json"),
        tests.join("common_metadata/command_metadata.json"),
        tests.join("commands/functions/metadata.json"),
        tests.join("commands/functions/scalar_array_output_type/metadata.json"),
        tests.join("commands/functions/forward_headers/metadata.json"),
        tests.join("commands/procedures/scalar_output_type/metadata.json"),
    ])
}

/// Every procedure fixture of the engine's command tests, with the common
/// metadata its GraphQL test composes it with.
fn procedure_fixtures() -> Vec<(String, Json)> {
    let tests = repo().join("crates/engine/tests/execute");
    let mut files = Vec::new();
    metadata_files(&tests.join("commands/procedures"), &mut files);
    files.sort();
    files
        .into_iter()
        .map(|file| {
            let name = file
                .strip_prefix(&tests)
                .expect("under the tests")
                .display()
                .to_string();
            let metadata = compose(&[
                tests.join("common_metadata/custom_connector_v02_schema.json"),
                tests.join("common_metadata/command_metadata.json"),
                file,
            ]);
            (name, metadata)
        })
        .collect()
}

fn metadata_files(directory: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("read a fixture directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            metadata_files(&path, out);
        } else if path.file_name().is_some_and(|name| name == "metadata.json") {
            out.push(path);
        }
    }
}

fn command_tool<'b>(built: &'b Built, role: &str, name: &str) -> &'b CommandTool {
    match built.tool(role, name) {
        CompiledTool::Command(tool) => tool,
        _ => panic!("{name} is not a function tool"),
    }
}

fn decode(built: &Built, role: &str, name: &str, arguments: &Json) -> DecodedCall {
    built
        .tool(role, name)
        .decode(arguments.to_string().as_bytes())
        .unwrap_or_else(|error| panic!("{name} {arguments} does not decode: {error}"))
        .into_call()
}

/// The refusal of `arguments`, given as text so a name can be given twice.
fn error(built: &Built, role: &str, name: &str, arguments: &str) -> String {
    match built.tool(role, name).decode(arguments.as_bytes()) {
        Ok(call) => panic!("{name} {arguments} decodes: {call:?}"),
        Err(error) => error.message().to_owned(),
    }
}

/// The request a function call should decode to.
fn command_request(
    command: &str,
    arguments: &[(&str, Json)],
    selection: Option<&[&str]>,
) -> QueryRequest {
    let query = Query::Command(CommandSelection {
        target: CommandTarget {
            subgraph: SubgraphName::new_without_validation("default"),
            command_name: CommandName::new(ident(command)),
            arguments: arguments
                .iter()
                .map(|(name, value)| {
                    (
                        ArgumentName::new(ident(name)),
                        Value::Literal(value.clone()),
                    )
                })
                .collect(),
        },
        selection: selection.map(fields),
    });
    QueryRequest::V1(open_dds::query::QueryRequestV1 {
        queries: IndexMap::from_iter([(open_dds::query::Alias::new(ident(QUERY_ALIAS)), query)]),
    })
}

/// A command shape's keys (each read from the column of its name), its
/// cardinality, its nullability and whether it reads through response headers.
fn command_shape(shape: &RootShape) -> (Vec<&str>, Cardinality, bool, bool) {
    let RootShape::Command {
        command,
        response_config,
    } = shape
    else {
        panic!("a command shape: {shape:?}");
    };
    let keys = command
        .shape
        .fields()
        .map(|(key, source)| {
            let FieldSource::Column(column) = source else {
                panic!("a field is read from a column");
            };
            assert_eq!(column.as_str(), key, "a field is read from its alias");
            key
        })
        .collect();
    (
        keys,
        command.cardinality,
        command.nullable,
        response_config.is_some(),
    )
}

fn return_kind(call: &DecodedCall) -> CommandReturnKind {
    let ProcessResponseAs::CommandResponse { return_kind, .. } = &call.process_response_as else {
        panic!("a command response: {:?}", call.process_response_as);
    };
    *return_kind
}

// ---------------------------------------------------------------------------
// Decode tests

#[test]
fn a_function_with_no_arguments_returns_its_scalar_as_it_is() {
    let built = build(&functions());
    let call = decode(&built, "admin", "get_latest_actor_id", &json!({}));
    assert_eq!(
        call.request,
        command_request("get_latest_actor_id", &[], None)
    );
    assert_eq!(
        command_shape(&call.shape),
        (vec![], Cardinality::One, true, true)
    );
    assert!(Arc::ptr_eq(
        &call.shape,
        &command_tool(&built, "admin", "get_latest_actor_id").default_shape
    ));
    assert_eq!(return_kind(&call), CommandReturnKind::Object);
}

#[test]
fn an_object_result_takes_every_visible_field_or_the_chosen_ones() {
    let built = build(&functions());
    let all = decode(&built, "admin", "get_actor_by_id", &json!({"actor_id": 1}));
    assert_eq!(
        all.request,
        command_request(
            "get_actor_by_id",
            &[("actor_id", json!(1))],
            Some(&["actor_id", "name", "movie_id"])
        )
    );
    assert_eq!(
        command_shape(&all.shape),
        (
            vec!["actor_id", "name", "movie_id"],
            Cardinality::One,
            true,
            true
        )
    );
    assert!(Arc::ptr_eq(
        &all.shape,
        &command_tool(&built, "admin", "get_actor_by_id").default_shape
    ));

    // `fields` keeps the call's order and drops repeats; arguments may come after it.
    let chosen = decode(
        &built,
        "user",
        "get_actor_by_id",
        &json!({"fields": ["name", "actor_id", "name"], "actor_id": 2}),
    );
    assert_eq!(
        chosen.request,
        command_request(
            "get_actor_by_id",
            &[("actor_id", json!(2))],
            Some(&["name", "actor_id"])
        )
    );
    assert_eq!(command_shape(&chosen.shape).0, ["name", "actor_id"]);
}

#[test]
fn a_list_result_is_many_and_response_headers_are_read_through() {
    let built = build(&functions());
    let names = decode(
        &built,
        "admin",
        "get_actor_names_by_movie_id",
        &json!({"movie_id": 1}),
    );
    assert_eq!(
        names.request,
        command_request(
            "get_actor_names_by_movie_id",
            &[("movie_id", json!(1))],
            None
        )
    );
    assert_eq!(
        command_shape(&names.shape),
        (vec![], Cardinality::Many, true, true)
    );
    assert_eq!(return_kind(&names), CommandReturnKind::Array);

    // The connector answers `get_session_details` as `{"headers", "response"}`:
    // the writer reads the value from `response`, as `/graphql` does.
    let session_info = decode(
        &built,
        "admin",
        "get_session_info",
        &json!({"userId": 123, "fields": ["token"]}),
    );
    assert_eq!(
        session_info.request,
        command_request(
            "get_session_info",
            &[("userId", json!(123))],
            Some(&["token"])
        )
    );
    let RootShape::Command {
        response_config: Some(config),
        ..
    } = &*session_info.shape
    else {
        panic!("a command shape with response headers");
    };
    assert_eq!(
        (config.headers_field.as_str(), config.result_field.as_str()),
        ("headers", "response")
    );
}

#[test]
fn errors_name_the_allowed_values() {
    let built = build(&functions());
    for (tool, arguments, expected) in [
        ("get_actor_by_id", r"{}", "argument `actor_id` is required"),
        (
            "get_actor_by_id",
            r#"{"actor_id": "1"}"#,
            "argument `actor_id` takes an integer, not a string",
        ),
        (
            "get_actor_by_id",
            r#"{"actor_id": null}"#,
            "argument `actor_id` takes an integer, not null",
        ),
        (
            "get_actor_by_id",
            r#"{"id": 1}"#,
            r#"unknown argument `id`; the arguments are "actor_id", "fields""#,
        ),
        (
            "get_actor_by_id",
            r#"{"actor_id": 1, "fields": ["title"]}"#,
            r#"unknown field `title`; the fields are "actor_id", "name", "movie_id""#,
        ),
        (
            "get_actor_by_id",
            r#"{"actor_id": 1, "actor_id": 2}"#,
            "argument `actor_id` is given twice",
        ),
        (
            "get_actor_by_id",
            r#"{"actor_id": 1, "fields": []}"#,
            "argument `fields` must name at least one field",
        ),
        (
            "get_actor_by_id",
            r#"{"actor_id": 1, "fields": [], "fields": []}"#,
            "argument `fields` is given twice",
        ),
        (
            "get_latest_actor_id",
            r#"{"fields": ["name"]}"#,
            "unknown argument `fields`; this tool takes no arguments",
        ),
        (
            "get_actor_names_by_movie_id",
            r#"{"movie_id": 1, "fields": []}"#,
            r#"unknown argument `fields`; the arguments are "movie_id""#,
        ),
        (
            "get_actor_names_by_movie_id",
            r"[1]",
            "invalid type: sequence, expected an object of arguments",
        ),
    ] {
        let message = error(&built, "admin", tool, arguments);
        assert!(
            message.starts_with(expected),
            "{tool} {arguments}: {message}"
        );
    }
}

/// `call_command` (compact mode, #102) takes `command`, `arguments` and
/// `fields` apart: the same readers and the same `call` give the same request
/// and shape as the per-model tool.
#[test]
fn call_command_reuses_the_decoder_unchanged() {
    let built = build(&functions());
    let tool = command_tool(&built, "admin", "get_actor_by_id");
    let arguments = CommandArguments(tool)
        .deserialize(&mut serde_json::Deserializer::from_str(
            r#"{"actor_id": 3}"#,
        ))
        .expect("the arguments decode");
    let fields = FieldsSeed(tool.output_fields.as_ref().expect("an object result"))
        .deserialize(&mut serde_json::Deserializer::from_str(r#"["movie_id"]"#))
        .expect("the fields decode");
    let compact = tool
        .call(CommandCall {
            arguments,
            fields: Some(fields),
        })
        .expect("the call builds");
    let per_model = decode(
        &built,
        "admin",
        "get_actor_by_id",
        &json!({"actor_id": 3, "fields": ["movie_id"]}),
    );
    assert_eq!(compact.request, per_model.request);
    assert_eq!(
        command_shape(&compact.shape),
        command_shape(&per_model.shape)
    );

    // `fields` is not one of `arguments`, and a missing argument is still refused.
    let refused = CommandArguments(tool)
        .deserialize(&mut serde_json::Deserializer::from_str(
            r#"{"fields": ["name"]}"#,
        ))
        .expect_err("fields is not an argument")
        .to_string();
    assert!(
        refused.starts_with("unknown argument `fields`; the arguments are \"actor_id\""),
        "{refused}"
    );
    let missing = tool
        .call(CommandCall {
            arguments: IndexMap::new(),
            fields: None,
        })
        .expect_err("actor_id is required");
    assert_eq!(missing.message(), "argument `actor_id` is required");
}

// ---------------------------------------------------------------------------
// The invariant, for command tools: every function tool of every role plans

/// A function tool's smallest call: its required arguments and nothing else.
fn minimal_call(tool: &CommandTool) -> Json {
    Json::Object(
        tool.args
            .0
            .iter()
            .filter(|arg| arg.required())
            .map(|arg| (arg.name.to_string(), value_of(&arg.value_type)))
            .collect(),
    )
}

#[test]
fn a_minimal_call_of_every_function_tool_of_every_role_plans_as_a_query() {
    for (fixture, metadata, at_least) in [
        ("functions", functions(), 8),
        ("relationships", relationships(), 5),
        ("chinook", chinook(), 0),
        ("model arguments", model_arguments(), 0),
    ] {
        let built = build(&metadata);
        let mut checked = 0;
        for role in &built.metadata.roles {
            for (name, tool) in &built.catalog.role(role).tools {
                let CompiledTool::Command(command) = tool else {
                    continue;
                };
                let arguments = minimal_call(command);
                let call = tool
                    .decode(arguments.to_string().as_bytes())
                    .unwrap_or_else(|error| {
                        panic!(
                            "{fixture}, role {role}, {name}: {arguments} does not decode: {error}"
                        )
                    })
                    .into_call();
                let plan = plan::plan_query_request(
                    &call.request,
                    &built.metadata,
                    &session(role),
                    &reqwest::header::HeaderMap::new(),
                )
                .unwrap_or_else(|error| {
                    panic!("{fixture}, role {role}, {name}: {arguments} does not plan: {error}")
                });
                assert!(
                    matches!(plan, plan::ExecutionPlan::Queries(_)),
                    "{fixture}, role {role}, {name}: a function planned as a mutation"
                );
                checked += 1;
            }
        }
        assert!(checked >= at_least, "{fixture}: only {checked} tools");
    }
}

// ---------------------------------------------------------------------------
// No catalog of any fixture lists a procedure

#[test]
fn no_catalog_of_any_fixture_lists_a_procedure() {
    let mut fixtures = vec![
        ("functions".to_owned(), functions()),
        ("relationships".to_owned(), relationships()),
        ("chinook".to_owned(), chinook()),
        ("model arguments".to_owned(), model_arguments()),
    ];
    let procedure_fixtures = procedure_fixtures();
    assert!(
        procedure_fixtures.len() >= 10,
        "{} procedure fixtures",
        procedure_fixtures.len()
    );
    fixtures.extend(procedure_fixtures);

    // Roles that may execute a procedure: what the check would catch.
    let mut executable = 0;
    for (fixture, metadata) in &fixtures {
        let built = build(metadata);
        let is_procedure =
            |command: &metadata_resolve::CommandWithPermissions| {
                command.command.source.as_deref().is_some_and(|source| {
                    matches!(source.source, DataConnectorCommand::Procedure(_))
                })
            };
        let procedures: Vec<String> = built
            .metadata
            .commands
            .values()
            .filter(|command| is_procedure(command))
            .map(|command| snake_case(command.command.name.name.as_str()))
            .collect();
        for role in &built.metadata.roles {
            executable += built
                .metadata
                .commands
                .values()
                .filter(|command| {
                    is_procedure(command)
                        && command
                            .permissions
                            .by_role
                            .get(role)
                            .is_some_and(|permission| permission.allow_execution)
                })
                .count();
            let catalog = built.catalog.role(role);
            for (name, tool) in &catalog.tools {
                assert!(
                    !procedures.contains(&name.to_string()),
                    "{fixture}, role {role}: lists the procedure {name}"
                );
                if let CompiledTool::Command(command) = tool {
                    let command = &built.metadata.commands[&command.target];
                    assert!(
                        !is_procedure(command),
                        "{fixture}, role {role}: {name} calls a procedure"
                    );
                }
            }
            let listed: Json = serde_json::from_slice(&catalog.tools_list.body)
                .expect("the tools/list body is JSON");
            for entry in listed["tools"].as_array().expect("a tools array") {
                let name = entry["name"].as_str().expect("a tool name");
                assert!(
                    !procedures.iter().any(|procedure| procedure == name),
                    "{fixture}, role {role}: tools/list names the procedure {name}"
                );
            }
        }
    }
    assert!(
        executable >= 10,
        "only {executable} roles may execute a procedure"
    );
}
