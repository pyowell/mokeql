//! Decoding a function's call (ADR 0016, the `<command>` row of "How each
//! tool maps to `QueryRequest`"): the command's arguments, by their resolved
//! types, and `fields` when it returns an object (or a list of them), into
//! `Query::Command(CommandSelection { target, selection })`.
//!
//! The pieces are kept apart so compact mode's `call_command`, whose
//! arguments sit under `arguments` beside `command` and `fields`, reuses them
//! unchanged: [`CommandArguments`] reads an object of the command's arguments
//! only, `FieldsSeed` reads `fields`, and [`CommandTool::call`] checks what is
//! required and builds the request and its output shape. The per-model tool
//! reads the arguments and `fields` side by side ([`CommandToolArgs`]), with
//! the same argument reader.
//!
//! A procedure is never listed (`visibility.rs`), so it never reaches here.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use open_dds::arguments::ArgumentName;
use open_dds::query::{
    CommandSelection, CommandTarget, Query, QueryRequest, QueryRequestV1, Value,
};
use rowset_writer::{CommandShape, FieldSource, OutputShape, RootShape};
use serde::de::{self, DeserializeSeed, Error as _, MapAccess, Visitor};

use super::{
    DecodedCall, FieldsSeed, Key, LiteralSeed, Place, ROOT_ALIAS, ToolError, given_twice,
    json_error, select_fields,
};
use crate::tools::{CommandTool, quoted_list};

/// A function's call as read: its arguments, in call order, and the fields
/// it asks for.
pub(crate) struct CommandCall {
    pub arguments: IndexMap<ArgumentName, Value>,
    pub fields: Option<Vec<usize>>,
}

/// Decodes the arguments object of a per-model `<command>` tool.
pub(super) fn decode(tool: &CommandTool, arguments: &[u8]) -> Result<DecodedCall, ToolError> {
    let mut deserializer = serde_json::Deserializer::from_slice(arguments);
    let call = CommandToolArgs(tool)
        .deserialize(&mut deserializer)
        .map_err(|error| json_error(&error))?;
    deserializer.end().map_err(|error| json_error(&error))?;
    tool.call(call)
}

impl CommandTool {
    /// The request and output shape of a call: an error naming the first
    /// required argument the call left out.
    pub(crate) fn call(&self, call: CommandCall) -> Result<DecodedCall, ToolError> {
        if let Some(missing) = self
            .args
            .0
            .iter()
            .find(|arg| arg.required() && !call.arguments.contains_key(&arg.name))
        {
            return Err(ToolError::new(format!(
                "argument `{}` is required",
                missing.name
            )));
        }
        // The writer copies a value read through an empty shape as it is,
        // which would return every field, hidden ones included.
        if call.fields.as_ref().is_some_and(Vec::is_empty) {
            return Err(ToolError::new(
                "argument `fields` must name at least one field",
            ));
        }
        // A call that names `fields` compiles its shape from the same walk
        // that selects them; any other takes the default by reference count.
        let mut chosen_shape = None;
        let selection = self.output_fields.as_ref().map(|fields| {
            let mut selection =
                IndexMap::with_capacity(call.fields.as_ref().map_or(fields.0.len(), Vec::len));
            let mut keys = call.fields.is_some().then(Vec::new);
            select_fields(
                fields,
                call.fields.as_deref(),
                &mut selection,
                keys.as_mut(),
            );
            chosen_shape = keys;
            selection
        });
        let shape = match chosen_shape {
            Some(keys) => Arc::new(self.shape_with(keys)),
            None => self.default_shape.clone(),
        };
        let query = Query::Command(CommandSelection {
            target: CommandTarget {
                subgraph: self.target.subgraph.clone(),
                command_name: self.target.name.clone(),
                arguments: call.arguments,
            },
            selection,
        });
        Ok(DecodedCall {
            request: QueryRequest::V1(QueryRequestV1 {
                queries: IndexMap::from_iter([(ROOT_ALIAS.clone(), query)]),
            }),
            shape,
            process_response_as: self.process_response_as.clone(),
        })
    }

    /// The default shape with these keys instead of every visible field.
    fn shape_with(&self, keys: Vec<(String, FieldSource)>) -> RootShape {
        let RootShape::Command {
            command,
            response_config,
        } = &*self.default_shape
        else {
            unreachable!("a command tool's default shape is a command's");
        };
        RootShape::Command {
            command: CommandShape {
                name: command.name.clone(),
                shape: OutputShape::object(keys),
                cardinality: command.cardinality,
                nullable: command.nullable,
            },
            response_config: response_config.clone(),
        }
    }

    /// The names a per-model call of this tool takes, in its schema's order.
    fn allowed_arguments(&self) -> Vec<&str> {
        let mut allowed: Vec<&str> = self.args.0.iter().map(|arg| arg.name.as_str()).collect();
        if self.takes_fields() {
            allowed.push("fields");
        }
        allowed
    }

    /// Whether `fields` is an argument: the schema lists it.
    fn takes_fields(&self) -> bool {
        self.fields_argument
            && self
                .output_fields
                .as_ref()
                .is_some_and(|fields| !fields.0.is_empty())
    }
}

/// Reads the value of the command argument `name` into `arguments`, checked
/// against its type. `Ok(false)` when the command has no such argument.
fn read_argument<'de, A: MapAccess<'de>>(
    tool: &CommandTool,
    name: &str,
    map: &mut A,
    arguments: &mut IndexMap<ArgumentName, Value>,
) -> Result<bool, A::Error> {
    let Some(arg) = tool.args.0.iter().find(|arg| arg.name.as_str() == name) else {
        return Ok(false);
    };
    if arguments.contains_key(&arg.name) {
        return Err(given_twice(name));
    }
    let value = map.next_value_seed(LiteralSeed {
        value_type: &arg.value_type,
        place: Place::Argument(name),
    })?;
    arguments.insert(arg.name.clone(), Value::Literal(value));
    Ok(true)
}

/// The arguments object of a per-model `<command>` tool: the command's
/// arguments and, when it returns an object, `fields`.
pub(crate) struct CommandToolArgs<'t>(pub &'t CommandTool);

impl<'de> DeserializeSeed<'de> for CommandToolArgs<'_> {
    type Value = CommandCall;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<CommandCall, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for CommandToolArgs<'_> {
    type Value = CommandCall;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<CommandCall, A::Error> {
        let tool = self.0;
        let mut call = CommandCall {
            arguments: IndexMap::with_capacity(tool.args.0.len()),
            fields: None,
        };
        while let Some(Key(name)) = map.next_key()? {
            if read_argument(tool, &name, &mut map, &mut call.arguments)? {
                continue;
            }
            match (&*name, &tool.output_fields) {
                ("fields", Some(fields)) if tool.takes_fields() => {
                    if call.fields.is_some() {
                        return Err(given_twice(&name));
                    }
                    call.fields = Some(map.next_value_seed(FieldsSeed(fields))?);
                }
                _ => {
                    return Err(A::Error::custom(unknown_argument(
                        &name,
                        &tool.allowed_arguments(),
                    )));
                }
            }
        }
        Ok(call)
    }
}

/// An object of the command's arguments only: `call_command`'s `arguments`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "compact mode's `call_command` (#102) reads its `arguments` with it"
    )
)]
pub(crate) struct CommandArguments<'t>(pub &'t CommandTool);

impl<'de> DeserializeSeed<'de> for CommandArguments<'_> {
    type Value = IndexMap<ArgumentName, Value>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for CommandArguments<'_> {
    type Value = IndexMap<ArgumentName, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of the command's arguments")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let tool = self.0;
        let mut arguments = IndexMap::with_capacity(tool.args.0.len());
        while let Some(Key(name)) = map.next_key()? {
            if !read_argument(tool, &name, &mut map, &mut arguments)? {
                let names: Vec<&str> = tool.args.0.iter().map(|arg| arg.name.as_str()).collect();
                return Err(A::Error::custom(unknown_argument(&name, &names)));
            }
        }
        Ok(arguments)
    }
}

fn unknown_argument(name: &str, allowed: &[&str]) -> String {
    if allowed.is_empty() {
        format!("unknown argument `{name}`; this tool takes no arguments")
    } else {
        format!(
            "unknown argument `{name}`; the arguments are {}",
            quoted_list(allowed.iter())
        )
    }
}

#[cfg(test)]
#[path = "decode_command_tests.rs"]
mod tests;
