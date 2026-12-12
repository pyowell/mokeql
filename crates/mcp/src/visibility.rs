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
use crate::settings::{Guidance, Link};
use crate::tools::{FieldSet, Limits};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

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
    pub warnings: Vec<crate::Warning>,
    pub guarded: bool,
    pub glossaries: BTreeMap<String, Vec<Arc<Entry>>>,
    pub override_index: Option<usize>,
}

/// A model the role may select from, with what of it the role sees.
pub(crate) struct ModelView<'m> {
    pub model: &'m ModelWithPermissions,
    pub limits: Arc<Limits>,
    pub context: Option<Arc<Filtered>>,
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
    pub context: Option<Arc<Filtered>>,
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

impl McpSettings {
    /// Bare resource names must identify one selectable model in each catalog.
    pub fn ambiguous_models<'m>(
        &self,
        metadata: &'m Metadata,
        role: &Role,
    ) -> Vec<&'m Qualified<ModelName>> {
        let mut first = HashMap::new();
        let mut collisions = Vec::new();
        for (model, _, _) in selectable_models(metadata, role, self).0 {
            let key = &model.model.name;
            if let Some(other) = first.insert(&key.name, key) {
                collisions.extend([other, key]);
            }
        }
        collisions
    }
}

/// Everything `role` sees on MCP, from its [`selectable_models`]. With
/// [`selectable_models`], the one place these rules live.
pub(crate) fn role_view<'m>(
    metadata: &'m Metadata,
    role: &Role,
    selectable: Selectable<'m>,
    settings: &McpSettings,
    override_index: Option<usize>,
    context_types: &std::cell::OnceCell<ContextTypes<'m>>,
) -> RoleView<'m> {
    let selectable = selectable.0;
    let index: HashMap<&Qualified<ModelName>, usize> = selectable
        .iter()
        .enumerate()
        .map(|(i, (model, _, _))| (&model.model.name, i))
        .collect();

    let defaults = Arc::new(Limits {
        default_limit: settings.default_limit,
        max_limit: settings.max_limit,
        required_filters: FieldSet::default(),
    });
    let models = selectable
        .iter()
        .map(|&(model, source, object_type)| {
            model_view(
                metadata,
                role,
                model,
                source,
                object_type,
                &index,
                defaults.clone(),
            )
        })
        .collect();

    let functions = metadata
        .commands
        .values()
        .filter(|command| !settings.excluded_commands.contains(&command.command.name))
        .filter_map(|command| function_view(metadata, role, command))
        .collect();

    let mut view = RoleView {
        models,
        functions,
        override_index,
        warnings: Vec::new(),
        guarded: false,
        glossaries: BTreeMap::new(),
    };
    if !settings.context.is_empty() {
        let bound = context_types.get_or_init(|| context_types_for(metadata));
        view.apply_context(metadata, role, settings, &index, bound);
    }
    view
}

fn model_view<'m>(
    metadata: &'m Metadata,
    role: &Role,
    model: &'m ModelWithPermissions,
    source: &'m ModelSource,
    object_type: &'m ObjectTypeWithRelationships,
    selectable: &HashMap<&Qualified<ModelName>, usize>,
    limits: Arc<Limits>,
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
        limits,
        context: None,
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
        context: None,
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

/// Only visible input reaches the renderers. This also serves as the exact
/// context part of the build cache key, shared by reference with the card.
#[derive(Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Filtered {
    pub guarded: bool,
    pub summary: String,
    pub lines: Vec<String>,
    pub arguments: BTreeMap<ArgumentName, String>,
    pub fields: BTreeMap<FieldName, String>,
    pub relationships: BTreeMap<RelationshipName, String>,
    pub terms: Vec<Arc<Entry>>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    pub term: String,
    pub definition: String,
    pub targets: Vec<String>,
}

pub(crate) fn description<'a>(
    base: Option<&'a str>,
    note: Option<&'a str>,
) -> Option<std::borrow::Cow<'a, str>> {
    match (base, note.filter(|s| !s.is_empty())) {
        (Some(a), Some(b)) => Some(format!("{a} {b}").into()),
        (a, b) => a.or(b).map(Into::into),
    }
}

impl RoleView<'_> {
    fn apply_context(
        &mut self,
        metadata: &Metadata,
        role: &Role,
        settings: &McpSettings,
        index: &HashMap<&Qualified<ModelName>, usize>,
        bound: &ContextTypes<'_>,
    ) {
        let data = &settings.context;
        let functions = self
            .functions
            .iter()
            .map(|f| &f.command.command.name)
            .collect::<HashSet<_>>();
        let types = self
            .models
            .iter()
            .map(|m| &m.model.model.data_type)
            .chain(
                self.functions
                    .iter()
                    .filter_map(|f| object_type_name(&f.command.command.output_type)),
            )
            .collect::<HashSet<_>>();
        let mut screen = Screen {
            hidden: hidden_names(metadata, self, bound, &functions),
            word: String::new(),
            role,
            warnings: Vec::new(),
        };
        let visible = |links: &[Link]| {
            links.iter().all(|(target, field)| {
                index.get(target).is_some_and(|i| {
                    field
                        .as_ref()
                        .is_none_or(|f| self.models[*i].fields.iter().any(|item| item.name == f))
                })
            })
        };
        let mut related: HashMap<usize, Vec<Arc<Entry>>> = HashMap::new();
        // Bound text before it enters a shared key. Report a cut once per
        // affected resource or command without retaining the original text.
        let cut = std::cell::Cell::new(false);
        let clipped = |text: &str| {
            let value = crate::names::cut(text, settings.max_description_chars);
            if matches!(value, std::borrow::Cow::Owned(_)) {
                cut.set(true);
            }
            value.into_owned()
        };
        for (n, (name, terms)) in data.glossaries.iter().enumerate() {
            if !screen.allows(name, || format!("glossary {n} name")) {
                continue;
            }
            for (i, term) in terms.iter().enumerate() {
                if !visible(&term.links) {
                    continue;
                }
                let title =
                    screen.allows(&term.term, || format!("glossary {name} terms[{i}].term"));
                let definition = screen.allows(&term.definition, || {
                    format!("glossary {name} terms[{i}].definition")
                });
                if !title || !definition {
                    continue;
                }
                let entry = Arc::new(Entry {
                    term: clipped(&term.term),
                    definition: clipped(&term.definition),
                    targets: term
                        .links
                        .iter()
                        .map(|(model, field)| {
                            field.as_ref().map_or_else(
                                || model.name.to_string(),
                                |f| format!("{}.{f}", model.name),
                            )
                        })
                        .collect(),
                });
                self.glossaries
                    .entry(name.clone())
                    .or_default()
                    .push(entry.clone());
                for (target, _) in &term.links {
                    let entries = related.entry(index[target]).or_default();
                    if !entries.last().is_some_and(|last| Arc::ptr_eq(last, &entry)) {
                        entries.push(entry.clone());
                    }
                }
            }
            if cut.replace(false) {
                self.warnings.push(crate::Warning::ResourceDescriptionCut {
                    resource: format!("mokeql://glossary/{name}"),
                    what: "term or definition".into(),
                });
            }
        }
        let guidance = |screen: &mut Screen<'_>, g: &Guidance, include_summary: bool| {
            let mut lines = Vec::new();
            for (key, label, text) in [
                (
                    "summary",
                    "",
                    g.summary.as_ref().filter(|_| include_summary),
                ),
                ("whenToUse", "Use when: ", g.when_to_use.as_ref()),
                ("whenNotToUse", "Avoid when: ", g.when_not_to_use.as_ref()),
            ] {
                if let Some(s) =
                    text.filter(|s| screen.allows(s, || format!("{}.{key}", g.location)))
                {
                    lines.push(format!("{label}{}", clipped(s)));
                }
            }
            for (i, rule) in g.business_rules.iter().enumerate() {
                if screen.allows(rule, || format!("{}.businessRules[{i}]", g.location)) {
                    lines.push(format!("Rule: {}", clipped(rule)));
                }
            }
            for (i, doc) in g.documents.iter().enumerate() {
                if visible(&doc.scope.models)
                    && doc.scope.commands.iter().all(|key| functions.contains(key))
                    && doc.scope.types.iter().all(|key| types.contains(key))
                    && doc.scope.relationships.iter().all(|(ty, name)| {
                        self.models.iter().any(|m| {
                            &m.model.model.data_type == ty
                                && m.relationships.iter().any(|r| r.name == name)
                        })
                    })
                {
                    let location = |key| format!("{}.outsideDocs[{i}].{key}", g.location);
                    let title = screen.allows(&doc.title, || location("title"));
                    let url = screen.allows(&doc.url, || location("url"));
                    let description = doc
                        .description
                        .as_deref()
                        .is_none_or(|s| screen.allows(s, || location("description")));
                    if !title || !url || !description {
                        continue;
                    }
                    let detail = doc
                        .description
                        .as_deref()
                        .map_or_else(String::new, |s| format!(" — {}", clipped(s)));
                    lines.push(format!("{}: {}{detail}", clipped(&doc.title), doc.url));
                }
            }
            lines
        };
        let annotate = |screen: &mut Screen<'_>,
                        filtered: &mut Filtered,
                        g: &Guidance,
                        args: &[ArgumentView<'_>],
                        fields: &[VisibleField<'_>]| {
            if let Some(s) = g
                .summary
                .as_deref()
                .filter(|s| screen.allows(s, || format!("{}.summary", g.location)))
            {
                if !filtered.summary.is_empty() {
                    filtered.summary.push(' ');
                }
                filtered.summary.push_str(&clipped(s));
            }
            filtered.lines.extend(guidance(screen, g, false));
            for arg in args {
                if let Some(text) = g.arguments.get(arg.name).filter(|s| {
                    screen.allows(s, || format!("{}.arguments.{}", g.location, arg.name))
                }) {
                    filtered.arguments.insert(arg.name.clone(), clipped(text));
                }
            }
            for field in fields {
                if let Some(text) = g.fields.get(field.name).filter(|s| {
                    screen.allows(s, || format!("{}.fields.{}", g.location, field.name))
                }) {
                    filtered
                        .fields
                        .entry(field.name.clone())
                        .or_insert_with(|| clipped(text));
                }
            }
        };
        let mut contexts = Vec::with_capacity(self.models.len());
        for (i, model) in self.models.iter().enumerate() {
            let mut filtered = Filtered {
                terms: related.remove(&i).unwrap_or_default(),
                ..Filtered::default()
            };
            let ty = &model.model.model.data_type;
            for g in [data.models.get(&model.model.model.name), data.types.get(ty)]
                .into_iter()
                .flatten()
            {
                annotate(
                    &mut screen,
                    &mut filtered,
                    g,
                    &model.arguments,
                    &model.fields,
                );
            }
            for relationship in &model.relationships {
                if let Some(g) = data
                    .relationships
                    .get(&(ty.clone(), relationship.name.clone()))
                {
                    let text = guidance(&mut screen, g, true).join(" ");
                    if !text.is_empty() {
                        filtered
                            .relationships
                            .insert(relationship.name.clone(), text);
                    }
                }
            }
            if cut.replace(false) {
                self.warnings.push(crate::Warning::ResourceDescriptionCut {
                    resource: format!("mokeql://context/{}", model.model.model.name.name),
                    what: "context description".into(),
                });
            }
            contexts.push(filtered);
        }
        for function in &mut self.functions {
            let command = &function.command.command;
            let mut filtered = Filtered::default();
            for g in [
                data.commands.get(&command.name),
                object_type_name(&command.output_type).and_then(|ty| data.types.get(ty)),
            ]
            .into_iter()
            .flatten()
            {
                annotate(
                    &mut screen,
                    &mut filtered,
                    g,
                    &function.arguments,
                    function.output_fields.as_deref().unwrap_or_default(),
                );
            }
            for line in filtered.lines.drain(..) {
                if !filtered.summary.is_empty() {
                    filtered.summary.push(' ');
                }
                filtered.summary.push_str(&line);
            }
            if cut.replace(false) {
                self.warnings.push(crate::Warning::DescriptionCut {
                    tool: command.name.name.to_string(),
                    what: "function context".into(),
                });
            }
            if filtered != Filtered::default() {
                function.context = Some(Arc::new(filtered));
            }
        }
        for (model, mut context) in self.models.iter_mut().zip(contexts) {
            if let Some(g) = data.models.get(&model.model.model.name)
                && (g.max_rows.is_some() || !g.required.is_empty())
            {
                self.guarded = true;
                context.guarded = true;
                let limits = Arc::make_mut(&mut model.limits);
                if let Some(max) = g.max_rows {
                    limits.max_limit = limits.max_limit.min(max);
                    limits.default_limit = limits.default_limit.min(limits.max_limit);
                }
                for field in &g.required {
                    // Startup rejects unsatisfiable rules. Keep even a malformed
                    // programmatic rule unsatisfiable, never drop it.
                    let index = model
                        .fields
                        .iter()
                        .position(|f| f.name == field)
                        .unwrap_or(model.fields.len());
                    limits.required_filters.insert(index);
                }
            }
            if context != Filtered::default() {
                model.context = Some(Arc::new(context));
            }
        }
        self.warnings.extend(screen.warnings);
    }
}

/// Screen only new, otherwise visible prose. Reuse a scratch buffer for
/// ASCII folding and never copy the withheld text into diagnostics.
struct Screen<'a> {
    hidden: HashSet<String>,
    word: String,
    role: &'a Role,
    warnings: Vec<crate::Warning>,
}

impl Screen<'_> {
    fn allows(&mut self, text: &str, location: impl FnOnce() -> String) -> bool {
        if self.hidden.is_empty() {
            return true;
        }
        for token in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if token.is_empty() {
                continue;
            }
            self.word.clear();
            self.word.push_str(token);
            self.word.make_ascii_lowercase();
            if self.hidden.contains(&self.word) {
                self.warnings.push(crate::Warning::ContextWithheld {
                    role: self.role.clone(),
                    location: location(),
                });
                return false;
            }
        }
        true
    }
}

pub(crate) type ContextTypes<'m> = HashSet<&'m Qualified<CustomTypeName>>;

fn context_types_for(metadata: &Metadata) -> ContextTypes<'_> {
    // Nested types and procedure-only results never supply MCP columns.
    // Only screen types bound to models or read-only functions.
    metadata
        .models
        .values()
        .filter(|m| m.model.source.is_some())
        .map(|m| &m.model.data_type)
        .chain(
            metadata
                .commands
                .values()
                .filter(|c| {
                    c.command
                        .source
                        .as_deref()
                        .is_some_and(|src| matches!(src.source, DataConnectorCommand::Function(_)))
                })
                .filter_map(|c| object_type_name(&c.command.output_type)),
        )
        .collect()
}

/// Decide visibility by qualified identity first. A visible name on one
/// object must never remove a hidden name on another from the prose filter.
fn hidden_names(
    metadata: &Metadata,
    view: &RoleView<'_>,
    bound: &ContextTypes<'_>,
    commands: &HashSet<&Qualified<open_dds::commands::CommandName>>,
) -> HashSet<String> {
    let models = view
        .models
        .iter()
        .map(|m| &m.model.model.name)
        .collect::<HashSet<_>>();
    let mut fields = HashMap::new();
    let mut relationships = HashSet::new();
    for model in &view.models {
        let ty = &model.model.model.data_type;
        fields.insert(ty, model.fields.as_slice());
        relationships.extend(model.relationships.iter().map(|r| (ty, r.name)));
    }
    for function in &view.functions {
        if let Some(ty) = object_type_name(&function.command.command.output_type)
            && let Some(output) = function.output_fields.as_deref()
        {
            fields.insert(ty, output);
        }
    }
    let mut hidden = HashSet::new();
    for model in metadata.models.keys().filter(|key| !models.contains(*key)) {
        hidden.insert(model.name.as_str().to_ascii_lowercase());
    }
    for command in metadata
        .commands
        .keys()
        .filter(|key| !commands.contains(*key))
    {
        hidden.insert(command.name.as_str().to_ascii_lowercase());
    }
    for &ty in bound {
        let Some(object) = metadata.object_types.get(ty) else {
            continue;
        };
        let visible = fields.get(ty);
        if visible.is_none() {
            hidden.insert(ty.name.0.as_str().to_ascii_lowercase());
        }
        for field in object.object_type.fields.keys() {
            if !visible.is_some_and(|list| list.iter().any(|f| f.name == field)) {
                hidden.insert(field.as_str().to_ascii_lowercase());
            }
        }
        for rel in object.relationship_fields.keys() {
            if !relationships.contains(&(ty, rel)) {
                hidden.insert(rel.as_str().to_ascii_lowercase());
            }
        }
    }
    for model in &view.models {
        for name in model.model.model.arguments.keys() {
            if !model.arguments.iter().any(|a| a.name == name) {
                hidden.insert(name.as_str().to_ascii_lowercase());
            }
        }
    }
    for function in &view.functions {
        for name in function.command.command.arguments.keys() {
            if !function.arguments.iter().any(|a| a.name == name) {
                hidden.insert(name.as_str().to_ascii_lowercase());
            }
        }
    }
    hidden
}
