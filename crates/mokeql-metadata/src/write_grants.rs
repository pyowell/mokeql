//! Compile role-local McpConfig grants after both exposure filters (ADR 0030).

use anyhow::{Result, ensure};
use mcp::{McpSettings, WriteGrant};
use metadata_resolve::{Metadata, Qualified};
use open_dds::{
    commands::{CommandName, DataConnectorCommand},
    identifier::{Identifier, SubgraphName},
    permissions::Role,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Reload logs only a static stage. Startup also identifies the offending
/// reference. Keep the two separate even when adding role and index context.
#[derive(Debug)]
pub(super) struct InvalidGrant {
    stage: &'static str,
    detail: String,
}

impl std::fmt::Display for InvalidGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.stage, self.detail)
    }
}

impl std::error::Error for InvalidGrant {}

pub(super) fn invalid(stage: &'static str, detail: String) -> InvalidGrant {
    InvalidGrant { stage, detail }
}

/// Safe to log on reload even if the metadata contains sensitive values.
pub fn validation_stage(error: &anyhow::Error, fallback: &'static str) -> &'static str {
    error
        .downcast_ref::<InvalidGrant>()
        .map_or(fallback, |err| err.stage)
}

pub(super) fn procedures<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Vec<WriteProcedure>, D::Error> {
    Vec::<Value>::deserialize(input)?
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            super::object(value)
                .map_err(|error| serde::de::Error::custom(format!("writeProcedures[{i}]: {error}")))
        })
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteProcedure {
    command: String,
    touches: Vec<String>,
    #[serde(default = "destructive")]
    destructive: bool,
}

fn destructive() -> bool {
    true
}

fn qualified<T: From<Identifier> + std::fmt::Display>(value: &str) -> Result<Qualified<T>> {
    let malformed = || {
        invalid(
            "writeProcedures (expected an exact subgraph:name)",
            format!("'{value}'"),
        )
    };
    let (graph, name) = value.split_once(':').ok_or_else(malformed)?;
    Ok(Qualified::new(
        SubgraphName::try_new(graph).map_err(|_| malformed())?,
        Identifier::new(name).map_err(|_| malformed())?.into(),
    ))
}

impl WriteProcedure {
    fn resolve(
        self,
        metadata: &Metadata,
        role: &Role,
        settings: &McpSettings,
    ) -> Result<WriteGrant> {
        let name = &self.command;
        let key = qualified::<CommandName>(name)?;
        let command = metadata
            .commands
            .get(&key)
            .ok_or_else(|| invalid("writeProcedures (unknown command)", name.clone()))?;
        ensure!(
            command
                .command
                .source
                .as_ref()
                .is_some_and(|s| matches!(s.source, DataConnectorCommand::Procedure(_))),
            invalid("writeProcedures (expected a procedure)", name.clone())
        );
        ensure!(
            !settings.excluded_commands.contains(&key),
            invalid("writeProcedures (excluded by exposure)", name.clone())
        );
        ensure!(
            command
                .permissions
                .by_role
                .get(role)
                .is_some_and(|p| p.allow_execution),
            invalid(
                "writeProcedures (denied by CommandPermissions)",
                name.clone()
            )
        );
        ensure!(
            !self.touches.is_empty(),
            invalid("writeProcedures (touches must be nonempty)", name.clone())
        );
        let mut touches = BTreeSet::new();
        for (i, model) in self.touches.iter().enumerate() {
            let target = qualified(model).map_err(|e| {
                let message = format!("touches[{i}]: {e}");
                e.context(message)
            })?;
            ensure!(
                metadata.models.contains_key(&target),
                invalid(
                    "writeProcedures (unknown model)",
                    format!("touches[{i}] '{model}'")
                )
            );
            ensure!(
                touches.insert(target),
                invalid(
                    "writeProcedures (duplicate model)",
                    format!("touches[{i}] '{model}'")
                )
            );
        }
        Ok(WriteGrant {
            command: key,
            touches,
            destructive: self.destructive,
        })
    }
}

/// One canonical effect declaration per tool, shared only with explicit grantees.
#[derive(Default)]
pub(super) struct Grants(BTreeMap<String, (Role, Arc<WriteGrant>)>);

impl Grants {
    pub(super) fn add(
        &mut self,
        entry: WriteProcedure,
        metadata: &Metadata,
        role: &Role,
        settings: &mut McpSettings,
    ) -> Result<()> {
        let grant = entry.resolve(metadata, role, settings)?;
        let name = format!("{}:{}", grant.command.subgraph, grant.command.name);
        let tool = grant.tool_name().map_err(|error| {
            invalid(
                "writeProcedures (invalid tool name)",
                format!("'{name}': {error}"),
            )
        })?;
        let shared = if let Some((other, existing)) = self.0.get(&tool) {
            ensure!(
                existing.command == grant.command,
                invalid(
                    "writeProcedures (tool name collision)",
                    format!(
                        "'{tool}' with '{}:{}'",
                        existing.command.subgraph, existing.command.name
                    )
                )
            );
            ensure!(
                !settings.write_procedures.contains_key(&tool),
                invalid("writeProcedures (duplicate command)", name)
            );
            ensure!(
                **existing == grant,
                invalid(
                    "writeProcedures (conflicting effects)",
                    format!("'{name}' with role '{other}'")
                )
            );
            Arc::clone(existing)
        } else {
            let shared = Arc::new(grant);
            self.0
                .insert(tool.clone(), (role.clone(), Arc::clone(&shared)));
            shared
        };
        settings.write_procedures.insert(tool, shared);
        Ok(())
    }

    pub(super) fn check_connectors(self) -> Result<()> {
        // Neither supported NDC version attests to ADR 0030's preview, atomic
        // precondition and receipt contract. Only a trusted adapter (ticket C)
        // can verify it and the declared effects, never a metadata flag.
        if let Some((role, grant)) = self.0.values().next() {
            let detail = format!(
                "McpConfig role '{role}', '{}:{}'",
                grant.command.subgraph, grant.command.name
            );
            ensure!(
                grant.destructive,
                invalid(
                    "writeProcedures (destructive=false requires verified additive effects)",
                    detail
                )
            );
            anyhow::bail!(invalid(
                "writeProcedures (connector lacks safe preview, conditional execution and atomic receipt guarantees)",
                detail
            ));
        }
        Ok(())
    }
}
