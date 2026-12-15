//! Prove that a permission depending on a collection cannot open on empty input.
use super::{Provider, Review};
use metadata_resolve::{
    Metadata, ModelAuthorizationRule, ModelPredicate as Predicate, QualifiedBaseType,
    QualifiedTypeName, TypeMapping, ValueExpression,
};

type Mappings =
    super::BTreeMap<metadata_resolve::Qualified<open_dds::types::CustomTypeName>, TypeMapping>;

/// The reviewer names the permission that must be present, independently of
/// the candidate. A source returning the right rows cannot prove this.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Visibility {
    role: String,
    model: String,
    field: String,
    session_variable: String,
}

impl Visibility {
    pub(super) fn check(&self, metadata: &Metadata, provider: &Provider) -> Review<()> {
        let role = open_dds::permissions::Role::new(&self.role);
        let (_, model) = metadata
            .models
            .iter()
            .find(|(name, _)| format!("{}:{}", name.subgraph, name.name) == self.model)
            .ok_or("visibility mismatch")?;
        let select = model
            .permissions
            .by_role
            .get(&role)
            .and_then(|permission| permission.select.as_ref());
        if let Some(metadata_resolve::FilterPermission::Filter(predicate)) =
            select.map(|s| &s.filter)
            && let Predicate::BinaryFieldComparison {
                field,
                column_path,
                value: ValueExpression::SessionVariable(v),
                ..
            } = predicate.as_ref()
            && column_path.is_empty()
            && field.as_str() == self.field
            && v.name.to_string() == self.session_variable
            && on_empty(
                predicate,
                provider,
                model.model.source.as_ref().map(|s| &s.type_mappings),
            )? == Empty::NoMatch
        {
            return Ok(());
        }
        Err("visibility mismatch")
    }
}

pub(super) fn validate(metadata: &Metadata, provider: &Provider) -> Review<()> {
    for command in metadata.commands.values() {
        let mappings = command.command.source.as_ref().map(|s| &s.type_mappings);
        for rule in &command.permissions.authorization_rules {
            if let metadata_resolve::CommandAuthorizationRule::ArgumentAuthPredicate {
                predicate,
                ..
            } = rule
                && on_empty(predicate, provider, mappings)? == Empty::MayMatch
            {
                return Err("filter overbroad");
            }
        }
    }
    for model in metadata.models.values() {
        let mappings = model.model.source.as_ref().map(|s| &s.type_mappings);
        // Role-based filters are also lowered to authorization rules.
        for rule in &model.permissions.authorization_rules {
            if let ModelAuthorizationRule::Filter { predicate, .. }
            | ModelAuthorizationRule::ArgumentAuthPredicate { predicate, .. } = rule
                && on_empty(predicate, provider, mappings)? == Empty::MayMatch
            {
                return Err("filter overbroad");
            }
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Empty {
    Independent,
    NoMatch,
    MayMatch,
}

fn on_empty(
    predicate: &Predicate,
    provider: &Provider,
    mappings: Option<&Mappings>,
) -> Review<Empty> {
    match predicate {
        Predicate::BinaryFieldComparison {
            field_parent_type,
            field,
            operator,
            argument_type,
            value: ValueExpression::SessionVariable(variable),
            ..
        } => {
            let Some(item) = provider
                .mapping
                .iter()
                .find(|m| m.session_variable == variable.name)
            else {
                return Ok(Empty::Independent);
            };
            let scalar = match (&argument_type.underlying_type, item.collect) {
                (QualifiedBaseType::List(element), true) => &element.underlying_type,
                (ty, false) => ty,
                _ => return Err("filter type mismatch"),
            };
            if scalar != &QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(item.scalar)) {
                return Err("filter type mismatch");
            }
            if !item.collect {
                return Ok(Empty::Independent);
            }
            // Both NDC In and custom operators lower to Custom in a predicate.
            // Only the connector's resolved field mapping identifies In.
            let membership = mappings
                .and_then(|types| types.get(field_parent_type))
                .and_then(|TypeMapping::Object { field_mappings, .. }| field_mappings.get(field))
                .and_then(|mapping| mapping.comparison_operators.as_ref())
                .and_then(|operators| operators.in_operator.as_ref());
            Ok(
                if membership == Some(&operator.data_connector_operator_name) {
                    Empty::NoMatch
                } else {
                    Empty::MayMatch
                },
            )
        }
        Predicate::Relationship {
            relationship_info,
            predicate,
            ..
        } => on_empty(
            predicate,
            provider,
            Some(&relationship_info.target_source.model.type_mappings),
        ),
        Predicate::Not(child) => Ok(match on_empty(child, provider, mappings)? {
            Empty::Independent => Empty::Independent,
            _ => Empty::MayMatch,
        }),
        Predicate::And(children) | Predicate::Or(children) => {
            let mut uses_collection = false;
            let mut closed = 0;
            for child in children {
                let effect = on_empty(child, provider, mappings)?;
                uses_collection |= effect != Empty::Independent;
                closed += usize::from(effect == Empty::NoMatch);
            }
            Ok(if !uses_collection {
                Empty::Independent
            } else if matches!(predicate, Predicate::And(_)) && closed > 0
                || closed == children.len()
            {
                Empty::NoMatch
            } else {
                Empty::MayMatch
            })
        }
        _ => Ok(Empty::Independent),
    }
}
