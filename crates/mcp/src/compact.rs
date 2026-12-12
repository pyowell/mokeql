//! Compact mode (spec 10, "Tools generated from metadata"; ADR 0016, the
//! compact rows of "How each tool maps to `QueryRequest`"): progressive
//! discovery through four fixed tools instead of per-model tools, the default
//! past `compact_threshold` models.
//!
//! - `list_models`: the role's models, one line each, and the functions
//!   `call_command` takes, with their arguments. One prebuilt `CallToolResult`
//!   per role.
//! - `describe_model`: one model's card, the same text as
//!   `mokeql://model/{name}` (`cards.rs`), prebuilt per model.
//! - `query`: an OpenDD `QueryRequest`, decoded with upstream's derive and
//!   checked by one guardrail walk (`decode_compact.rs`) against
//!   [`QueryTables`].
//! - `call_command`: a function of the role, through the per-model command
//!   tool's own decoder; listed only when the role may call one.
//!
//! The `tools/list` entries do not grow with the graph: past
//! `compact_threshold` names, `describe_model`'s `model` and
//! `call_command`'s `command` are plain strings, and `list_models` names
//! them. Below it (compact mode forced on a small graph), they are enums,
//! as ADR 0016's table has them.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use bytes::Bytes;
use indexmap::{IndexMap, IndexSet};
use metadata_resolve::Qualified;
use open_dds::models::ModelName;
use open_dds::relationships::RelationshipName;
use open_dds::types::FieldName;
use serde_json::json;

use crate::cards::{first_line, type_name};
use crate::catalog::Warning;
use crate::schema::ANNOTATIONS;
use crate::tools::{CommandTool, CompiledTool, Ctx, Limits, RoleTools, command_tool};
use crate::visibility::{RoleView, is_array};

pub(crate) const LIST_MODELS: &str = "list_models";
pub(crate) const DESCRIBE_MODEL: &str = "describe_model";
pub(crate) const QUERY: &str = "query";
pub(crate) const CALL_COMMAND: &str = "call_command";

/// `describe_model`: each model's card as a `CallToolResult`.
#[derive(Debug)]
pub(crate) struct DescribeModel {
    /// By OpenDD model name, in the role's order.
    pub cards: IndexMap<Box<str>, Bytes>,
    /// Whether the schema lists the names as an enum: then an error lists
    /// them too, and otherwise points to `list_models`.
    pub enumerated: bool,
}

/// `call_command`: the functions the role may call.
#[derive(Debug)]
pub(crate) struct CallCommand {
    /// By OpenDD command name, in metadata order.
    pub commands: IndexMap<Box<str>, Arc<CommandTool>>,
    /// Whether the schema lists the names as an enum.
    pub enumerated: bool,
}

/// What compact `query`'s guardrail walk reads: every model the role sees.
#[derive(Debug, Clone)]
pub(crate) struct QueryTables {
    pub check_exposure: bool,
    pub models: HashMap<Qualified<ModelName>, CompactModel>,
}

/// One model the role sees, as compact `query` checks it.
#[derive(Debug, Clone)]
pub(crate) struct CompactModel {
    pub name: ModelName,
    /// The role-visible scalar fields, in declared order: a field's index is
    /// its position, as in the per-model tools' `FieldTable`, so required
    /// filters name the same index on both paths.
    pub fields: IndexSet<FieldName>,
    /// Relationships to models the role sees.
    pub relationships: IndexMap<RelationshipName, CompactRelationship>,
    pub limits: Arc<Limits>,
}

#[derive(Debug, Clone)]
pub(crate) struct CompactRelationship {
    pub target: Qualified<ModelName>,
    /// An array relationship (many rows) or an object relationship (one).
    pub array: bool,
}

/// Compiles the compact tools of a role's view and writes the `tools`
/// array of its `tools/list` result. `describe` holds the role's cards as
/// `describe_model` results (`cards.rs`).
pub(crate) fn compile(
    ctx: &mut Ctx<'_>,
    view: &RoleView<'_>,
    describe: IndexMap<Box<str>, Bytes>,
) -> RoleTools {
    let threshold = ctx.settings.compact_threshold;
    let enumerate = |count: usize| count <= threshold;
    let mut out = RoleTools {
        tools: IndexMap::new(),
        list: Vec::with_capacity(4096),
    };

    out.push(
        LIST_MODELS,
        CompiledTool::ListModels(text_result(&list_models(ctx, view))),
        &entry(
            LIST_MODELS,
            "List models",
            "The models this role can read, one line each, and the functions call_command \
             takes, with their arguments. Start here, then describe_model.",
            &json!({}),
            &[],
        ),
    );

    let enumerated = enumerate(describe.len());
    let mut model = json!({ "type": "string", "description": "A model name from list_models." });
    if enumerated {
        model["enum"] = json!(describe.keys().collect::<Vec<_>>());
    }
    out.push(
        DESCRIBE_MODEL,
        CompiledTool::DescribeModel(Arc::new(DescribeModel {
            cards: describe,
            enumerated,
        })),
        &entry(
            DESCRIBE_MODEL,
            "Describe a model",
            "One model's card: its subgraph, fields with types and descriptions, the \
             operators each field takes in a filter, sortable fields, relationships, \
             unique identifiers and row limits. Read it before writing a query.",
            &json!({ "model": model }),
            &["model"],
        ),
    );

    out.push(
        QUERY,
        CompiledTool::CompactQuery(Arc::new(query_tables(view, !ctx.settings.excluded_models.is_empty()))),
        &entry(
            QUERY,
            "Query",
            &query_description(ctx,view),
            &json!({ "request": {
                "type": "object",
                "description": "An OpenDD QueryRequest: {\"version\": \"v1\", \"queries\": {<alias>: <query>}}.",
                "properties": {
                    "version": { "const": "v1" },
                    "queries": { "type": "object" },
                },
                "required": ["version", "queries"],
            } }),
            &["request"],
        ),
    );

    let mut commands = IndexMap::with_capacity(view.functions.len());
    for function in &view.functions {
        let name = function.command.command.name.name.as_str();
        if commands.contains_key(name) {
            ctx.warnings.insert(Warning::ToolNameClash {
                role: ctx.role.clone(),
                tool: format!("{CALL_COMMAND} {name}"),
            });
            continue;
        }
        commands.insert(name.into(), Arc::new(command_tool(ctx, function)));
    }
    if !commands.is_empty() {
        let enumerated = enumerate(commands.len());
        let mut command =
            json!({ "type": "string", "description": "A function name from list_models." });
        if enumerated {
            command["enum"] = json!(commands.keys().collect::<Vec<_>>());
        }
        let properties = json!({
            "command": command,
            "arguments": {
                "type": "object",
                "description": "The function's arguments by name, as list_models gives them.",
            },
            "fields": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Fields of an object result to return; default all.",
            },
        });
        out.push(
            CALL_COMMAND,
            CompiledTool::CallCommand(Arc::new(CallCommand {
                commands,
                enumerated,
            })),
            &entry(
                CALL_COMMAND,
                "Call a command",
                "Calls a function this role may call (list_models names them, with their \
                 arguments) and returns {\"result\": ...}.",
                &properties,
                &["command"],
            ),
        );
    }
    out.list.push(b']');
    out
}

/// One `tools/list` entry: name, title, description, an input schema of
/// these properties with no other members, and the annotations.
fn entry(
    name: &str,
    title: &str,
    description: &str,
    properties: &serde_json::Value,
    required: &[&str],
) -> Vec<u8> {
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    let mut out = serde_json::to_vec(&json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": schema,
    }))
    .expect("a JSON value serializes");
    // `,"annotations":{…}` before the closing brace, as every tool has them.
    out.pop();
    out.extend_from_slice(br#","annotations":"#);
    out.extend_from_slice(ANNOTATIONS);
    out.push(b'}');
    out
}

/// `query`'s description: what a `QueryRequest` looks like, with an example,
/// and the row limits.
fn query_description(ctx: &Ctx<'_>, view: &RoleView<'_>) -> String {
    let limits = if view
        .models
        .iter()
        .any(|m| m.context.as_ref().is_some_and(|c| c.guarded))
    {
        "Each alias must satisfy the model's required root filters. See describe_model for row and group limits, including array targets. An ungrouped aggregate uses all matching rows unless limited.".to_owned()
    } else {
        format!(
            "Rows per model or array relationship: {} unless `limit` says otherwise, at most {}.",
            ctx.settings.default_limit, ctx.settings.max_limit
        )
    };
    format!(
        "Reads models with an OpenDD QueryRequest and returns {{\"<alias>\": {{\"rows\" | \
         \"aggregates\" | \"groups\": ...}}}}. Each query names its model by subgraph and \
         name, with the fields, filter operators and relationships describe_model gives; \
         relationships nest to any depth. {limits} Commands go through call_command. Example: \
         {{\"version\":\"v1\",\"queries\":{{\"albums\":{{\"model\":{{\"subgraph\":\"app\",\
         \"modelName\":\"Albums\",\"filter\":{{\"comparison\":{{\"operand\":{{\"field\":\
         {{\"fieldName\":\"ArtistId\"}}}},\"operator\":\"_eq\",\"argument\":{{\"literal\":1}}}}}},\
         \"orderBy\":[{{\"operand\":{{\"field\":{{\"fieldName\":\"AlbumId\"}}}},\"direction\":\
         \"Asc\"}}],\"limit\":10,\"selection\":{{\"Title\":{{\"field\":{{\"fieldName\":\
         \"Title\"}}}},\"Artist\":{{\"relationship\":{{\"relationshipName\":\"Artist\",\
         \"selection\":{{\"Name\":{{\"field\":{{\"fieldName\":\"Name\"}}}}}}}}}}}}}}}}}}}}. \
         A query may also be {{\"modelAggregate\": ...}} or {{\"modelGroups\": ...}}.",
    )
}

/// The tables of every model the role sees.
fn query_tables(view: &RoleView<'_>, check_exposure: bool) -> QueryTables {
    QueryTables {
        check_exposure,
        models: view
            .models
            .iter()
            .map(|model| {
                let name = model.model.model.name.clone();
                let compact = CompactModel {
                    name: name.name.clone(),
                    fields: model
                        .fields
                        .iter()
                        .map(|field| field.name.clone())
                        .collect(),
                    relationships: model
                        .relationships
                        .iter()
                        .map(|relationship| {
                            (
                                relationship.name.clone(),
                                CompactRelationship {
                                    target: view.models[relationship.target_model]
                                        .model
                                        .model
                                        .name
                                        .clone(),
                                    array: is_array(relationship),
                                },
                            )
                        })
                        .collect(),
                    limits: model.limits.clone(),
                };
                (name, compact)
            })
            .collect(),
    }
}

/// `list_models`' text: the models, one line each, then the functions with
/// their arguments and results.
fn list_models(ctx: &mut Ctx<'_>, view: &RoleView<'_>) -> String {
    let mut summary = |text: &str, base: Option<&str>| {
        let line = ctx.describe(LIST_MODELS, "summary", first_line(text));
        crate::cards::markdown_summary(&line, base).into_owned()
    };
    let mut out = String::with_capacity(64 * view.models.len() + 512);
    out.push_str(
        "# Models\n\nThe models this role can read. describe_model gives a model's fields, \
         filter operators, sortable fields and relationships; query reads them by subgraph \
         and name.\n",
    );
    let one_subgraph = view
        .models
        .first()
        .map(|first| &first.model.model.name.subgraph)
        .filter(|subgraph| {
            view.models
                .iter()
                .all(|model| &model.model.model.name.subgraph == *subgraph)
        });
    if let Some(subgraph) = one_subgraph {
        let _ = writeln!(out, "\nAll of them are in subgraph `{subgraph}`.");
    }
    out.push('\n');
    if view.models.is_empty() {
        out.push_str("This role can read no models.\n");
    }
    for model in &view.models {
        let name = &model.model.model.name;
        let _ = write!(out, "- `{}`", name.name);
        if one_subgraph.is_none() {
            let _ = write!(out, " (subgraph `{}`)", name.subgraph);
        }
        if let Some(description) = crate::visibility::description(
            model.model.description.as_deref(),
            model.context.as_ref().map(|c| c.summary.as_str()),
        ) {
            let _ = write!(
                out,
                ": {}",
                summary(&description, model.model.description.as_deref())
            );
        }
        out.push('\n');
    }
    if !view.functions.is_empty() {
        out.push_str(
            "\n# Functions\n\nCalled with call_command: `arguments` by name, and `fields` to \
             pick fields of an object result.\n\n",
        );
        for function in &view.functions {
            let command = &function.command.command;
            let _ = write!(out, "- `{}`(", command.name.name);
            for (i, argument) in function.arguments.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(
                    out,
                    "`{}`: {}",
                    argument.name,
                    type_name(argument.argument_type)
                );
            }
            let _ = write!(out, ") returns {}", type_name(&command.output_type));
            if let Some(context) = &function.context {
                for (name, help) in &context.arguments {
                    let _ = write!(out, "; `{name}`: {}", crate::cards::escape(help));
                }
            }
            if let Some(fields) = &function.output_fields {
                out.push_str(" with fields ");
                for (i, field) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "`{}`", field.name);
                    if let Some(note) = function
                        .context
                        .as_ref()
                        .and_then(|c| c.fields.get(field.name))
                    {
                        let _ = write!(out, " ({})", summary(note, None));
                    }
                }
            }
            if let Some(description) = crate::visibility::description(
                command.description.as_deref(),
                function.context.as_ref().map(|c| c.summary.as_str()),
            ) {
                let _ = write!(
                    out,
                    ": {}",
                    summary(&description, command.description.as_deref())
                );
            }
            out.push('\n');
        }
    }
    out
}

/// A `CallToolResult` with one text block.
pub(crate) fn text_result(text: &str) -> Bytes {
    let mut out = Vec::with_capacity(text.len() + 80);
    out.extend_from_slice(br#"{"resultType":"complete","content":[{"type":"text","text":"#);
    serde_json::to_writer(&mut out, text).expect("a string serializes");
    out.extend_from_slice(b"}]}");
    Bytes::from(out)
}
