//! Resolve one scalar model selection against each namespace, then dispatch
//! one collection query. Neither principal's plan can run on its own.
use super::super::gateway::{Plan, Read};
use super::{Reads, Reason, Session, Stop};
use graphql_ir::{IR, NodeQueryPlan, RequestPlan};
use graphql_schema::{
    Annotation, GDS, GDSRoleNamespaceGetter, InputAnnotation, ModelInputAnnotation,
    OutputAnnotation, RootFieldAnnotation, RootFieldKind,
};
use lang_graphql::{
    ast::{
        common::OperationType,
        executable::{ExecutableDefinition, Selection},
    },
    http::Request,
    normalized_ast::Operation,
    validation,
};
use metadata_resolve::{
    ModelAuthorizationRule, ModelPredicate, QualifiedBaseType, QualifiedTypeName,
};
use open_dds::types::InbuiltType;
use plan_types::{Field, ProcessResponseAs, QueryExecutionPlan, ResolvedFilterExpression};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

mod connector;

pub(super) fn plan(
    reads: &Reads,
    query: &str,
    allowed: &BTreeSet<String>,
    operator: Session,
    target: Session,
) -> Plan {
    let mut models = vec![];
    let read = intersection(reads, query, allowed, [operator, target], &mut models);
    (models, read.ok_or(Stop::Denied(Reason::Policy)))
}

fn document(text: &str) -> Option<Request> {
    let query = lang_graphql::parser::Parser::new(text)
        .parse_executable_document()
        .ok()?;
    let [item] = query.items.as_slice() else {
        return None;
    };
    let ExecutableDefinition::Operation(op) = &item.item else {
        return None;
    };
    let [root] = op.selection_set.item.items.as_slice() else {
        return None;
    };
    let Selection::Field(root) = &root.item else {
        return None;
    };
    if op.ty != OperationType::Query
        || op.variable_definitions.is_some()
        || !op.directives.is_empty()
        || root.alias.is_some()
        || !root.directives.is_empty()
    {
        return None;
    }
    let fields = &root.selection_set.as_ref()?.item.items;
    let scalar = |field: &Selection| match field {
        Selection::Field(f) => {
            f.alias.is_none()
                && f.arguments.is_none()
                && f.directives.is_empty()
                && f.selection_set.is_none()
        }
        Selection::FragmentSpread(_) | Selection::InlineFragment(_) => false,
    };
    if fields.is_empty() || !fields.iter().all(|field| scalar(&field.item)) {
        return None;
    }
    Some(Request {
        operation_name: None,
        query,
        variables: BTreeMap::new(),
    })
}

struct Projection {
    root: String,
    fields: BTreeMap<String, (InbuiltType, bool)>,
    limit: u32,
}

fn local(predicate: &ModelPredicate) -> bool {
    match predicate {
        ModelPredicate::UnaryFieldComparison { .. }
        | ModelPredicate::BinaryFieldComparison { .. } => true,
        ModelPredicate::And(parts) | ModelPredicate::Or(parts) => parts.iter().all(local),
        ModelPredicate::Not(inner) => local(inner),
        ModelPredicate::Relationship { .. } => false,
    }
}

fn validate(
    reads: &Reads,
    op: &Operation<'_, GDS>,
    session: &Session,
    allowed: &BTreeSet<String>,
    models: &mut Vec<String>,
) -> Option<Projection> {
    let root = op.selection_set.fields.values().next()?;
    let call = root.field_call().ok()?;
    let Annotation::Output(OutputAnnotation::RootField(RootFieldAnnotation::Model {
        kind: RootFieldKind::SelectMany,
        name,
    })) = call.info.generic
    else {
        return None;
    };
    let tag = format!("{}:{}", name.subgraph, name.name);
    models.push(tag.clone());
    let model = reads.metadata.models.get(name)?;
    let source = model.model.source.as_ref()?;
    // Reject command-like collections, presets, relationship permissions and
    // caller-dependent arguments before either IR or execution plan exists.
    if !allowed.contains(&tag)
        || !model.model.arguments.is_empty()
        || !source.source_arguments.is_empty()
        || !source.data_connector_link_argument_presets.is_empty()
        || !call.arguments.values().all(|arg| {
            matches!(
                arg.info.generic,
                Annotation::Input(InputAnnotation::Model(
                    ModelInputAnnotation::ModelLimitArgument
                ))
            )
        })
        || !model
            .permissions
            .authorization_rules
            .iter()
            .all(|rule| match rule {
                ModelAuthorizationRule::Filter { predicate, .. } => local(predicate),
                ModelAuthorizationRule::ArgumentAuthPredicate { .. }
                | ModelAuthorizationRule::ArgumentPresetValue { .. } => false,
                _ => true,
            })
    {
        return None;
    }
    let limit = reads.catalog.preview_limit(&session.role, name)?.min(25);
    let mut fields = BTreeMap::new();
    for field in root.selection_set.fields.values() {
        let call = field.field_call().ok()?;
        let Annotation::Output(OutputAnnotation::Field {
            field_type,
            argument_types,
            ..
        }) = call.info.generic
        else {
            return None;
        };
        let QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(kind)) =
            &field_type.underlying_type
        else {
            return None;
        };
        if !argument_types.is_empty() {
            return None;
        }
        fields.insert(call.name.to_string(), (*kind, field_type.nullable));
    }
    Some(Projection {
        root: call.name.to_string(),
        fields,
        limit,
    })
}

fn resolve(
    reads: &Reads,
    op: &Operation<'_, GDS>,
    session: &Session,
    models: &mut Vec<String>,
) -> Option<QueryExecutionPlan> {
    let headers = axum::http::HeaderMap::new();
    let ir = IR::Query(
        graphql_ir::generate_query_ir(
            &reads.schema,
            &reads.metadata,
            session,
            &headers,
            &op.selection_set,
        )
        .ok()?,
    );
    let usage = graphql_ir::get_all_usage_counts_in_query(&ir);
    for item in usage.models_used {
        models.push(format!("{}:{}", item.model.subgraph, item.model.name));
    }
    if !usage.commands_used.is_empty() {
        return None;
    }
    let RequestPlan::QueryPlan(queries) =
        graphql_ir::generate_request_plan(&ir, &reads.metadata, session, &headers).ok()?
    else {
        return None;
    };
    if queries.len() != 1 {
        return None;
    }
    let NodeQueryPlan::NDCQueryExecution {
        query_execution, ..
    } = queries.into_values().next()?
    else {
        return None;
    };
    let tree = query_execution.execution_tree;
    let plan = tree.query_execution_plan;
    let node = &plan.query_node;
    if !matches!(
        query_execution.process_response_as,
        ProcessResponseAs::Array { .. }
    ) || !tree.remote_predicates.0.is_empty()
        || !tree.remote_join_executions.locations.is_empty()
        || !plan.collection_relationships.is_empty()
        || !plan.arguments.is_empty()
        || plan.variables.is_some()
        || node.offset.is_some()
        || node.order_by.is_some()
        || node.aggregates.is_some()
        || node.group_by.is_some()
        || !node.fields.as_ref()?.fields.values().all(
            |field| matches!(field, Field::Column { fields: None, arguments, .. } if arguments.is_empty()),
        )
    {
        return None;
    }
    Some(plan)
}

fn intersection(
    reads: &Reads,
    text: &str,
    allowed: &BTreeSet<String>,
    [operator, target]: [Session; 2],
    models: &mut Vec<String>,
) -> Option<Read> {
    let request = document(text)?;
    let normalize = |session: &Session| {
        validation::normalize_request(
            &GDSRoleNamespaceGetter {
                scope: session.role.clone(),
            },
            &reads.schema,
            &request,
            validation::NonNullGraphqlVariablesValidation::Validate,
        )
        .ok()
    };
    let left = normalize(&operator)?;
    let mut projection = validate(reads, &left, &operator, allowed, models)?;
    let right = normalize(&target)?;
    let other = validate(reads, &right, &target, allowed, models)?;
    let mut a = resolve(reads, &left, &operator, models)?;
    let mut b = resolve(reads, &right, &target, models)?;
    let predicates = [a.query_node.predicate.take(), b.query_node.predicate.take()];
    projection.limit = projection.limit.min(other.limit);
    for plan in [&mut a, &mut b] {
        if let Some(limit) = plan.query_node.limit.take() {
            projection.limit = projection.limit.min(limit);
        }
    }
    if projection.fields != other.fields
        || projection.root != other.root
        || a != b
        || models.iter().any(|name| name != &models[0])
        || projection.fields.is_empty()
        || projection.limit == 0
    {
        return None;
    }
    let fields = &a.query_node.fields.as_ref()?.fields;
    if fields.len() != projection.fields.len()
        || fields
            .keys()
            .any(|key| !projection.fields.contains_key(key.as_str()))
    {
        return None;
    }
    a.query_node.limit = Some(projection.limit);
    a.query_node.predicate =
        ResolvedFilterExpression::mk_and(predicates.into_iter().flatten().collect())
            .remove_always_true_expression();
    connector::defer(a, projection, reads.limit, reads.client.clone())
}

impl Projection {
    fn reply(&self, body: &[u8]) -> Option<Vec<u8>> {
        let response = mokeql_metadata::entitlements::source_json(body)?;
        let [set] = response.as_array()?.as_slice() else {
            return None;
        };
        if !set.as_object()?.iter().all(|(key, v)| {
            key == "rows" || (matches!(key.as_str(), "aggregates" | "groups") && v.is_null())
        }) {
            return None;
        }
        let rows = set["rows"].as_array()?;
        if rows.len() > self.limit as usize {
            return None;
        }
        for row in rows {
            let values = row.as_object()?;
            if values.len() != self.fields.len() {
                return None;
            }
            for (field, (kind, nullable)) in &self.fields {
                let v = values.get(field)?;
                if v.is_null() && *nullable {
                    continue;
                }
                if !match kind {
                    InbuiltType::String | InbuiltType::ID => v.is_string(),
                    InbuiltType::Int => v.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
                    InbuiltType::Float => v.is_number(),
                    InbuiltType::Boolean => v.is_boolean(),
                } {
                    return None;
                }
            }
        }
        serde_json::to_vec(&json!({"data":{(&self.root):rows}})).ok()
    }
}
