//! Which models, fields, relationships and functions a role sees on MCP
//! (ADR 0016, "Which models, fields and relationships a role sees").
//!
//! [`role_view`] is the one function that decides it. It reads the same
//! `by_role` permissions as GraphQL and JSON:API schema generation, plus one
//! check JSON:API does not make: a relationship is only visible when its
//! target model has select permission for the role, so MCP never lists an
//! include the planner would refuse. Types whose permissions use rules-based
//! authorization have an empty `by_role` and are left out, as on GraphQL and
//! JSON:API. Procedures never appear (MCP v1 is read-only, #39).

use crate::McpSettings;
use std::collections::HashMap;

use metadata_resolve::{
    CommandWithPermissions, ComparisonExpressionInfo, FieldDefinition, IncludeLogicalOperators,
    Metadata, ModelRelationshipTarget, ModelSource, ModelWithPermissions,
    ObjectTypeWithRelationships, OrderByExpressionIdentifier, OrderableField, Qualified,
    QualifiedBaseType, QualifiedTypeName, QualifiedTypeReference, RelationshipTarget, TypeMapping,
};
use open_dds::arguments::ArgumentName;
use open_dds::commands::DataConnectorCommand;
use open_dds::models::ModelName;
use open_dds::permissions::Role;
use open_dds::relationships::{RelationshipName, RelationshipType};
use open_dds::types::{CustomTypeName, FieldName, OperatorName};

/// What one role sees, in metadata order.
pub(crate) struct RoleView<'m> {
    pub models: Vec<ModelView<'m>>,
    pub functions: Vec<FunctionView<'m>>,
    pub override_index: Option<usize>,
}

/// A model the role may select from, with what of it the role sees.
pub(crate) struct ModelView<'m> {
    pub model: &'m ModelWithPermissions,
    /// The connector link and type mappings the model reads through.
    pub source: &'m ModelSource,
    /// The model's object type.
    pub object_type: &'m ObjectTypeWithRelationships,
    /// The role-visible scalar fields of the model's object type, in declared order.
    pub fields: Vec<VisibleField<'m>>,
    /// Relationships to models the role may select from, in declared order.
    pub relationships: Vec<VisibleRelationship<'m>>,
    /// The model's arguments the role gives, in declared order: those the
    /// role's permissions preset are left out.
    pub arguments: Vec<ArgumentView<'m>>,
    /// Whether `where` has `_and`, `_or` and `_not`.
    pub logical_operators: bool,
}

/// A field the role sees.
pub(crate) struct VisibleField<'m> {
    pub name: &'m FieldName,
    pub definition: &'m FieldDefinition,
    /// Its operators in `where`, when the model's boolean expression type makes it comparable.
    pub comparison: Option<&'m ComparisonExpressionInfo>,
    /// Whether the model's connector has an equality operator for it, so an
    /// `Equals` comparison on it plans.
    pub equality: bool,
    /// The operator of `comparison` that the connector maps to its equality
    /// operator: `where` sends it to the planner as `ComparisonOperator::Equals`.
    pub eq_operator: Option<&'m OperatorName>,
    /// Whether the model's order-by expression makes it orderable.
    pub orderable: bool,
}

/// An argument the role gives.
pub(crate) struct ArgumentView<'m> {
    pub name: &'m ArgumentName,
    pub argument_type: &'m QualifiedTypeReference,
    pub description: Option<&'m str>,
}

/// A relationship whose target the role sees.
pub(crate) struct VisibleRelationship<'m> {
    pub name: &'m RelationshipName,
    pub target: &'m ModelRelationshipTarget,
    /// The target's index in [`RoleView::models`].
    pub target_model: usize,
    /// Whether the model's boolean expression type lets `where` cross it.
    pub comparable: bool,
    /// The relationship's description in the metadata.
    pub description: Option<&'m str>,
}

/// A function the role may execute.
pub(crate) struct FunctionView<'m> {
    pub command: &'m CommandWithPermissions,
    /// The arguments the role gives: those its permissions preset are left out.
    pub arguments: Vec<ArgumentView<'m>>,
    /// The role-visible scalar fields of the output, when it returns an object
    /// (or a list of them).
    pub output_fields: Option<Vec<VisibleField<'m>>>,
}

/// The models a role may select from: the first half of [`role_view`], enough to
/// count them for the tool mode without building the rest.
pub(crate) struct Selectable<'m>(
    Vec<(
        &'m ModelWithPermissions,
        &'m ModelSource,
        &'m ObjectTypeWithRelationships,
    )>,
);

impl Selectable<'_> {
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

/// The models `role` may select from: select permission on the model, and
/// output permissions on its object type.
pub(crate) fn selectable_models<'m>(
    metadata: &'m Metadata,
    role: &Role,
    settings: &McpSettings,
) -> Selectable<'m> {
    let mut selectable = Vec::new();
    for model in metadata.models.values() {
        let can_select = model
            .permissions
            .by_role
            .get(role)
            .is_some_and(|permission| permission.select.is_some());
        let Some(source) = model.model.source.as_deref() else {
            continue;
        };
        let Some(object_type) = metadata.object_types.get(&model.model.data_type) else {
            continue;
        };
        if can_select
            && !settings.excluded_models.contains(&model.model.name)
            && object_type
                .type_output_permissions
                .by_role
                .contains_key(role)
        {
            selectable.push((model, source, object_type));
        }
    }
    Selectable(selectable)
}

/// Everything `role` sees on MCP, from its [`selectable_models`]. With
/// [`selectable_models`], the one place these rules live.
pub(crate) fn role_view<'m>(
    metadata: &'m Metadata,
    role: &Role,
    selectable: Selectable<'m>,
    settings: &McpSettings,
    override_index: Option<usize>,
) -> RoleView<'m> {
    let selectable = selectable.0;
    let index: HashMap<&Qualified<ModelName>, usize> = selectable
        .iter()
        .enumerate()
        .map(|(i, (model, _, _))| (&model.model.name, i))
        .collect();

    let models = selectable
        .iter()
        .map(|&(model, source, object_type)| {
            model_view(metadata, role, model, source, object_type, &index)
        })
        .collect();

    let functions = metadata
        .commands
        .values()
        .filter(|command| !settings.excluded_commands.contains(&command.command.name))
        .filter_map(|command| function_view(metadata, role, command))
        .collect();

    RoleView {
        models,
        functions,
        override_index,
    }
}

fn model_view<'m>(
    metadata: &'m Metadata,
    role: &Role,
    model: &'m ModelWithPermissions,
    source: &'m ModelSource,
    object_type: &'m ObjectTypeWithRelationships,
    selectable: &HashMap<&Qualified<ModelName>, usize>,
) -> ModelView<'m> {
    let boolean_expression = model.filter_expression_type.as_deref();
    let orderable = order_by_fields(metadata, model);
    let field_mappings = source
        .type_mappings
        .get(&model.model.data_type)
        .map(|TypeMapping::Object { field_mappings, .. }| field_mappings);
    let ndc_version = source.data_connector.capabilities.supported_ndc_version;

    let fields = visible_fields(metadata, role, object_type)
        .map(|(name, definition)| {
            let comparison =
                boolean_expression.and_then(|expression| expression.fields.scalar_fields.get(name));
            let connector_eq = field_mappings
                .and_then(|mappings| mappings.get(name))
                .and_then(|mapping| mapping.comparison_operators.as_ref())
                .and_then(|operators| operators.get_eq_operator(ndc_version));
            // The operator the planner resolves to the same connector operator
            // as `Equals` (`plan/src/filter.rs`, `operator_reverse_lookup`).
            let eq_operator = comparison.zip(connector_eq).and_then(|(comparison, eq)| {
                let mapping = comparison
                    .operator_mapping
                    .get(&source.data_connector.name)?;
                comparison
                    .operators
                    .keys()
                    .find(|operator| mapping.get(operator) == eq)
            });
            VisibleField {
                name,
                definition,
                comparison,
                equality: connector_eq.is_some(),
                eq_operator,
                orderable: orderable.is_some_and(|fields| {
                    matches!(fields.get(name), Some(OrderableField::Scalar(_)))
                }),
            }
        })
        .collect();

    let relationships = object_type
        .relationship_fields
        .values()
        .filter_map(|relationship| {
            let RelationshipTarget::Model(target) = &relationship.target else {
                // Command relationships are not includes in v1.
                return None;
            };
            let target_model = *selectable.get(&target.model_name)?;
            // The target's object type is the target model's, which is selectable,
            // so it has output permissions for the role.
            let comparable = boolean_expression.is_some_and(|expression| {
                expression
                    .fields
                    .relationship_fields
                    .values()
                    .any(|comparable| {
                        comparable.relationship_name == relationship.relationship_name
                    })
            });
            Some(VisibleRelationship {
                name: &relationship.relationship_name,
                target,
                target_model,
                comparable,
                description: relationship.description.as_deref(),
            })
        })
        .collect();

    let presets = model
        .permissions
        .by_role
        .get(role)
        .and_then(|permission| permission.input.as_ref())
        .map(|input| &input.argument_presets);
    let arguments = model
        .model
        .arguments
        .iter()
        .filter(|(name, _)| !presets.is_some_and(|presets| presets.contains_key(*name)))
        .map(|(name, info)| ArgumentView {
            name,
            argument_type: &info.argument_type,
            description: info.description.as_deref(),
        })
        .collect();

    ModelView {
        model,
        source,
        object_type,
        fields,
        relationships,
        arguments,
        logical_operators: boolean_expression.is_some_and(|expression| {
            matches!(
                expression.include_logical_operators,
                IncludeLogicalOperators::Yes
            )
        }),
    }
}

fn function_view<'m>(
    metadata: &'m Metadata,
    role: &Role,
    command: &'m CommandWithPermissions,
) -> Option<FunctionView<'m>> {
    let permission = command.permissions.by_role.get(role)?;
    if !permission.allow_execution {
        return None;
    }
    let source = command.command.source.as_deref()?;
    if !matches!(source.source, DataConnectorCommand::Function(_)) {
        return None;
    }
    let output_object = object_type_name(&command.command.output_type)
        .and_then(|name| metadata.object_types.get(name));
    let output_fields = match output_object {
        Some(object_type) => {
            if !object_type
                .type_output_permissions
                .by_role
                .contains_key(role)
            {
                // The planner would refuse every selection of its output.
                return None;
            }
            let fields: Vec<_> = visible_fields(metadata, role, object_type)
                .map(|(name, definition)| VisibleField {
                    name,
                    definition,
                    comparison: None,
                    equality: false,
                    eq_operator: None,
                    orderable: false,
                })
                .collect();
            if fields.is_empty() {
                // An empty selection reads the value as it is: every field,
                // hidden ones included.
                return None;
            }
            Some(fields)
        }
        None => None,
    };
    let arguments = command
        .command
        .arguments
        .iter()
        .filter(|(name, _)| !permission.argument_presets.contains_key(*name))
        .map(|(name, info)| ArgumentView {
            name,
            argument_type: &info.argument_type,
            description: info.description.as_deref(),
        })
        .collect();
    Some(FunctionView {
        command,
        arguments,
        output_fields,
    })
}

/// The fields of `object_type` that `role` may read and that hold scalars (or
/// lists of them), in declared order. Nested object fields are left out in v1.
fn visible_fields<'m>(
    metadata: &'m Metadata,
    role: &Role,
    object_type: &'m ObjectTypeWithRelationships,
) -> impl Iterator<Item = (&'m FieldName, &'m FieldDefinition)> {
    let allowed = object_type
        .type_output_permissions
        .by_role
        .get(role)
        .map(|permission| &permission.allowed_fields);
    object_type
        .object_type
        .fields
        .iter()
        .filter(move |(name, definition)| {
            allowed.is_some_and(|allowed| allowed.contains(*name))
                && is_scalar(metadata, &definition.field_type)
        })
}

fn is_scalar(metadata: &Metadata, type_reference: &QualifiedTypeReference) -> bool {
    match &type_reference.underlying_type {
        QualifiedBaseType::List(inner) => is_scalar(metadata, inner),
        QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(_)) => true,
        QualifiedBaseType::Named(QualifiedTypeName::Custom(name)) => {
            !metadata.object_types.contains_key(name)
        }
    }
}

/// The object type a command returns, directly or as a list.
fn object_type_name(type_reference: &QualifiedTypeReference) -> Option<&Qualified<CustomTypeName>> {
    match &type_reference.underlying_type {
        QualifiedBaseType::List(inner) => object_type_name(inner),
        QualifiedBaseType::Named(QualifiedTypeName::Custom(name)) => Some(name),
        QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(_)) => None,
    }
}

/// The orderable fields of the model's order-by expression: the one built from
/// a v1 model's `orderableFields`, or, for a v2 model, the one its GraphQL API
/// resolved. A v2 model's expression is not reachable otherwise: the resolved
/// model keeps its name only in a type `metadata-resolve` does not export.
fn order_by_fields<'m>(
    metadata: &'m Metadata,
    model: &'m ModelWithPermissions,
) -> Option<&'m std::collections::BTreeMap<FieldName, OrderableField>> {
    let from_model = Qualified::new(
        model.model.name.subgraph.clone(),
        OrderByExpressionIdentifier::FromModel(model.model.name.name.clone()),
    );
    let expression = metadata
        .order_by_expressions
        .objects
        .get(&from_model)
        .or_else(|| {
            let identifier = &model
                .graphql_api
                .order_by_expression
                .as_ref()?
                .order_by_expression_identifier;
            metadata.order_by_expressions.objects.get(identifier)
        })?;
    Some(&expression.orderable_fields)
}

/// An array relationship returns many rows; an object relationship one.
pub(crate) fn is_array(relationship: &VisibleRelationship<'_>) -> bool {
    matches!(
        relationship.target.relationship_type,
        RelationshipType::Array
    )
}
