//! Compare effective metadata. Keep private details for equality only.
use super::{BTreeMap, Release, Review, Source};
use hasura_authn_core::{RoleAuthorization, SessionVariableList};
use metadata_resolve::{
    Condition, FilterPermission, ModelAuthorizationRule, ModelPredicate as Predicate,
    RelationalOperation, ValueExpression,
};
use serde_json::Value;
use std::fmt::Write as _;

type Effects = BTreeMap<String, Value>;

pub(super) async fn compare(base: &Release, next: &Release) -> Review<String> {
    let before = effects(base).await?;
    let after = effects(next).await?;
    let mut out = format!(
        "base sha256 {}\ncandidate sha256 {}",
        base.digest, next.digest
    );
    for (sign, left, right) in [('-', &before, &after), ('+', &after, &before)] {
        for key in left.keys().filter(|k| !right.contains_key(*k)) {
            write!(out, "\n{sign} {key}").unwrap();
        }
    }
    for (key, value) in &before {
        if after.get(key).is_some_and(|v| v != value) {
            write!(out, "\n~ {key} (details changed)").unwrap();
        }
    }
    // The API declaration intentionally hides the credential reference.
    // On drift ask for private review without reading the environment.
    if base.digest != next.digest && after.contains_key("provider api") {
        out.push_str("\n! review API destination and credential reference");
    }
    let mut sources = std::collections::BTreeSet::new();
    for (name, model) in &base.metadata.models {
        if let Some(candidate) = next.metadata.models.get(name)
            && model.model.source != candidate.model.source
        {
            sources.insert(format!("{}:{}", name.subgraph, name.name));
        }
    }
    for name in sources {
        write!(out, "\n~ source {name} (details changed)").unwrap();
    }
    let old = &base.grants;
    let new = &next.grants;
    let oversized = old.values().filter(|v| v.is_err()).count();
    if oversized > 0 {
        write!(out, "\n! base oversized={oversized}").unwrap();
    }
    let added = new.keys().filter(|k| !old.contains_key(*k)).count();
    let removed = old.keys().filter(|k| !new.contains_key(*k)).count();
    let changed = old
        .iter()
        .filter(|(k, v)| new.get(*k).is_some_and(|n| n != *v))
        .count();
    if added + removed + changed > 0 {
        write!(
            out,
            "\n~ file subjects added={added} removed={removed} changed={changed}"
        )
        .unwrap();
    }
    Ok(out)
}

fn label(name: &str) -> String {
    if name.is_empty() || name.contains(char::is_whitespace) || name.contains(['"', '\\']) {
        format!("{name:?}")
    } else {
        name.escape_debug().to_string()
    }
}

fn rules(lines: &mut Effects, key: String, rules: &[impl serde::Serialize]) -> Review<()> {
    if !rules.is_empty() {
        lines.insert(
            key,
            serde_json::to_value(rules).map_err(|_| "permission invalid")?,
        );
    }
    Ok(())
}

// Compact discovery advertises the same tools for different sets of models
// and commands. Compare the resolved exclusions after role overrides too.
pub(super) fn exclusions(
    metadata: &metadata_resolve::Metadata,
    settings: &mokeql_metadata::Resolved,
) -> Vec<String> {
    let mut lines = Vec::new();
    for role in &metadata.roles {
        let resolved = settings.roles.get(role).unwrap_or(&settings.defaults);
        let role = label(&role.0);
        for model in &resolved.excluded_models {
            lines.push(format!(
                "mcp exclude model {role} {}:{}",
                model.subgraph, model.name
            ));
        }
        for command in &resolved.excluded_commands {
            lines.push(format!(
                "mcp exclude command {role} {}:{}",
                command.subgraph, command.name
            ));
        }
    }
    lines
}

async fn effects(release: &Release) -> Review<Effects> {
    let mut lines = Effects::new();
    lines.extend(
        release
            .exclusions
            .iter()
            .cloned()
            .map(|line| (line, Value::Null)),
    );
    let metadata = &release.metadata;
    for (name, obj) in &metadata.object_types {
        if obj.type_output_permissions.uses_rules_based_auth {
            rules(
                &mut lines,
                format!("field rules {}:{}", name.subgraph, name.name),
                &obj.type_output_permissions.authorization_rules,
            )?;
        }
        rules(
            &mut lines,
            format!("input rules {}:{}", name.subgraph, name.name),
            &obj.type_input_permissions.authorization_rules,
        )?;
        for (role, output) in &obj.type_output_permissions.by_role {
            for field in &output.allowed_fields {
                lines.insert(
                    format!(
                        "field {} {}:{}.{}",
                        label(&role.0),
                        name.subgraph,
                        name.name,
                        field
                    ),
                    Value::Null,
                );
            }
        }
    }
    for (name, model) in &metadata.models {
        // Repeated roles can contribute multiple enforced rules even though
        // only the last declaration survives in the schema's by_role map.
        rules(
            &mut lines,
            format!("model rules {}:{}", name.subgraph, name.name),
            &model.permissions.authorization_rules,
        )?;
        if !model.permissions.by_role.is_empty() {
            // Role-based relational grants only survive in the lowered rules.
            for rule in &model.permissions.authorization_rules {
                if let ModelAuthorizationRule::RelationalPermission {
                    condition,
                    relational_operation,
                    ..
                } = rule
                {
                    let Some(Condition::BinaryOperation {
                        right: ValueExpression::Literal(Value::String(role)),
                        ..
                    }) = condition
                        .as_ref()
                        .and_then(|key| metadata.conditions.get(key))
                    else {
                        return Err("relational permission invalid");
                    };
                    let operation = match relational_operation {
                        RelationalOperation::Insert => "insert",
                        RelationalOperation::Update => "update",
                        RelationalOperation::Delete => "delete",
                    };
                    lines.insert(
                        format!(
                            "relational {} {}:{} {operation}",
                            label(role),
                            name.subgraph,
                            name.name
                        ),
                        Value::Null,
                    );
                }
            }
        }
        for (role, permission) in &model.permissions.by_role {
            if let Some(select) = &permission.select {
                let filter = match &select.filter {
                    FilterPermission::AllowAll => "all".to_string(),
                    FilterPermission::Filter(predicate) => render(predicate),
                };
                let key = format!(
                    "model {} {}:{} filter {filter}",
                    label(&role.0),
                    name.subgraph,
                    name.name
                );
                lines.insert(
                    key,
                    serde_json::to_value(permission).map_err(|_| "permission invalid")?,
                );
            }
        }
    }
    for (name, command) in &metadata.commands {
        rules(
            &mut lines,
            format!("command rules {}:{}", name.subgraph, name.name),
            &command.permissions.authorization_rules,
        )?;
        for (role, permission) in &command.permissions.by_role {
            if permission.allow_execution {
                let key = format!("command {} {}:{}", label(&role.0), name.subgraph, name.name);
                lines.insert(
                    key,
                    serde_json::to_value(permission).map_err(|_| "permission invalid")?,
                );
            }
        }
    }
    for (name, view) in &metadata.views {
        rules(
            &mut lines,
            format!("view rules {}:{}", name.subgraph, name.name),
            &view.permissions.authorization_rules,
        )?;
    }
    if let Some(provider) = &release.provider {
        let (kind, binding) = match &provider.source {
            Source::File { path } => ("file", serde_json::json!(path)),
            Source::Api(api) => (
                "api",
                serde_json::json!([api.url().0.as_str(), api.destinations]),
            ),
            Source::Model(model) => (
                "model",
                serde_json::json!([model.name, model.argument, model.user_id_field]),
            ),
        };
        lines.insert(
            format!("provider {kind}"),
            serde_json::json!([
                binding,
                provider.name,
                provider.max_bytes_per_user,
                provider.max_entries_per_user,
                provider.timeout_ms,
                provider.ttl_seconds,
                provider.cache_bytes
            ]),
        );
        if let Some(audit) = &provider.access_audit {
            lines.insert(
                "audit enabled".into(),
                serde_json::json!([audit.journal, audit.checkpoint]),
            );
        }
        for item in &provider.mapping {
            lines.insert(
                format!(
                    "mapping {} {}{} -> {}",
                    label(&item.field),
                    item.scalar,
                    if item.collect { "[]" } else { "" },
                    label(&item.session_variable.to_string())
                ),
                Value::Null,
            );
        }
    }
    tools(release, &mut lines).await?;
    Ok(lines)
}

async fn tools(release: &Release, lines: &mut Effects) -> Review<()> {
    let metadata = &release.metadata;
    // Read the same prebuilt list as a client. Only this constant discovery
    // request is dispatched. No caller-supplied method or arguments.
    let http = engine_types::HttpContext {
        client: reqwest::Client::builder()
            .build()
            .map_err(|_| "catalog invalid")?,
        ndc_response_size_limit: None,
        ndc_flights: None,
    };
    let context = mcp::EngineContext {
        metadata,
        http_context: &http,
        expose_internal_errors: engine_types::ExposeInternalErrors::Censor,
    };
    for role in &metadata.roles {
        let name = label(&role.0);
        lines.insert(format!("role {name}"), Value::Null);
        let session = RoleAuthorization {
            role: role.clone(),
            session_variables: std::collections::HashMap::new(),
            allowed_session_variables_from_request: SessionVariableList::All,
        }
        .build_session(BTreeMap::new());
        let reply = mcp::handle_stdio(
            &release.catalog,
            context,
            &session,
            br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
        )
        .await
        .ok_or("catalog invalid")?;
        let result: Value = serde_json::from_slice(&reply).map_err(|_| "catalog invalid")?;
        for tool in result["result"]["tools"]
            .as_array()
            .ok_or("catalog invalid")?
        {
            let tool_name = label(tool["name"].as_str().ok_or("catalog invalid")?);
            lines.insert(format!("tool {name} {tool_name}"), tool.clone());
        }
    }
    Ok(())
}

fn render(predicate: &Predicate) -> String {
    match predicate {
        Predicate::UnaryFieldComparison { field, .. } => format!("{field} is null"),
        Predicate::BinaryFieldComparison {
            field,
            operator,
            value,
            ..
        } => {
            let operand = match value {
                ValueExpression::Literal(_) => "<literal>".into(),
                ValueExpression::SessionVariable(v) => format!("${}", label(&v.name.to_string())),
            };
            format!(
                "{field} {} {operand}",
                label(operator.data_connector_operator_name.as_str())
            )
        }
        Predicate::Not(child) => format!("not ({})", render(child)),
        Predicate::And(parts) | Predicate::Or(parts) => {
            let op = if matches!(predicate, Predicate::And(_)) {
                "and"
            } else {
                "or"
            };
            format!(
                "{op}({})",
                parts.iter().map(render).collect::<Vec<_>>().join(", ")
            )
        }
        Predicate::Relationship {
            relationship_info,
            predicate,
            ..
        } => format!(
            "{}({})",
            relationship_info.relationship_name,
            render(predicate)
        ),
    }
}
