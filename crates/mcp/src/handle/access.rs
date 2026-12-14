//! Resolve the same role-visible, typed call for the optional access journal.
//! Never treat client tool names or argument strings as model names.
use super::{Catalog, Decoded, HeaderMap, McpHeaders, Session, legacy, read_call};
use metadata_resolve::{Metadata, ModelPredicate, Qualified, RelationshipTarget};
use open_dds::{
    models::ModelName,
    query::{
        Aggregate, BooleanExpression as Expr, ObjectSubSelection, Operand, OrderByElement, Query,
        QueryRequest, RelationshipTarget as Target,
    },
    relationships::RelationshipName,
    types::{CustomTypeName, FieldName},
};
use plan_types::UsagesCounts;
use std::collections::BTreeSet;

type Model = Qualified<ModelName>;
type Object = Qualified<CustomTypeName>;

impl Catalog {
    pub fn access_models(
        &self,
        metadata: &Metadata,
        session: &Session,
        headers: &HeaderMap,
        body: &[u8],
    ) -> UsagesCounts {
        let role = self.role(&session.role);
        let headers = McpHeaders::find(headers);
        let read = if headers
            .method
            .is_some_and(|method| method.as_bytes() == b"tools/call")
        {
            read_call(role, &role.calls, &headers, body)
        } else if headers.legacy() {
            legacy::read_call(role, &role.calls, &headers, body)
        } else {
            return UsagesCounts::new();
        };
        let Ok(Some((_, Some((_, Ok(call)))))) = read else {
            return UsagesCounts::new();
        };
        let request = match call.as_ref() {
            Decoded::Call(c) => &c.request,
            Decoded::Queries(c) => &c.request,
            Decoded::Prebuilt(_) => return UsagesCounts::new(),
        };
        Self::query_models(metadata, request)
    }

    pub fn query_models(
        metadata: &Metadata,
        QueryRequest::V1(request): &QueryRequest,
    ) -> UsagesCounts {
        let mut models = Models {
            metadata,
            usage: UsagesCounts::new(),
        };
        for query in request.queries.values() {
            let target = match query {
                Query::Model(m) => &m.target,
                Query::ModelAggregate(m) => &m.target,
                Query::ModelGroups(m) => &m.target,
                Query::Command(c) => {
                    let name =
                        Qualified::new(c.target.subgraph.clone(), c.target.command_name.clone());
                    plan::count_command(&name, &mut models.usage);
                    if let Some(command) = metadata.commands.get(&name)
                        && let Some(object) =
                            metadata_resolve::unwrap_custom_type_name(&command.command.output_type)
                        && let Some(selection) = &c.selection
                    {
                        models.selection(object, selection.values());
                    }
                    continue;
                }
            };
            let model = Qualified::new(target.subgraph.clone(), target.model_name.clone());
            let Some(entry) = metadata.models.get(&model) else {
                continue;
            };
            plan::count_model(&model, &mut models.usage);
            let object = &entry.model.data_type;
            models.inputs(object, target.filter.as_ref(), &target.order_by);
            match query {
                Query::Model(m) => models.selection(object, m.selection.values()),
                Query::ModelAggregate(m) => models.aggregates(object, m.selection.values()),
                Query::ModelGroups(m) => {
                    models.aggregates(object, m.selection.values());
                    for open_dds::query::Dimension::Field { column, .. } in
                        m.dimensions.dimensions.values()
                    {
                        models.operand(object, column);
                    }
                }
                Query::Command(_) => {}
            }
        }
        models.usage
    }

    /// Apply the planner's effective filters to either frontend's model set.
    pub fn access_tags(metadata: &Metadata, session: &Session, usage: UsagesCounts) -> Vec<String> {
        let mut state = plan::PlanState::new();
        let mut tags = BTreeSet::new();
        for model in usage.models_used.into_iter().map(|m| m.model) {
            tags.insert(tag(&model));
            if let Ok(view) = plan::get_model(metadata, &model, &session.variables, &mut state) {
                presets(&mut tags, view.permission.argument_presets.into_values());
                for predicate in view.permission.filters {
                    permission(&mut tags, predicate);
                }
            }
        }
        for command in usage.commands_used {
            if let Ok(view) =
                plan::get_command(metadata, &command.command, &session.variables, &mut state)
            {
                presets(&mut tags, view.argument_presets.into_values());
            }
        }
        tags.into_iter().collect()
    }
}

fn presets<'a>(
    tags: &mut BTreeSet<String>,
    policies: impl Iterator<Item = authorization_rules::ArgumentPolicy<'a>>,
) {
    for policy in policies {
        if let authorization_rules::ArgumentPolicy::BooleanExpression { predicates } = policy {
            for predicate in predicates {
                permission(tags, predicate);
            }
        }
    }
}

fn tag(model: &Model) -> String {
    format!("{}:{}", model.subgraph, model.name)
}

fn permission(tags: &mut BTreeSet<String>, predicate: &ModelPredicate) {
    match predicate {
        ModelPredicate::And(list) | ModelPredicate::Or(list) => {
            for item in list {
                permission(tags, item);
            }
        }
        ModelPredicate::Not(item) => permission(tags, item),
        ModelPredicate::Relationship {
            relationship_info,
            predicate,
            ..
        } => {
            tags.insert(tag(&relationship_info.target_model_name));
            permission(tags, predicate);
        }
        ModelPredicate::UnaryFieldComparison { .. }
        | ModelPredicate::BinaryFieldComparison { .. } => {}
    }
}

// Bounded by the metadata's models. Follow typed relationship names before
// planning erases them into connector collections shared by distinct models.
struct Models<'a> {
    metadata: &'a Metadata,
    usage: UsagesCounts,
}

impl<'a> Models<'a> {
    fn field(&self, object: &Object, name: &FieldName) -> Option<&'a Object> {
        let field = self
            .metadata
            .object_types
            .get(object)?
            .object_type
            .fields
            .get(name)?;
        metadata_resolve::unwrap_custom_type_name(&field.field_type)
    }

    fn related(&mut self, object: &Object, name: &RelationshipName) -> Option<&'a Object> {
        let object = self.metadata.object_types.get(object)?;
        match &object.relationship_fields.get(name)?.target {
            RelationshipTarget::Model(target) => {
                plan::count_model(&target.model_name, &mut self.usage);
                Some(&target.target_typename)
            }
            RelationshipTarget::Command(target) => {
                plan::count_command(&target.command_name, &mut self.usage);
                metadata_resolve::unwrap_custom_type_name(&target.target_type)
            }
        }
    }

    fn target(&mut self, object: &Object, target: &Target) -> Option<&'a Object> {
        let next = self.related(object, &target.relationship_name)?;
        self.inputs(next, target.filter.as_ref(), &target.order_by);
        Some(next)
    }

    fn selection<'b>(
        &mut self,
        object: &'a Object,
        fields: impl Iterator<Item = &'b ObjectSubSelection>,
    ) {
        for field in fields {
            match field {
                ObjectSubSelection::Relationship(rel) => {
                    if let Some(next) = self.target(object, &rel.target)
                        && let Some(fields) = &rel.selection
                    {
                        self.selection(next, fields.values());
                    }
                }
                ObjectSubSelection::RelationshipAggregate(rel) => {
                    if let Some(next) = self.target(object, &rel.target) {
                        self.aggregates(next, rel.selection.values());
                    }
                }
                ObjectSubSelection::Field(f) => {
                    if let Some(fields) = &f.selection
                        && let Some(next) = self.field(object, &f.target.field_name)
                    {
                        self.selection(next, fields.values());
                    }
                }
            }
        }
    }

    fn aggregates<'b>(&mut self, object: &'a Object, values: impl Iterator<Item = &'b Aggregate>) {
        for operand in values.filter_map(|a| a.operand.as_ref()) {
            self.operand(object, operand);
        }
    }

    fn inputs(&mut self, object: &'a Object, filter: Option<&Expr>, order: &[OrderByElement]) {
        for item in order {
            self.operand(object, &item.operand);
        }
        if let Some(expr) = filter {
            self.filter(object, expr);
        }
    }

    fn operand(&mut self, object: &'a Object, operand: &Operand) -> Option<&'a Object> {
        let (next, nested) = match operand {
            Operand::Field(f) => (
                self.field(object, &f.target.field_name)?,
                f.nested.as_deref(),
            ),
            Operand::Relationship(r) => (self.target(object, &r.target)?, r.nested.as_deref()),
            Operand::RelationshipAggregate(r) => (
                self.target(object, &r.target)?,
                r.aggregate.operand.as_ref(),
            ),
        };
        match nested {
            Some(op) => self.operand(next, op),
            None => Some(next),
        }
    }

    fn filter(&mut self, object: &'a Object, expr: &Expr) {
        match expr {
            Expr::And(items) | Expr::Or(items) => {
                for e in items {
                    self.filter(object, e);
                }
            }
            Expr::Not(e) => self.filter(object, e),
            Expr::IsNull(op) | Expr::Comparison { operand: op, .. } => {
                self.operand(object, op);
            }
            Expr::Relationship {
                operand,
                relationship_name,
                predicate,
            } => {
                let source = match operand {
                    Some(op) => self.operand(object, op),
                    None => Some(object),
                };
                if let Some(next) =
                    source.and_then(|source| self.related(source, relationship_name))
                {
                    self.filter(next, predicate);
                }
            }
            Expr::Exists {
                operand,
                field_name,
                predicate,
            } => {
                let source = match operand {
                    Some(op) => self.operand(object, op),
                    None => Some(object),
                };
                if let Some(next) = source.and_then(|source| self.field(source, field_name)) {
                    self.filter(next, predicate);
                }
            }
        }
    }
}
