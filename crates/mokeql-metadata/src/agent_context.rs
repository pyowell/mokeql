//! Resolve an AgentContext in its declaring subgraph.
use anyhow::{Result, ensure};
use metadata_resolve::{Metadata, Qualified};
use open_dds::{
    arguments::ArgumentName,
    commands::CommandName,
    identifier::SubgraphName,
    models::ModelName,
    relationships::RelationshipName,
    types::{CustomTypeName, FieldName},
};
use serde::Deserialize;
use std::fmt::Write as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::{Resolved, glossary::Link};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Definition {
    target: Target,
    summary: Option<String>,
    when_to_use: Option<String>,
    when_not_to_use: Option<String>,
    #[serde(default)]
    business_rules: Vec<String>,
    #[serde(default)]
    fields: BTreeMap<FieldName, Column>,
    #[serde(default)]
    outside_docs: Vec<Document>,
    #[serde(default)]
    arguments: BTreeMap<ArgumentName, String>,
    #[serde(default, deserialize_with = "super::object")]
    guardrails: Guardrails,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum Target {
    Model(ModelName),
    Command(CommandName),
    Type(CustomTypeName),
    Relationship {
        #[serde(rename = "sourceType")]
        source_type: CustomTypeName,
        name: RelationshipName,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Column {
    meaning: String,
    unit: Option<String>,
    #[serde(default)]
    synonyms: Vec<String>,
}

#[derive(Default, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Guardrails {
    #[serde(default, deserialize_with = "super::present")]
    max_rows: Option<u32>,
    #[serde(default)]
    required_filters: Vec<FieldName>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    title: String,
    url: String,
    description: Option<String>,
    #[serde(default)]
    global: bool,
    #[serde(default, deserialize_with = "super::present")]
    scope: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum DocumentTarget {
    Link(Link),
    Entity(Target),
}

fn bind<K: Ord + std::fmt::Debug, V: Default>(map: &mut BTreeMap<K, V>, key: K) -> Result<&mut V> {
    ensure!(
        !map.contains_key(&key),
        "definition.target: duplicate {key:?}"
    );
    Ok(map.entry(key).or_default())
}

impl Definition {
    pub fn resolve(
        self,
        metadata: &Metadata,
        resolved: &mut Resolved,
        graph: &SubgraphName,
        location: &str,
        ambiguous: &BTreeSet<&Qualified<ModelName>>,
    ) -> Result<()> {
        for model in ambiguous {
            let ty = &metadata.models[*model].model.data_type;
            let affected = match &self.target {
                Target::Model(name) => &model.subgraph == graph && &model.name == name,
                Target::Type(name)
                | Target::Relationship {
                    source_type: name, ..
                } => &ty.subgraph == graph && &ty.name == name,
                Target::Command(_) => false,
            };
            ensure!(
                !affected,
                "definition.target: ambiguous resource for {model}"
            );
        }
        let data = Arc::make_mut(&mut resolved.defaults.context);
        if !matches!(self.target, Target::Model(_)) {
            ensure!(
                self.guardrails.max_rows.is_none() && self.guardrails.required_filters.is_empty(),
                "definition.guardrails: only supported on models"
            );
        }
        let mut object = None;
        let mut arguments = BTreeSet::new();
        let guidance = match self.target {
            Target::Model(name) => {
                let model = Qualified::new(graph.clone(), name);
                let target = metadata
                    .models
                    .get(&model)
                    .ok_or_else(|| anyhow::anyhow!("definition.target.model: missing {model}"))?;
                let ty = &metadata.object_types[&target.model.data_type];
                ensure!(
                    self.guardrails.max_rows != Some(0),
                    "definition.guardrails.maxRows must be positive"
                );
                let mut seen = BTreeSet::new();
                for (i, field) in self.guardrails.required_filters.iter().enumerate() {
                    let at = format!("definition.guardrails.requiredFilters[{i}]");
                    ensure!(seen.insert(field), "{at}: duplicate {field}");
                    ensure!(
                        target
                            .filter_expression_type
                            .as_ref()
                            .is_some_and(|filter| filter.fields.scalar_fields.contains_key(field)),
                        "{at}: {model} has no comparable scalar {field}"
                    );
                    for (role, permission) in &target.permissions.by_role {
                        let excluded = resolved
                            .roles
                            .get(role)
                            .map_or(&resolved.defaults.excluded_models, |s| &s.excluded_models);
                        if permission.select.is_some()
                            && !excluded.contains(&model)
                            && let Some(output) = ty.type_output_permissions.by_role.get(role)
                        {
                            ensure!(
                                output.allowed_fields.contains(field),
                                "{at}: unsatisfiable for role {role} on {model}"
                            );
                        }
                    }
                }
                object = Some(ty);
                arguments.extend(target.model.arguments.keys());
                bind(&mut data.models, model)?
            }
            Target::Command(name) => {
                let command = Qualified::new(graph.clone(), name);
                let target = metadata.commands.get(&command).ok_or_else(|| {
                    anyhow::anyhow!("definition.target.command: missing {command}")
                })?;
                arguments.extend(target.command.arguments.keys());
                let mut output = &target.command.output_type;
                while let metadata_resolve::QualifiedBaseType::List(inner) = &output.underlying_type
                {
                    output = inner;
                }
                if let metadata_resolve::QualifiedBaseType::Named(
                    metadata_resolve::QualifiedTypeName::Custom(ty),
                ) = &output.underlying_type
                {
                    object = metadata.object_types.get(ty);
                }
                bind(&mut data.commands, command)?
            }
            Target::Type(name) => {
                let ty = Qualified::new(graph.clone(), name);
                object = Some(
                    metadata
                        .object_types
                        .get(&ty)
                        .ok_or_else(|| anyhow::anyhow!("definition.target.type: missing {ty}"))?,
                );
                bind(&mut data.types, ty)?
            }
            Target::Relationship { source_type, name } => {
                let ty = Qualified::new(graph.clone(), source_type);
                ensure!(
                    metadata
                        .object_types
                        .get(&ty)
                        .is_some_and(|t| t.relationship_fields.contains_key(&name)),
                    "definition.target.relationship: missing {ty}.{name}"
                );
                bind(&mut data.relationships, (ty, name))?
            }
        };
        for argument in self.arguments.keys() {
            ensure!(
                arguments.contains(argument),
                "definition.arguments.{argument}: missing argument"
            );
        }
        guidance.location = format!("{location}.definition");
        guidance.arguments = self.arguments;
        ensure!(
            self.summary
                .as_ref()
                .is_none_or(|text| !text.trim().is_empty()),
            "definition.summary: empty"
        );
        guidance.summary = self.summary;
        guidance.when_to_use = self.when_to_use;
        guidance.when_not_to_use = self.when_not_to_use;
        guidance.business_rules = self.business_rules;
        guidance.max_rows = self.guardrails.max_rows;
        guidance.required = self.guardrails.required_filters;
        for (name, column) in self.fields {
            ensure!(
                object.is_some_and(|ty| ty.object_type.fields.contains_key(&name)),
                "definition.fields.{name}: missing field"
            );
            ensure!(
                !column.meaning.trim().is_empty(),
                "definition.fields.{name}.meaning: empty"
            );
            let mut text = column.meaning;
            if let Some(unit) = column.unit {
                let _ = write!(text, " (unit: {unit})");
            }
            if !column.synonyms.is_empty() {
                let _ = write!(text, " (also: {})", column.synonyms.join(", "));
            }
            guidance.fields.insert(name, text);
        }
        for (i, doc) in self.outside_docs.into_iter().enumerate() {
            let at = format!("definition.outsideDocs[{i}]");
            ensure!(!doc.title.trim().is_empty(), "{at}.title: empty");
            ensure!(
                matches!((doc.global, &doc.scope), (true, None))
                    || (!doc.global && doc.scope.as_ref().is_some_and(|s| !s.is_empty())),
                "{at}.scope: mark global or provide a nonempty scope"
            );
            let scope = guidance
                .add_document(doc.title, doc.url, doc.description)
                .ok_or_else(|| anyhow::anyhow!("{at}.url: expected an HTTP(S) URL with a host"))?;
            for (j, link) in doc.scope.unwrap_or_default().into_iter().enumerate() {
                let path = format!("{at}.scope[{j}]");
                let link =
                    serde_json::from_value(link).map_err(|err| anyhow::anyhow!("{path}: {err}"))?;
                match link {
                    DocumentTarget::Link(link) => scope.models.push(
                        link.resolve(metadata, graph)
                            .map_err(|err| anyhow::anyhow!("{path}.{err}"))?,
                    ),
                    DocumentTarget::Entity(Target::Command(name)) => {
                        let key = Qualified::new(graph.clone(), name);
                        ensure!(
                            metadata.commands.contains_key(&key),
                            "{path}.command: missing {key}"
                        );
                        scope.commands.push(key);
                    }
                    DocumentTarget::Entity(Target::Type(name)) => {
                        let key = Qualified::new(graph.clone(), name);
                        ensure!(
                            metadata.object_types.contains_key(&key),
                            "{path}.type: missing {key}"
                        );
                        scope.types.push(key);
                    }
                    DocumentTarget::Entity(Target::Relationship { source_type, name }) => {
                        let ty = Qualified::new(graph.clone(), source_type);
                        ensure!(
                            metadata
                                .object_types
                                .get(&ty)
                                .is_some_and(|t| t.relationship_fields.contains_key(&name)),
                            "{path}.relationship: missing {ty}.{name}"
                        );
                        scope.relationships.push((ty, name));
                    }
                    DocumentTarget::Entity(Target::Model(_)) => {
                        anyhow::bail!("{path}: invalid model link")
                    }
                }
            }
        }
        Ok(())
    }
}
