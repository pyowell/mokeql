//! CachePolicy v1, resolved in its declaring subgraph.
use super::{Located, Resolved};
use anyhow::{Result, ensure};
use metadata_resolve::{
    Condition, ConditionHash, FieldAuthorizationRule, Metadata, ModelAuthorizationRule,
    ModelPredicate, ModelWithPermissions, Qualified, TypeInputAuthorizationRule, ValueExpression,
    unwrap_custom_type_name,
};
use open_dds::{
    identifier::SubgraphName, models::ModelName, session_variables::SESSION_VARIABLE_ROLE,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::time::Duration;

/// A local, always-mode policy. No policy means no result caching.
#[derive(Debug)]
pub struct CachePolicy {
    pub ttl: Duration,
    pub ttl_jitter_percent: u8,
    pub max_entry_bytes: u32,
    pub coalesce: bool,
    pub key_by: CacheKeySpec,
}

/// Role and **all** session variables are mandatory (ADR 0008).
/// The only variable part of the effective key spec is the set of headers.
#[derive(Debug, Default)]
pub struct CacheKeySpec {
    pub headers: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub(super) struct Definition(Map<String, Value>);

pub(super) fn resolve(
    items: Vec<Located<Definition>>,
    metadata: &Metadata,
    resolved: &mut Resolved,
) -> Result<()> {
    for item in items {
        item.definition
            .resolve(item.subgraph, metadata, resolved)
            .map_err(|e| anyhow::anyhow!("{}.definition.{e}", item.at))?;
    }
    // Hooks do not declare whether they cache. Warn once per build, even
    // when thousands of models have policies.
    let plugins = &metadata.plugin_configs;
    if !resolved.cache_policies.is_empty()
        && (!plugins.pre_parse_plugins.is_empty() || !plugins.pre_response_plugins.is_empty())
    {
        #[allow(clippy::print_stderr, reason = "metadata build warnings go to stderr")]
        {
            eprintln!(
                "Warning: CachePolicy and a pre-parse or pre-response hook are both configured. Check whether the plugin also caches results."
            );
        }
    }
    Ok(())
}

impl Definition {
    fn resolve(
        mut self,
        graph: SubgraphName,
        metadata: &Metadata,
        resolved: &mut Resolved,
    ) -> Result<()> {
        let fields = &mut self.0;
        let Some(Value::Object(mut target)) = fields.remove("target") else {
            anyhow::bail!("target: expected a model target");
        };
        if let Some(key) = target.keys().find(|key| *key != "model") {
            anyhow::bail!("target.{key}: only model targets are supported");
        }
        let name: ModelName = serde_json::from_value(target.remove("model").unwrap_or_default())
            .map_err(|e| anyhow::anyhow!("target.model: {e}"))?;
        let target = Qualified::new(graph, name);
        let model = metadata
            .models
            .get(&target)
            .ok_or_else(|| anyhow::anyhow!("target.model: unknown model {target}"))?;
        ensure!(
            !resolved.cache_policies.contains_key(&target),
            "target.model: duplicate policy for {target}"
        );
        for field in ["staleWhileRevalidate", "directive"] {
            ensure!(!fields.contains_key(field), "{field}: not supported in v1");
        }
        let mode = fields
            .remove("mode")
            .ok_or_else(|| anyhow::anyhow!("mode: required in v1"))?;
        ensure!(
            mode == "always",
            "mode: not supported in v1, expected always"
        );
        if let Some(store) = fields.remove("store") {
            ensure!(
                store == "local",
                "store: not supported in v1, expected local"
            );
        }
        let ttl = fields
            .remove("ttl")
            .ok_or_else(|| anyhow::anyhow!("ttl: required"))?;
        let seconds = quantity(&ttl, "s")
            .filter(|&n| n > 0)
            .ok_or_else(|| anyhow::anyhow!("ttl: expected positive seconds, e.g. 30s"))?;
        let ttl_jitter_percent = match fields.remove("ttlJitter") {
            None => 0,
            Some(value) => quantity(&value, "%")
                .and_then(|n| u8::try_from(n).ok())
                .filter(|&n| n <= 50)
                .ok_or_else(|| anyhow::anyhow!("ttlJitter: expected 0% to 50%"))?,
        };
        let max_entry_bytes = match fields.remove("maxEntryBytes") {
            None => 1_000_000,
            Some(value) => value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| quantity(&value, "MB")?.checked_mul(1_000_000))
                .filter(|n| (1..=16_000_000).contains(n))
                .ok_or_else(|| {
                    anyhow::anyhow!("maxEntryBytes: expected 1 to 16000000 bytes or 1MB to 16MB")
                })?,
        };
        let coalesce = match fields.remove("coalesce") {
            None => true,
            Some(Value::Bool(enabled)) => enabled,
            _ => anyhow::bail!("coalesce: expected a boolean"),
        };
        let key_by = key_spec(fields.remove("keyBy"), metadata, model)?;
        if let Some(key) = fields.keys().next() {
            anyhow::bail!("{key}: unknown field");
        }
        resolved.cache_policies.insert(
            target,
            CachePolicy {
                ttl: Duration::from_secs(seconds.into()),
                ttl_jitter_percent,
                max_entry_bytes,
                coalesce,
                key_by,
            },
        );
        Ok(())
    }
}

fn key_spec(
    value: Option<Value>,
    metadata: &Metadata,
    model: &ModelWithPermissions,
) -> Result<CacheKeySpec> {
    let mut key = match value {
        None => Map::new(),
        Some(Value::Object(key)) => key,
        _ => anyhow::bail!("keyBy: expected an object"),
    };
    if let Some(role) = key.remove("role") {
        ensure!(role == true, "keyBy.role: must be true");
    }
    if let Some(list) = key.remove("sessionVariables")
        && list != "all"
    {
        let listed = names(list, "sessionVariables")?;
        Coverage { metadata, listed }.check(model)?;
    }
    let headers = match key.remove("headers") {
        None => BTreeSet::new(),
        Some(list) => names(list, "headers")?,
    };
    if let Some(field) = key.keys().next() {
        anyhow::bail!("keyBy.{field}: unknown field");
    }
    if let Some(source) = &model.model.source {
        let require = |name: &str| -> Result<()> {
            ensure!(
                headers.contains(name),
                "keyBy.headers: missing forwarded header {name}"
            );
            Ok(())
        };
        if let Some(hook) = metadata
            .plugin_configs
            .pre_ndc_request_plugins
            .get(&source.data_connector.name)
            && let Some(forwarded) = &hook.config.request.forward_headers
        {
            for header in forwarded {
                require(&header.to_ascii_lowercase())?;
            }
        }
        for preset in source.data_connector_link_argument_presets.values() {
            for header in &preset.http_headers.forward {
                require(header.0.as_str())?;
            }
        }
    }
    Ok(CacheKeySpec { headers })
}

fn names(value: Value, field: &str) -> Result<BTreeSet<String>> {
    let Value::Array(values) = value else {
        anyhow::bail!("keyBy.{field}: expected a list")
    };
    values
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            let at = format!("keyBy.{field}[{i}]");
            let Value::String(raw) = value else {
                anyhow::bail!("{at}: expected a name")
            };
            let name = metadata_resolve::http::SerializableHeaderName::new(raw)
                .map_err(|_| anyhow::anyhow!("{at}: invalid name"))?;
            let name = name.0.as_str();
            if field == "sessionVariables" || name.starts_with("x-") {
                ensure!(
                    name.strip_prefix("x-mokeql-")
                        .is_some_and(|s| !s.is_empty()),
                    "{at}: expected an x-mokeql-* name"
                );
            }
            Ok(name.to_owned())
        })
        .collect()
}

fn quantity(value: &Value, suffix: &str) -> Option<u32> {
    let digits = value.as_str()?.strip_suffix(suffix)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

// A list asserts coverage at build time. Discard it after validation so a
// consumer cannot accidentally project the session onto the listed names.
struct Coverage<'a> {
    metadata: &'a Metadata,
    listed: BTreeSet<String>,
}

impl Coverage<'_> {
    fn value(&self, value: &ValueExpression) -> Result<()> {
        if let ValueExpression::SessionVariable(var) = value
            && var.name != SESSION_VARIABLE_ROLE
        {
            let name = var.name.to_string().to_ascii_lowercase();
            ensure!(
                self.listed.contains(&name),
                "keyBy.sessionVariables: missing {name}"
            );
        }
        Ok(())
    }

    fn condition(&self, condition: &Condition) -> Result<()> {
        match condition {
            Condition::All(items) | Condition::Any(items) => {
                items.iter().try_for_each(|c| self.condition(c))
            }
            Condition::Not(inner) => self.condition(inner),
            Condition::BinaryOperation { left, right, .. } => {
                self.value(left)?;
                self.value(right)
            }
            Condition::UnaryOperation { value, .. } => self.value(value),
        }
    }

    fn when(&self, hash: Option<ConditionHash>) -> Result<()> {
        if let Some(hash) = hash {
            let condition = self.metadata.conditions.get(&hash).ok_or_else(|| {
                anyhow::anyhow!("keyBy.sessionVariables: unresolved permission condition")
            })?;
            self.condition(condition)?;
        }
        Ok(())
    }

    fn predicate(&self, predicate: &ModelPredicate) -> Result<()> {
        match predicate {
            ModelPredicate::And(items) | ModelPredicate::Or(items) => {
                items.iter().try_for_each(|p| self.predicate(p))
            }
            ModelPredicate::Not(inner)
            | ModelPredicate::Relationship {
                predicate: inner, ..
            } => self.predicate(inner),
            ModelPredicate::BinaryFieldComparison { value, .. } => self.value(value),
            ModelPredicate::UnaryFieldComparison { .. } => Ok(()),
        }
    }

    fn check(&self, model: &ModelWithPermissions) -> Result<()> {
        if let Some(source) = &model.model.source {
            for preset in source.data_connector_link_argument_presets.values() {
                for value in preset.http_headers.additional.values() {
                    self.value(value)?;
                }
            }
        }
        // The resolver lowers role-based permissions to these same rules.
        for rule in &model.permissions.authorization_rules {
            use ModelAuthorizationRule as Rule;
            let condition = match rule {
                Rule::Access { condition, .. }
                | Rule::Subscription { condition, .. }
                | Rule::RelationalPermission { condition, .. } => condition,
                Rule::Filter {
                    condition,
                    predicate,
                }
                | Rule::ArgumentAuthPredicate {
                    condition,
                    predicate,
                    ..
                } => {
                    self.predicate(predicate)?;
                    condition
                }
                Rule::ArgumentPresetValue {
                    condition, value, ..
                } => {
                    self.value(value)?;
                    condition
                }
            };
            self.when(*condition)?;
        }

        // Types can contain themselves, including through lists and field arguments.
        let mut pending = vec![&model.model.data_type];
        pending.extend(
            model
                .arguments
                .values()
                .filter_map(|arg| unwrap_custom_type_name(&arg.argument_type)),
        );
        let mut seen = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            let Some(ty) = self.metadata.object_types.get(name) else {
                continue;
            };
            for rule in &ty.type_output_permissions.authorization_rules {
                let (FieldAuthorizationRule::AllowFields { condition, .. }
                | FieldAuthorizationRule::DenyFields { condition, .. }) = rule;
                self.when(*condition)?;
            }
            for TypeInputAuthorizationRule::FieldPresetValue {
                condition, value, ..
            } in &ty.type_input_permissions.authorization_rules
            {
                self.when(*condition)?;
                self.value(value)?;
            }
            for field in ty.object_type.fields.values() {
                pending.extend(unwrap_custom_type_name(&field.field_type));
                pending.extend(
                    field
                        .field_arguments
                        .values()
                        .filter_map(|arg| unwrap_custom_type_name(&arg.argument_type)),
                );
            }
        }
        Ok(())
    }
}
