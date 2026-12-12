//! Load MokeQL kinds alongside OpenDD metadata (ADR 0023).

use anyhow::{Result, ensure};
use mcp::McpSettings;
use open_dds::permissions::Role;
use open_dds::traits::OpenDd;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Extensions {
    mcp: Option<McpConfig>,
}

/// Effective catalog settings. A role without an override uses the defaults.
#[derive(Debug, Default)]
pub struct Resolved {
    pub defaults: McpSettings,
    pub roles: BTreeMap<Role, McpSettings>,
}

impl Extensions {
    pub fn resolve(self, metadata: &metadata_resolve::Metadata) -> Result<Resolved> {
        let mut resolved = Resolved::default();
        if let Some(config) = self.mcp {
            config.defaults.apply(metadata, &mut resolved.defaults)?;
            for (name, options) in config.roles {
                let role = Role::new(&name);
                ensure!(
                    metadata.roles.contains(&role),
                    "McpConfig: unknown role '{name}'"
                );
                let mut settings = resolved.defaults.clone();
                options
                    .apply(metadata, &mut settings)
                    .map_err(|error| anyhow::anyhow!("role '{name}': {error}"))?;
                resolved.roles.insert(role, settings);
            }
        }
        Ok(resolved)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpConfig {
    #[serde(flatten)]
    defaults: Options,
    #[serde(default)]
    roles: BTreeMap<String, Options>,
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

#[derive(Deserialize)]
#[serde(
    tag = "version",
    content = "definition",
    rename_all = "lowercase",
    deny_unknown_fields
)]
enum McpConfigVersion {
    V1(McpConfig),
}

/// Split only registered kinds. OpenDD still diagnoses every other object.
pub fn parse(input: &str) -> Result<(open_dds::Metadata, Extensions)> {
    let mut json: Value = serde_json::from_str(input)?;
    let mut extensions = Extensions::default();
    if let Some(objects) = json
        .pointer_mut("/supergraph/objects")
        .and_then(Value::as_array_mut)
    {
        for index in (0..objects.len()).rev() {
            if objects[index]["kind"] == "McpConfig" {
                let at = format!("McpConfig at $.supergraph.objects[{index}]");
                ensure!(extensions.mcp.is_none(), "duplicate {at}");
                let Value::Object(mut object) = objects.remove(index) else {
                    anyhow::bail!("{at} must be an object");
                };
                object.remove("kind");
                let McpConfigVersion::V1(config) = serde_json::from_value(Value::Object(object))
                    .map_err(|error| anyhow::anyhow!("{at}: {error}"))?;
                extensions.mcp = Some(config);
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
        if extensions.mcp.is_some()
            && let Some(root) = json.as_object_mut()
            && root["supergraph"]
                .as_object()
                .is_some_and(|fields| fields.len() == 1)
        {
            root.remove("supergraph");
        }
    }
    Ok((
        open_dds::Metadata::deserialize(json, jsonpath::JSONPath::new())?,
        extensions,
    ))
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

    #[test]
    fn exposure_must_be_an_object() {
        let input = r#"{"version":"v2","supergraph":{"objects":[
            {"kind":"McpConfig","version":"v1","definition":{"exposure":[]}}
        ]}}"#;
        assert!(parse(input).is_err());
    }
}
