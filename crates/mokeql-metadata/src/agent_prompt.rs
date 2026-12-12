//! Subgraph AgentPrompt v1. All subgraphs share one MCP prompt namespace.
use anyhow::{Result, ensure};
use mcp::McpSettings;
use open_dds::permissions::Role;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::Arc;

use super::Located;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    name: String,
    description: String,
    #[serde(default, deserialize_with = "arguments")]
    arguments: Vec<Argument>,
    template: String,
    #[serde(deserialize_with = "super::object")]
    permissions: Permissions,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Permissions {
    roles: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Argument {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    required: bool,
}

fn arguments<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<Argument>, D::Error> {
    Vec::<serde_json::Value>::deserialize(input)?
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            super::object(value)
                .map_err(|error| serde::de::Error::custom(format!("arguments[{i}]: {error}")))
        })
        .collect()
}

pub(super) fn resolve(
    prompts: Vec<Located<Definition>>,
    metadata: &metadata_resolve::Metadata,
    settings: &mut McpSettings,
) -> Result<()> {
    let mut names = BTreeSet::new();
    for item in prompts {
        let prompt = item.definition;
        let at = format!("{}.definition '{}'", item.at, prompt.name);
        // The name is also a single URI authority and filesystem component.
        // Never normalize two spellings onto the same skill.
        ensure!(
            (1..=128).contains(&prompt.name.len())
                && !matches!(prompt.name.as_str(), "." | "..")
                && prompt
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')),
            "{at}: invalid name"
        );
        ensure!(
            names.insert(prompt.name.to_ascii_lowercase()),
            "{at}: duplicate or ambiguous name across subgraphs"
        );
        let mut roles = BTreeSet::new();
        for (index, name) in prompt.permissions.roles.iter().enumerate() {
            let role = Role::new(name);
            ensure!(
                metadata.roles.contains(&role),
                "{at}: permissions.roles[{index}]: unknown role '{name}'"
            );
            ensure!(
                roles.insert(role),
                "{at}: permissions.roles[{index}]: duplicate role '{name}'"
            );
        }
        ensure!(!roles.is_empty(), "{at}: permissions.roles is empty");
        Arc::make_mut(&mut settings.prompts)
            .compile(
                prompt.name,
                prompt.description,
                prompt
                    .arguments
                    .into_iter()
                    .map(|arg| (arg.name, arg.kind, arg.required)),
                &prompt.template,
                roles,
            )
            .map_err(|error| anyhow::anyhow!("{at}: {error}"))?;
    }
    Ok(())
}
