//! Load MokeQL kinds alongside OpenDD metadata (ADR 0023).

mod agent_context;
mod agent_prompt;
mod cache_policy;
mod document;
pub mod entitlements;
mod glossary;
mod write_grants;

pub use cache_policy::{CacheKeySpec, CachePolicy};
pub use write_grants::validation_stage;
use write_grants::{InvalidGrant as ValidationError, invalid as validation_error};

use anyhow::{Result, ensure};
use mcp::McpSettings;
use open_dds::identifier::SubgraphName;
use open_dds::permissions::Role;
use open_dds::traits::OpenDd;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct Extensions {
    mcp: Option<McpConfig>,
    pub provider: Option<entitlements::Provider>,
    contexts: Vec<Located<agent_context::Definition>>,
    prompts: Vec<Located<agent_prompt::Definition>>,
    policies: Vec<Located<cache_policy::Definition>>,
    glossaries: Vec<Located<glossary::Definition>>,
}

/// Resolved MokeQL kinds. A role without a catalog override uses the defaults.
#[derive(Debug, Default)]
pub struct Resolved {
    pub defaults: McpSettings,
    pub roles: BTreeMap<Role, McpSettings>,
    /// At most one policy per qualified model, independent of session count.
    pub cache_policies:
        BTreeMap<metadata_resolve::Qualified<open_dds::models::ModelName>, CachePolicy>,
}

impl Extensions {
    pub fn resolve(self, metadata: &metadata_resolve::Metadata) -> Result<Resolved> {
        ensure!(
            self.provider.is_none(),
            "EntitlementProvider must be bound before publication"
        );
        let mut resolved = Resolved::default();
        cache_policy::resolve(self.policies, metadata, &mut resolved)?;
        agent_prompt::resolve(self.prompts, metadata, &mut resolved.defaults)?;
        if let Some(config) = self.mcp {
            if let Some(policy) = config.working_sets {
                ensure!(
                    policy
                        .roles
                        .iter()
                        .all(|name| metadata.roles.contains(&Role::new(name))),
                    "McpConfig.workingSets contains an unknown role"
                );
                resolved.defaults.working_sets = Some(policy.into());
            }
            config.defaults.apply(metadata, &mut resolved.defaults)?;
            let mut grants = write_grants::Grants::default();
            for (name, options) in config.roles {
                let role = Role::new(&name);
                ensure!(
                    metadata.roles.contains(&role),
                    write_grants::invalid("McpConfig (unknown role)", name)
                );
                let mut settings = resolved.defaults.clone();
                options
                    .settings
                    .apply(metadata, &mut settings)
                    .map_err(|error| anyhow::anyhow!("role '{name}': {error}"))?;
                for (i, grant) in options.write_procedures.into_iter().enumerate() {
                    grants
                        .add(grant, metadata, &role, &mut settings)
                        .map_err(|error| {
                            let message =
                                format!("McpConfig.roles.{name}.writeProcedures[{i}]: {error}");
                            error.context(message)
                        })?;
                }
                resolved.roles.insert(role, settings);
            }
            grants.check_connectors()?;
        }
        if self.contexts.is_empty() && self.glossaries.is_empty() {
            return Ok(resolved);
        }
        // Keep the common, globally unique case to one pass over model names.
        let mut ambiguous = BTreeSet::new();
        let mut names = BTreeSet::new();
        if metadata.models.keys().any(|key| !names.insert(&key.name)) {
            for role in &metadata.roles {
                let settings = resolved.roles.get(role).unwrap_or(&resolved.defaults);
                ambiguous.extend(settings.ambiguous_models(metadata, role));
            }
        }
        for item in self.contexts {
            item.definition
                .resolve(
                    metadata,
                    &mut resolved,
                    &item.subgraph,
                    &item.at,
                    &ambiguous,
                )
                .map_err(|err| anyhow::anyhow!("{}: {err}", item.at))?;
        }
        for item in self.glossaries {
            item.definition
                .resolve(metadata, &mut resolved.defaults, &item.subgraph, &ambiguous)
                .map_err(|err| anyhow::anyhow!("{}: {err}", item.at))?;
        }
        for settings in resolved.roles.values_mut() {
            settings.context = resolved.defaults.context.clone();
        }
        Ok(resolved)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpConfig {
    #[serde(default, rename = "workingSets", deserialize_with = "object")]
    working_sets: Option<mcp::WorkingSets>,
    #[serde(flatten)]
    defaults: Options,
    #[serde(default)]
    roles: BTreeMap<String, RoleOptions>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RoleOptions {
    #[serde(flatten)]
    settings: Options,
    #[serde(default, deserialize_with = "write_grants::procedures")]
    write_procedures: Vec<write_grants::WriteProcedure>,
}

// A missing key inherits its value. Explicit nulls are errors, especially
// for include, where silently inheriting can expose more than intended.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

// Serde also accepts positional arrays for structs, including an empty
// array when all fields have defaults. Require named settings.
fn object<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(
    deserializer: D,
) -> Result<T, D::Error> {
    let fields = serde_json::Map::deserialize(deserializer)?;
    serde_json::from_value(Value::Object(fields)).map_err(serde::de::Error::custom)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    #[serde(default, deserialize_with = "present")]
    compact_threshold: Option<usize>,
    #[serde(default, deserialize_with = "object")]
    exposure: Exposure,
    #[serde(default, deserialize_with = "object")]
    limits: Limits,
    #[serde(default, deserialize_with = "object")]
    response: Response,
}

impl Options {
    fn apply(
        self,
        metadata: &metadata_resolve::Metadata,
        settings: &mut McpSettings,
    ) -> Result<()> {
        if self.exposure.include.is_some() || !self.exposure.exclude.is_empty() {
            self.exposure.apply(metadata, settings)?;
        }
        settings.compact_threshold = self.compact_threshold.unwrap_or(settings.compact_threshold);
        settings.max_description_chars = self
            .response
            .max_description_chars
            .unwrap_or(settings.max_description_chars);
        settings.default_limit = self
            .limits
            .default_row_limit
            .unwrap_or(settings.default_limit);
        settings.max_limit = self.limits.max_row_limit.unwrap_or(settings.max_limit);
        ensure!(
            settings.max_limit > 0,
            "McpConfig: maxRowLimit must be positive"
        );
        ensure!(
            settings.default_limit <= settings.max_limit,
            "McpConfig: defaultRowLimit must not exceed maxRowLimit"
        );
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Response {
    #[serde(default, deserialize_with = "present")]
    max_description_chars: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limits {
    #[serde(default, deserialize_with = "present")]
    default_row_limit: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    max_row_limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exposure {
    #[serde(default, deserialize_with = "present")]
    include: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
}

impl Exposure {
    fn apply(
        self,
        metadata: &metadata_resolve::Metadata,
        settings: &mut McpSettings,
    ) -> Result<()> {
        let models: Vec<_> = metadata
            .models
            .keys()
            .map(|key| (key, format!("{}:{}", key.subgraph, key.name)))
            .collect();
        let commands: Vec<_> = metadata
            .commands
            .keys()
            .map(|key| (key, format!("{}:{}", key.subgraph, key.name)))
            .collect();
        let names = models
            .iter()
            .map(|(_, name)| name)
            .chain(commands.iter().map(|(_, name)| name));
        let patterns = |selectors: Vec<String>| -> Result<Vec<glob::Pattern>> {
            selectors
                .into_iter()
                .map(|selector| {
                    let pattern = glob::Pattern::new(&selector).map_err(|error| {
                        anyhow::anyhow!("McpConfig exposure '{selector}': {error}")
                    })?;
                    ensure!(
                        names.clone().any(|name| pattern.matches(name)),
                        "McpConfig exposure: no model or command matches '{selector}'"
                    );
                    Ok(pattern)
                })
                .collect()
        };
        let include = self.include.map(patterns).transpose()?;
        let exclude = patterns(self.exclude)?;
        let hidden = |name: &str| {
            include
                .as_ref()
                .is_some_and(|list| !list.iter().any(|p| p.matches(name)))
                || exclude.iter().any(|p| p.matches(name))
        };
        for (model, name) in models {
            if hidden(&name) {
                settings.excluded_models.insert(model.clone());
            }
        }
        for (command, name) in commands {
            if hidden(&name) {
                settings.excluded_commands.insert(command.clone());
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Located<T> {
    at: String,
    subgraph: SubgraphName,
    definition: T,
}

struct Kind {
    name: &'static str,
    register: fn(&mut Extensions, &str, &str, Value) -> Result<()>,
}

const SUPERGRAPH: &[Kind] = &[
    Kind {
        name: "EntitlementProvider",
        register: |extensions, _, _, value| {
            ensure!(
                extensions.provider.is_none(),
                "duplicate EntitlementProvider"
            );
            extensions.provider = Some(entitlements::parse(value)?);
            Ok(())
        },
    },
    Kind {
        name: "McpConfig",
        register: |extensions, _, _, value| {
            ensure!(extensions.mcp.is_none(), "duplicate McpConfig");
            extensions.mcp = Some(serde_json::from_value(value)?);
            Ok(())
        },
    },
];
const SUBGRAPH: &[Kind] = &[
    Kind {
        name: "CachePolicy",
        register: |extensions, at, graph, value| {
            extensions.policies.push(located(at, graph, value)?);
            Ok(())
        },
    },
    Kind {
        name: "AgentPrompt",
        register: |extensions, at, graph, value| {
            extensions.prompts.push(located(at, graph, value)?);
            Ok(())
        },
    },
    Kind {
        name: "AgentContext",
        register: |extensions, at, graph, value| {
            extensions.contexts.push(located(at, graph, value)?);
            Ok(())
        },
    },
    Kind {
        name: "Glossary",
        register: |extensions, at, graph, value| {
            extensions.glossaries.push(located(at, graph, value)?);
            Ok(())
        },
    },
];

fn located<T: serde::de::DeserializeOwned>(
    at: &str,
    graph: &str,
    value: Value,
) -> Result<Located<T>> {
    Ok(Located {
        at: at.to_owned(),
        subgraph: SubgraphName::new_without_validation(graph),
        definition: serde_json::from_value(value)?,
    })
}

fn split(
    extensions: &mut Extensions,
    objects: &mut Value,
    path: &str,
    graph: &str,
    registry: &[Kind],
) -> Result<()> {
    let Some(objects) = objects.as_array_mut() else {
        return Ok(());
    };
    let mut keep = Vec::with_capacity(objects.len());
    for (index, mut item) in std::mem::take(objects).into_iter().enumerate() {
        let Some(kind) = registry.iter().find(|k| item["kind"] == k.name) else {
            keep.push(item);
            continue;
        };
        let at = format!("{} at {path}[{index}]", kind.name);
        let object = item.as_object_mut().expect("registered object");
        object.remove("kind");
        let version = object.remove("version").unwrap_or_default();
        if kind.name == "EntitlementProvider" {
            ensure!(
                version == "v1" && object.len() == 1 && object.contains_key("definition"),
                "{at}: expected version v1 and definition only"
            );
        }
        ensure!(version == "v1", "{at}.version: unsupported {version}");
        let definition = object.remove("definition").unwrap_or_default();
        if let Some(key) = object.keys().next() {
            anyhow::bail!("{at}: unexpected key {key}");
        }
        ensure!(
            definition.is_object(),
            "{at}.definition: expected an object"
        );
        (kind.register)(extensions, &at, graph, definition).map_err(|err| {
            // Preserve the static diagnostic used by reload.
            if err.is::<ValidationError>() {
                return err;
            }
            let detail = format!("{at}.definition: {err}");
            if kind.name == "McpConfig" {
                anyhow::Error::new(validation_error("McpConfig syntax", detail))
            } else {
                anyhow::Error::msg(detail)
            }
        })?;
    }
    *objects = keep;
    Ok(())
}

/// Split only registered kinds. OpenDD still diagnoses every other object.
pub fn parse(input: &str) -> Result<(open_dds::Metadata, Extensions)> {
    let mut json = document::parse(input)?;
    let mut extensions = Extensions::default();
    if let Some(objects) = json.pointer_mut("/supergraph/objects") {
        split(
            &mut extensions,
            objects,
            "$.supergraph.objects",
            "",
            SUPERGRAPH,
        )?;
    }
    if json.is_array() {
        split(
            &mut extensions,
            &mut json,
            "$",
            "__unknown_namespace",
            SUBGRAPH,
        )?;
    } else {
        let key = if json["version"] == "v1" {
            "namespaces"
        } else {
            "subgraphs"
        };
        if let Some(graphs) = json.get_mut(key).and_then(Value::as_array_mut) {
            for (i, graph) in graphs.iter_mut().enumerate() {
                let name = graph["name"].as_str().unwrap_or_default().to_owned();
                if let Some(objects) = graph.get_mut("objects") {
                    split(
                        &mut extensions,
                        objects,
                        &format!("$.{key}[{i}].objects"),
                        &name,
                        SUBGRAPH,
                    )?;
                }
            }
        }
    }
    // Only v2 has an OpenDD supergraph. In v1 and v3 the loader owns
    // this wrapper and must not swallow other objects or unexpected keys.
    if matches!(json["version"].as_str(), Some("v1" | "v3")) {
        if let Some(other) = json["supergraph"]["objects"]
            .as_array()
            .and_then(|items| items.first())
        {
            anyhow::bail!(
                "unexpected kind {} in supergraph.objects for {}",
                other["kind"],
                json["version"]
            );
        }
        if (extensions.mcp.is_some() || extensions.provider.is_some())
            && let Some(root) = json.as_object_mut()
            && root["supergraph"]
                .as_object()
                .is_some_and(|fields| fields.len() == 1)
        {
            root.remove("supergraph");
        }
    }
    let metadata = open_dds::Metadata::deserialize(json, jsonpath::JSONPath::new())?;
    if let Some(provider) = &extensions.provider {
        ensure!(
            provider.mapping.iter().all(|m| !m.collect
                && matches!(
                    m.scalar,
                    open_dds::types::InbuiltType::String | open_dds::types::InbuiltType::ID
                ))
                || metadata
                    .get_flags()
                    .contains(open_dds::flags::Flag::JsonSessionVariables),
            "EntitlementProvider collections and non-string values require json_session_variables"
        );
    }
    Ok((metadata, extensions))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_config_before_opendd_parsing() {
        let (_, extensions) = parse(
            r#"{"version":"v2","supergraph":{"objects":[
            {"kind":"McpConfig","version":"v1","definition":{"compactThreshold":4}}
        ]}}"#,
        )
        .unwrap();
        assert_eq!(extensions.mcp.unwrap().defaults.compact_threshold, Some(4));
    }

    #[test]
    fn rejects_unknown_versions_keys_and_sibling_objects() {
        let config = serde_json::json!({"kind":"McpConfig","version":"v1","definition":{}});
        for (objects, expected) in [
            (
                serde_json::json!([{"kind":"McpConfig","version":"v9","definition":{}}]),
                "v9",
            ),
            (serde_json::json!([config, config]), "duplicate"),
            (
                serde_json::json!([{"kind":"McpConfig","version":"v1","extra":1,"definition":{}}]),
                "extra",
            ),
            (
                serde_json::json!([config, {"kind":"UnknownKind"}]),
                "UnknownKind",
            ),
            (serde_json::json!([config, null]), "objects"),
        ] {
            let input = serde_json::json!({"version":"v2","supergraph":{"objects":objects}});
            let error = parse(&input.to_string()).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn opendd_only_fixtures_resolve_to_the_same_bytes() {
        let resolve = |metadata| {
            let (resolved, _) = metadata_resolve::resolve(
                metadata,
                &metadata_resolve::configuration::Configuration::default(),
            )
            .unwrap();
            // CBOR preserves maps whose keys are structured OpenDD names.
            let mut bytes = Vec::new();
            ciborium::into_writer(&resolved, &mut bytes).unwrap();
            bytes
        };
        for input in [
            include_str!("../../engine/tests/mokeql_names/metadata.json"),
            include_str!("../../jsonapi/tests/static/metadata.json"),
        ] {
            let expected = resolve(open_dds::Metadata::from_json_str(input).unwrap());
            let (metadata, extensions) = parse(input).unwrap();
            assert!(extensions.mcp.is_none());
            assert!(resolve(metadata) == expected);
        }
    }

    #[test]
    fn allows_only_mokeql_objects_in_the_v3_supergraph() {
        let mut input = serde_json::json!({"version":"v3","subgraphs":[],"supergraph":{"objects":[
            {"kind":"McpConfig","version":"v1","definition":{}}
        ]}});
        parse(&input.to_string()).unwrap();
        input["supergraph"]["objects"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"kind":"Invalid"}));
        assert!(
            parse(&input.to_string())
                .unwrap_err()
                .to_string()
                .contains("Invalid")
        );
    }

    #[test]
    fn a_null_include_cannot_accidentally_expose_everything() {
        let input = r#"{"version":"v2","supergraph":{"objects":[
            {"kind":"McpConfig","version":"v1","definition":{"exposure":{"include":null}}}
        ]}}"#;
        assert!(parse(input).is_err());
    }

    #[test]
    fn unknown_supergraph_kinds_are_named_without_a_valid_config() {
        for version in ["v1", "v2", "v3"] {
            let input = serde_json::json!({"version":version,"supergraph":{"objects":[
                {"kind":"McpConfg","version":"v1","definition":{}}
            ]}});
            let error = parse(&input.to_string()).unwrap_err().to_string();
            assert!(error.contains("McpConfg"), "{version}: {error}");
        }
    }

    // OpenDD diagnoses its own object array, with extension objects removed.
    // Putting the extension last preserves the original OpenDD indexes.
    #[test]
    fn opendd_error_indexes_are_relative_to_the_split_array() {
        let context = serde_json::json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Notes"}}});
        let bad = serde_json::json!({"kind":"UnknownObject","version":"v1","definition":{}});
        let error = |objects: Value| {
            let input = serde_json::json!({"version":"v2","subgraphs":[{"name":"default","objects":objects}]});
            parse(&input.to_string()).unwrap_err().to_string()
        };
        let alone = error(serde_json::json!([bad]));
        assert!(alone.contains("objects[0]"), "{alone}");
        assert_eq!(error(serde_json::json!([context, bad])), alone);
        assert_eq!(error(serde_json::json!([bad, context])), alone);
    }

    #[test]
    fn exposure_must_be_an_object() {
        let input = r#"{"version":"v2","supergraph":{"objects":[
            {"kind":"McpConfig","version":"v1","definition":{"exposure":[]}}
        ]}}"#;
        assert!(parse(input).is_err());
    }
}
