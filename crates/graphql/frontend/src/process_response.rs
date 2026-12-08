// MokeQL modified this upstream file: compiles GraphQL output shapes and writes responses straight to bytes through rowset-writer (ADR 0014 step 1), from raw rows (step 2)
//! The GraphQL compiler of output shapes (ADR 0014,
//! `docs/adr/0014-serialize-straight-from-rowset.md`): a root field's
//! normalized selection set, its `OutputAnnotation`s and its
//! `ProcessResponseAs` become a `rowset_writer::RootShape`, and
//! `rowset_writer` writes the connector's `RowSet`s through it straight to
//! JSON bytes. There is no `serde_json::Value` tree per row any more; the
//! bytes are the ones upstream's `Value` tree serialized to, except that a
//! query's column values pass through from the connector's bytes as it wrote
//! them (ADR 0014 step 2: raw leaves).

use metadata_resolve::http::SerializableHeaderMap;
use serde_json::value::RawValue;
use tracing_util::SpanVisibility;

use lang_graphql::ast::common::{Alias, TypeName};
use lang_graphql::normalized_ast;

use graphql_ir::global_id_col_format;
use graphql_schema::{AggregateOutputAnnotation, Annotation, GDS, OutputAnnotation};
use metadata_resolve::data_connectors;
use plan_types::{CommandReturnKind, ProcessResponseAs};
use rowset_writer::{
    AggregateField, AggregateShape, Cardinality, CommandShape, FieldSource, GlobalIdColumn,
    OutputShape, ResponseConfig, RootShape, WriteError, Written,
};

#[cfg(all(feature = "process-response-differential", debug_assertions))]
mod value_tree;

// With the response headers forwarding feature, we also need to extract the
// response headers from NDC result. So that engine's server layer can use that
// to set response headers for the client
#[derive(Debug)]
pub struct ProcessedResponse {
    pub response_headers: Option<SerializableHeaderMap>,
    /// The root field's value, as the JSON bytes of the response.
    pub response: Box<RawValue>,
}

impl ProcessedResponse {
    /// A root field whose value is `null`, with no headers.
    pub fn null() -> Self {
        Self {
            response_headers: None,
            response: RawValue::NULL.to_owned(),
        }
    }

    fn written(response: Box<RawValue>, written: Written) -> Self {
        Self {
            response_headers: written.response_headers.map(SerializableHeaderMap),
            response,
        }
    }
}

// The response, and the connector's body its rows point into, end here.
#[allow(clippy::needless_pass_by_value)]
pub fn process_response(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    rows_sets: rowset_writer::RawResponse,
    process_response_as: &ProcessResponseAs,
) -> Result<ProcessedResponse, execute::FieldError> {
    let tracer = tracing_util::global_tracer();
    tracer.in_span(
        "process_response",
        "Process response",
        SpanVisibility::Internal,
        || {
            let result = write_query_response(selection_set, &rows_sets, process_response_as);
            #[cfg(all(feature = "process-response-differential", debug_assertions))]
            value_tree::check(selection_set, &rows_sets, process_response_as, &result);
            result
        },
    )
}

fn write_query_response(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    rows_sets: &rowset_writer::RawResponse,
    process_response_as: &ProcessResponseAs,
) -> Result<ProcessedResponse, execute::FieldError> {
    // A missing `RowSet` is the first error, as before shapes were compiled.
    if rows_sets.rowsets().is_empty() {
        return Err(missing_rowset());
    }
    let root = compile_root(selection_set, process_response_as)?;
    let (response, written) =
        rowset_writer::write_response(rows_sets, &root).map_err(field_error)?;
    Ok(ProcessedResponse::written(response, written))
}

pub fn process_mutation_response(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    connector_response: ndc_models::MutationResponse,
    process_response_as: &ProcessResponseAs,
) -> Result<ProcessedResponse, execute::FieldError> {
    let tracer = tracing_util::global_tracer();
    tracer.in_span(
        "process_response",
        "Process NDC response",
        SpanVisibility::Internal,
        || {
            let result =
                write_mutation_response(selection_set, &connector_response, process_response_as);
            #[cfg(all(feature = "process-response-differential", debug_assertions))]
            value_tree::check_mutation(
                selection_set,
                connector_response,
                process_response_as,
                &result,
            );
            result
        },
    )
}

fn write_mutation_response(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    connector_response: &ndc_models::MutationResponse,
    process_response_as: &ProcessResponseAs,
) -> Result<ProcessedResponse, execute::FieldError> {
    // NOTE: NDC returns a `Vec<RowSet>` (to account for variables). We don't
    // use variables in NDC queries yet, hence we always pick the first one.
    let ndc_models::MutationOperationResults::Procedure { result } = connector_response
        .operation_results
        .first()
        .ok_or_else(missing_rowset)?;
    let ProcessResponseAs::CommandResponse {
        command_name,
        is_nullable,
        return_kind,
        response_config,
    } = process_response_as
    else {
        Err(execute::FieldInternalError::InternalGeneric {
            description: "Only commands are supported for mutations".to_string(),
        })?
    };
    let command = compile_command(
        command_name.to_string(),
        selection_set,
        *return_kind,
        *is_nullable,
    )?;
    let response_config = response_config.as_deref().map(compile_response_config);
    let (response, written) =
        rowset_writer::write_procedure_result_raw(result, &command, response_config.as_ref())
            .map_err(field_error)?;
    Ok(ProcessedResponse::written(response, written))
}

fn missing_rowset() -> execute::FieldError {
    execute::NDCUnexpectedError::BadNDCResponse {
        summary: "missing rowset".into(),
    }
    .into()
}

/// The writer's errors are today's, word for word.
fn field_error(error: WriteError) -> execute::FieldError {
    match error {
        WriteError::BadNdcResponse { summary } => {
            execute::NDCUnexpectedError::BadNDCResponse { summary }.into()
        }
        WriteError::Json(error) => error.into(),
    }
}

/// The output shape of a root field: how its `RowSet` is read
/// (`ProcessResponseAs`) and what each row becomes (the selection set).
///
/// Compiled once per root field, not per row. An annotation the writer
/// cannot handle is an error here, where today's code met it on the first
/// row: such annotations only come from a malformed normalized query.
fn compile_root(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    process_response_as: &ProcessResponseAs,
) -> Result<RootShape, execute::FieldError> {
    Ok(match process_response_as {
        ProcessResponseAs::Array { .. } => RootShape::Rows {
            shape: compile_object(selection_set)?,
            cardinality: Cardinality::Many,
        },
        ProcessResponseAs::Object { .. } => RootShape::Rows {
            shape: compile_object(selection_set)?,
            cardinality: Cardinality::One,
        },
        ProcessResponseAs::CommandResponse {
            command_name,
            is_nullable,
            return_kind,
            response_config,
        } => RootShape::Command {
            command: compile_command(
                command_name.to_string(),
                selection_set,
                *return_kind,
                *is_nullable,
            )?,
            response_config: response_config.as_deref().map(compile_response_config),
        },
        ProcessResponseAs::Aggregates => {
            RootShape::Aggregates(compile_aggregates(selection_set, &[])?)
        }
    })
}

/// One object of the selection: its fields in the selection's order, keyed
/// by alias, which is also the column the engine asked the connector for.
/// An empty selection set (a scalar or JSON field) is the empty shape, which
/// copies the value.
fn compile_object(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
) -> Result<OutputShape, execute::FieldError> {
    if selection_set.fields.is_empty() {
        return Ok(OutputShape::object(Vec::new()));
    }
    let type_name = selection_set
        .type_name
        .as_ref()
        .ok_or(normalized_ast::Error::NoTypenameFound)?;
    let mut fields = Vec::with_capacity(selection_set.fields.len());
    for (alias, field) in &selection_set.fields {
        let field_call = field.field_call()?;
        let source = if field_call.name.as_str() == "__typename" {
            FieldSource::Constant(serde_json::Value::String(type_name.to_string()))
        } else {
            compile_field(type_name, field, field_call)?
        };
        fields.push((alias.0.as_str().to_owned(), source));
    }
    Ok(OutputShape::object(fields))
}

fn compile_field(
    type_name: &TypeName,
    field: &normalized_ast::Field<'_, GDS>,
    field_call: &normalized_ast::FieldCall<'_, GDS>,
) -> Result<FieldSource, execute::FieldError> {
    let column = || ndc_models::FieldName::from(field.alias.0.as_str());
    let cardinality = if field.type_container.is_list() {
        Cardinality::Many
    } else {
        Cardinality::One
    };
    let generic = field_call.info.generic;
    let Annotation::Output(annotation) = generic else {
        Err(execute::FieldInternalError::UnexpectedAnnotation {
            annotation: generic.clone(),
        })?
    };
    Ok(match annotation {
        OutputAnnotation::GlobalIDField { global_id_fields } => {
            global_id(type_name, &field.alias, global_id_fields)
        }
        OutputAnnotation::RelayNodeInterfaceID { typename_mappings } => {
            let global_id_fields = typename_mappings.get(type_name).ok_or_else(|| {
                execute::FieldInternalError::GlobalIdTypenameMappingNotFound {
                    type_name: type_name.clone(),
                }
            })?;
            global_id(type_name, &field.alias, global_id_fields)
        }
        OutputAnnotation::Field { .. } => {
            if field.selection_set.fields.is_empty() {
                FieldSource::Column(column())
            } else {
                FieldSource::Nested {
                    column: column(),
                    shape: compile_object(&field.selection_set)?,
                    cardinality,
                }
            }
        }
        OutputAnnotation::RelationshipToModel { .. } => FieldSource::Relationship {
            column: column(),
            shape: compile_object(&field.selection_set)?,
            cardinality,
        },
        OutputAnnotation::RelationshipToModelAggregate { .. } => FieldSource::Aggregates {
            column: column(),
            shape: compile_aggregates(&field.selection_set, &[])?,
        },
        OutputAnnotation::RelationshipToCommand(annotation) => FieldSource::Command {
            column: column(),
            command: compile_command(
                annotation.command_name.to_string(),
                &field.selection_set,
                if field.type_container.is_list() {
                    CommandReturnKind::Array
                } else {
                    CommandReturnKind::Object
                },
                field.type_container.nullable,
            )?,
        },
        _ => Err(execute::FieldInternalError::UnexpectedAnnotation {
            annotation: generic.clone(),
        })?,
    })
}

/// A global ID: base64 of `graphql_schema::GlobalID`'s JSON, from the columns
/// the engine asked for under `global_id_col_format` names.
fn global_id(
    type_name: &TypeName,
    alias: &Alias,
    global_id_fields: &[open_dds::types::FieldName],
) -> FieldSource {
    FieldSource::GlobalId {
        typename: type_name.to_string(),
        columns: global_id_fields
            .iter()
            .map(|field_name| GlobalIdColumn {
                id_key: field_name.as_str().to_owned(),
                column: global_id_col_format(alias, field_name).into(),
            })
            .collect(),
    }
}

fn compile_command(
    name: String,
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    return_kind: CommandReturnKind,
    nullable: bool,
) -> Result<CommandShape, execute::FieldError> {
    Ok(CommandShape {
        name,
        shape: compile_object(selection_set)?,
        cardinality: match return_kind {
            CommandReturnKind::Array => Cardinality::Many,
            CommandReturnKind::Object => Cardinality::One,
        },
        nullable,
    })
}

fn compile_response_config(config: &data_connectors::CommandsResponseConfig) -> ResponseConfig {
    ResponseConfig {
        headers_field: config.headers_field.as_str().to_owned(),
        result_field: config.result_field.as_str().to_owned(),
        forward_headers: config
            .forward_headers
            .iter()
            .map(|header| header.0.clone())
            .collect(),
    }
}

/// An aggregate selection: each aggregation function's value is the
/// aggregate the engine asked for under the name made of the selection's
/// path of aliases (`mk_alias_from_graphql_field_path`).
fn compile_aggregates(
    selection_set: &normalized_ast::SelectionSet<'_, GDS>,
    graphql_field_path: &[&Alias],
) -> Result<AggregateShape, execute::FieldError> {
    let type_name = selection_set
        .type_name
        .as_ref()
        .ok_or(normalized_ast::Error::NoTypenameFound)?;
    let mut fields = Vec::with_capacity(selection_set.fields.len());
    for (alias, field) in &selection_set.fields {
        let field_call = field.field_call()?;
        let source = if field_call.name.as_str() == "__typename" {
            AggregateField::Constant(serde_json::Value::String(type_name.to_string()))
        } else {
            let path = graphql_field_path
                .iter()
                .copied()
                .chain(std::iter::once(&field.alias))
                .collect::<Vec<&Alias>>();
            match field_call.info.generic {
                Annotation::Output(OutputAnnotation::Aggregate(
                    AggregateOutputAnnotation::AggregationFunctionField(..),
                )) => AggregateField::Value(ndc_models::FieldName::from(
                    graphql_ir::mk_alias_from_graphql_field_path(&path).as_str(),
                )),
                Annotation::Output(OutputAnnotation::Aggregate(
                    AggregateOutputAnnotation::AggregatableField { .. },
                )) => AggregateField::Object(compile_aggregates(&field.selection_set, &path)?),
                annotation => Err(execute::FieldInternalError::UnexpectedAnnotation {
                    annotation: annotation.clone(),
                })?,
            }
        };
        fields.push((alias.0.as_str().to_owned(), source));
    }
    Ok(AggregateShape::object(fields))
}
