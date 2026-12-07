//! Warns when permissions read a session variable with upstream's prefix.
//!
//! Clients send `x-mokeql-*` session variables (ADR 0003), so a permission
//! that reads one spelled the upstream way silently never sees the value a
//! client meant for it. The metadata build keeps going and warns, once per
//! object, role and variable, naming all three; the metadata converter
//! (ADR 0011) rewrites such metadata. Spec 08, "Phase A", last bullet.
//!
//! The walk reads the unresolved OpenDD permissions, every kind and both
//! forms: role-based permissions and authorization rules, whose conditions
//! may read session variables too. The permission, predicate, condition and
//! value types are destructured in full, so a field or variant upstream adds
//! to one fails to compile here until the walk covers it.

use std::fmt::{self, Display};

use mokeql_brand::{NAME_PREFIX, UPSTREAM_NAME_PREFIX};
use open_dds::accessor::MetadataAccessor;
use open_dds::authorization::{
    Allow, AllowRelationalOperations, CommandAuthorizationRule, Comparison, Condition, Deny,
    DenyRelationalOperations, Fields, Filter, InputTypeFieldPreset, ModelAuthorizationRule,
    PresetArgument, TypeAuthorizationRule, ViewAuthorizationRule,
};
use open_dds::commands::CommandName;
use open_dds::models::ModelName;
use open_dds::permissions::{
    ArgumentPreset, CommandPermission, CommandPermissionOperand, FieldComparisonPredicate,
    FieldIsNullPredicate, FieldPreset, ModelPermission, ModelPermissionOperand, ModelPredicate,
    NestedFieldPredicate, RelationshipPredicate, Role, SelectPermission, TypeInputPermission,
    TypePermission, TypePermissionOperand, ValueExpression, ValueExpressionOrPredicate,
    ViewPermissionOperand, ViewPermissions,
};
use open_dds::session_variables::SessionVariableName;
use open_dds::types::CustomTypeName;
use open_dds::views::ViewName;

use crate::Qualified;

/// The object a permission belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionsOf {
    Model(Qualified<ModelName>),
    Type(Qualified<CustomTypeName>),
    Command(Qualified<CommandName>),
    View(Qualified<ViewName>),
}

impl Display for PermissionsOf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PermissionsOf::Model(name) => write!(f, "model {name}"),
            PermissionsOf::Type(name) => write!(f, "type {name}"),
            PermissionsOf::Command(name) => write!(f, "command {name}"),
            PermissionsOf::View(name) => write!(f, "view {name}"),
        }
    }
}

/// A permission reads a session variable with upstream's prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldSessionVariable {
    pub permissions_of: PermissionsOf,
    /// The role of a role-based permission; `None` for authorization rules,
    /// which name no role.
    pub role: Option<Role>,
    pub variable: SessionVariableName,
}

impl Display for OldSessionVariable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            permissions_of,
            role,
            variable,
        } = self;
        write!(f, "Permissions of {permissions_of} ")?;
        match role {
            Some(role) => write!(f, "for role {role}")?,
            None => write!(f, "in an authorization rule")?,
        }
        let variable = variable.to_string();
        // The prefix is ASCII, and `has_old_prefix` checked it is there.
        let rest = variable.get(UPSTREAM_NAME_PREFIX.len()..).unwrap_or("");
        write!(
            f,
            " read the session variable \"{variable}\", but clients send \
             {NAME_PREFIX}* session variables, so it never gets a value from them. \
             Rename it \"{NAME_PREFIX}{rest}\"."
        )
    }
}

impl std::error::Error for OldSessionVariable {}

/// Every permission that reads a session variable with upstream's prefix, once
/// per object, role and variable, in metadata order.
pub fn resolve(metadata_accessor: &MetadataAccessor) -> Vec<OldSessionVariable> {
    let mut warnings = Vec::new();

    for permissions in &metadata_accessor.model_permissions {
        let owner = PermissionsOf::Model(Qualified::new(
            permissions.subgraph.clone(),
            permissions.object.model_name.value.clone(),
        ));
        match &permissions.object.permissions {
            ModelPermissionOperand::RoleBased(by_role) => {
                for permission in by_role {
                    let mut variables = Variables::default();
                    model_permission(permission, &mut variables);
                    variables.warn(&owner, Some(&permission.role.value), &mut warnings);
                }
            }
            ModelPermissionOperand::RulesBased(rules) => {
                let mut variables = Variables::default();
                for rule in rules {
                    model_rule(rule, &mut variables);
                }
                variables.warn(&owner, None, &mut warnings);
            }
        }
    }

    for permissions in &metadata_accessor.type_permissions {
        let owner = PermissionsOf::Type(Qualified::new(
            permissions.subgraph.clone(),
            permissions.object.type_name.clone(),
        ));
        match &permissions.object.permissions {
            TypePermissionOperand::RoleBased(by_role) => {
                for permission in by_role {
                    let mut variables = Variables::default();
                    type_permission(permission, &mut variables);
                    variables.warn(&owner, Some(&permission.role), &mut warnings);
                }
            }
            TypePermissionOperand::RulesBased(rules) => {
                let mut variables = Variables::default();
                for rule in rules {
                    type_rule(rule, &mut variables);
                }
                variables.warn(&owner, None, &mut warnings);
            }
        }
    }

    for permissions in &metadata_accessor.command_permissions {
        let owner = PermissionsOf::Command(Qualified::new(
            permissions.subgraph.clone(),
            permissions.object.command_name.clone(),
        ));
        match &permissions.object.permissions {
            CommandPermissionOperand::RoleBased(by_role) => {
                for permission in by_role {
                    let mut variables = Variables::default();
                    command_permission(permission, &mut variables);
                    variables.warn(&owner, Some(&permission.role), &mut warnings);
                }
            }
            CommandPermissionOperand::RulesBased(rules) => {
                let mut variables = Variables::default();
                for rule in rules {
                    command_rule(rule, &mut variables);
                }
                variables.warn(&owner, None, &mut warnings);
            }
        }
    }

    for permissions in &metadata_accessor.view_permissions {
        let ViewPermissions::V1(view_permissions) = &permissions.object;
        let owner = PermissionsOf::View(Qualified::new(
            permissions.subgraph.clone(),
            view_permissions.view_name.clone(),
        ));
        match &view_permissions.permissions {
            // Role-based view permissions hold a role and a flag, no values.
            ViewPermissionOperand::RoleBased(_) => {}
            ViewPermissionOperand::RulesBased(rules) => {
                let mut variables = Variables::default();
                for rule in rules {
                    view_rule(rule, &mut variables);
                }
                variables.warn(&owner, None, &mut warnings);
            }
        }
    }

    warnings
}

/// The distinct session variables with upstream's prefix one permission reads,
/// in the order it reads them. A permission reads few, so a `Vec` beats a set.
#[derive(Default)]
struct Variables(Vec<SessionVariableName>);

impl Variables {
    fn read(&mut self, variable: &SessionVariableName) {
        if has_old_prefix(variable) && !self.0.contains(variable) {
            self.0.push(variable.clone());
        }
    }

    fn warn(
        self,
        owner: &PermissionsOf,
        role: Option<&Role>,
        warnings: &mut Vec<OldSessionVariable>,
    ) {
        warnings.extend(self.0.into_iter().map(|variable| OldSessionVariable {
            permissions_of: owner.clone(),
            role: role.cloned(),
            variable,
        }));
    }
}

/// Whether a name starts with upstream's prefix, in any case: metadata keeps
/// the case it is written in, and header names reach the engine lower case.
fn has_old_prefix(variable: &SessionVariableName) -> bool {
    let name = variable.to_string();
    name.as_bytes()
        .get(..UPSTREAM_NAME_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(UPSTREAM_NAME_PREFIX.as_bytes()))
}

fn model_permission(permission: &ModelPermission, variables: &mut Variables) {
    // The relational permissions hold no values yet.
    let ModelPermission {
        role: _,
        select,
        relational_insert: _,
        relational_update: _,
        relational_delete: _,
    } = permission;
    if let Some(SelectPermission {
        filter,
        argument_presets,
        allow_subscriptions: _,
    }) = select
    {
        if let Some(filter) = filter.as_option_ref() {
            predicate(filter, variables);
        }
        for preset in argument_presets {
            argument_preset(preset, variables);
        }
    }
}

fn type_permission(permission: &TypePermission, variables: &mut Variables) {
    // Output permissions list fields only.
    let TypePermission {
        role: _,
        output: _,
        input,
    } = permission;
    if let Some(TypeInputPermission { field_presets }) = input {
        for FieldPreset { field: _, value } in field_presets {
            value_expression(value, variables);
        }
    }
}

fn command_permission(permission: &CommandPermission, variables: &mut Variables) {
    let CommandPermission {
        role: _,
        allow_execution: _,
        argument_presets,
    } = permission;
    for preset in argument_presets {
        argument_preset(preset, variables);
    }
}

fn argument_preset(preset: &ArgumentPreset, variables: &mut Variables) {
    let ArgumentPreset { argument: _, value } = preset;
    value_expression_or_predicate(&value.value, variables);
}

fn model_rule(rule: &ModelAuthorizationRule, variables: &mut Variables) {
    match rule {
        ModelAuthorizationRule::Allow(Allow { condition: c })
        | ModelAuthorizationRule::AllowRelationalOperations(AllowRelationalOperations {
            condition: c,
            operations: _,
        }) => optional_condition(c.as_ref(), variables),
        ModelAuthorizationRule::Deny(Deny { condition: c })
        | ModelAuthorizationRule::DenyRelationalOperations(DenyRelationalOperations {
            condition: c,
            operations: _,
        }) => condition(c, variables),
        ModelAuthorizationRule::PresetArgument(preset) => preset_argument(preset, variables),
        ModelAuthorizationRule::Filter(Filter {
            condition: c,
            predicate: p,
        }) => {
            optional_condition(c.as_ref(), variables);
            predicate(p, variables);
        }
    }
}

fn type_rule(rule: &TypeAuthorizationRule, variables: &mut Variables) {
    match rule {
        TypeAuthorizationRule::AllowFields(Fields {
            fields: _,
            condition: c,
        })
        | TypeAuthorizationRule::DenyFields(Fields {
            fields: _,
            condition: c,
        }) => optional_condition(c.as_ref(), variables),
        TypeAuthorizationRule::FieldPreset(InputTypeFieldPreset {
            condition: c,
            field_name: _,
            value,
        }) => {
            optional_condition(c.as_ref(), variables);
            value_expression(value, variables);
        }
    }
}

fn command_rule(rule: &CommandAuthorizationRule, variables: &mut Variables) {
    match rule {
        CommandAuthorizationRule::Allow(Allow { condition: c }) => {
            optional_condition(c.as_ref(), variables);
        }
        CommandAuthorizationRule::Deny(Deny { condition: c }) => condition(c, variables),
        CommandAuthorizationRule::PresetArgument(preset) => preset_argument(preset, variables),
    }
}

fn view_rule(rule: &ViewAuthorizationRule, variables: &mut Variables) {
    match rule {
        ViewAuthorizationRule::Allow(Allow { condition: c }) => {
            optional_condition(c.as_ref(), variables);
        }
        ViewAuthorizationRule::Deny(Deny { condition: c }) => condition(c, variables),
    }
}

fn preset_argument(preset: &PresetArgument, variables: &mut Variables) {
    let PresetArgument {
        argument_name: _,
        condition: c,
        value,
    } = preset;
    optional_condition(c.as_ref(), variables);
    value_expression_or_predicate(&value.value, variables);
}

fn optional_condition(c: Option<&Condition>, variables: &mut Variables) {
    if let Some(c) = c {
        condition(c, variables);
    }
}

fn condition(c: &Condition, variables: &mut Variables) {
    match c {
        Condition::And(conditions) | Condition::Or(conditions) => {
            for c in conditions {
                condition(c, variables);
            }
        }
        Condition::Not(c) => condition(c, variables),
        Condition::Equal(comparison)
        | Condition::Contains(comparison)
        | Condition::GreaterThan(comparison)
        | Condition::LessThan(comparison)
        | Condition::GreaterThanOrEqual(comparison)
        | Condition::LessThanOrEqual(comparison) => {
            let Comparison { left, right } = comparison;
            value_expression(left, variables);
            value_expression(right, variables);
        }
        Condition::IsNull(value) => value_expression(value, variables),
    }
}

fn predicate(p: &ModelPredicate, variables: &mut Variables) {
    match p {
        ModelPredicate::FieldComparison(FieldComparisonPredicate {
            field: _,
            operator: _,
            value,
        }) => value_expression(value, variables),
        ModelPredicate::FieldIsNull(FieldIsNullPredicate { field: _ }) => {}
        ModelPredicate::NestedField(NestedFieldPredicate {
            field_name: _,
            predicate: p,
        })
        | ModelPredicate::Not(p) => predicate(p, variables),
        ModelPredicate::Relationship(RelationshipPredicate {
            name: _,
            predicate: p,
        }) => {
            if let Some(p) = p {
                predicate(p, variables);
            }
        }
        ModelPredicate::And(predicates) | ModelPredicate::Or(predicates) => {
            for p in predicates {
                predicate(p, variables);
            }
        }
    }
}

fn value_expression(value: &ValueExpression, variables: &mut Variables) {
    match value {
        ValueExpression::Literal(_) => {}
        ValueExpression::SessionVariable(variable) => variables.read(variable),
    }
}

fn value_expression_or_predicate(value: &ValueExpressionOrPredicate, variables: &mut Variables) {
    match value {
        ValueExpressionOrPredicate::Literal(_) => {}
        ValueExpressionOrPredicate::SessionVariable(variable) => variables.read(variable),
        ValueExpressionOrPredicate::BooleanExpression(p) => predicate(p, variables),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use open_dds::identifier::SubgraphName;

    use super::*;

    fn name(s: &str) -> SessionVariableName {
        SessionVariableName::from_str(s).unwrap()
    }

    fn old(rest: &str) -> String {
        format!("{UPSTREAM_NAME_PREFIX}{rest}")
    }

    #[test]
    fn only_the_upstream_prefix_is_old() {
        assert!(has_old_prefix(&name(&old("user-id"))));
        assert!(has_old_prefix(&name(&old("role"))));
        assert!(!has_old_prefix(&name("x-mokeql-user-id")));
        assert!(!has_old_prefix(&name("x-user-id")));
        assert!(!has_old_prefix(&name("")));
        // Not a prefix: the old prefix later in the name.
        assert!(!has_old_prefix(&name(&format!("x-{}", old("user-id")))));
    }

    /// Metadata keeps a session variable name's case (serde does not lowercase
    /// it), so the prefix is matched in any case.
    #[test]
    fn the_prefix_matches_in_any_case() {
        let mixed: SessionVariableName =
            serde_json::from_value(serde_json::json!(old("User-Id").to_uppercase())).unwrap();
        assert!(has_old_prefix(&mixed));
    }

    #[test]
    fn a_permission_that_reads_a_variable_twice_warns_once() {
        let mut variables = Variables::default();
        variables.read(&name(&old("user-id")));
        variables.read(&name("x-mokeql-user-id"));
        variables.read(&name(&old("user-id")));
        variables.read(&name(&old("org-id")));
        let mut warnings = Vec::new();
        let owner = PermissionsOf::Model(Qualified::new(
            SubgraphName::new_inline_static("app"),
            ModelName::new(open_dds::identifier::Identifier::new("Articles").unwrap()),
        ));
        variables.warn(&owner, Some(&Role::new("user")), &mut warnings);
        let read: Vec<String> = warnings.iter().map(|w| w.variable.to_string()).collect();
        assert_eq!(read, vec![old("user-id"), old("org-id")]);
    }

    #[test]
    fn rules_name_no_role() {
        let warning = OldSessionVariable {
            permissions_of: PermissionsOf::Command(Qualified::new(
                SubgraphName::new_inline_static("app"),
                CommandName::new(open_dds::identifier::Identifier::new("getAlbums").unwrap()),
            )),
            role: None,
            variable: name(&old("role")),
        };
        assert_eq!(
            warning.to_string(),
            format!(
                "Permissions of command getAlbums (in subgraph app) in an authorization rule \
                 read the session variable \"{}\", but clients send x-mokeql-* session \
                 variables, so it never gets a value from them. Rename it \"x-mokeql-role\".",
                old("role")
            )
        );
    }
}
