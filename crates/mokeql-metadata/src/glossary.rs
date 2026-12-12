//! Resolve all links before a term can enter the catalog.
use anyhow::{Result, ensure};
use mcp::McpSettings;
use metadata_resolve::{Metadata, Qualified};
use open_dds::{identifier::SubgraphName, models::ModelName, types::FieldName};
use serde::Deserialize;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    name: String,
    terms: Vec<Term>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Term {
    term: String,
    definition: String,
    #[serde(default)]
    relates_to: Vec<Link>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Link {
    model: ModelName,
    #[serde(default, deserialize_with = "super::present")]
    field: Option<FieldName>,
}

impl Link {
    pub fn resolve(
        self,
        metadata: &Metadata,
        graph: &SubgraphName,
    ) -> Result<(Qualified<ModelName>, Option<FieldName>)> {
        let name = Qualified::new(graph.clone(), self.model);
        let model = metadata
            .models
            .get(&name)
            .ok_or_else(|| anyhow::anyhow!("model: missing {name}"))?;
        if let Some(field) = &self.field {
            ensure!(
                metadata.object_types[&model.model.data_type]
                    .object_type
                    .fields
                    .contains_key(field),
                "field: missing {field} on {name}"
            );
        }
        Ok((name, self.field))
    }
}

impl Definition {
    pub fn resolve(
        self,
        metadata: &Metadata,
        settings: &mut McpSettings,
        graph: &SubgraphName,
        ambiguous: &BTreeSet<&Qualified<ModelName>>,
    ) -> Result<()> {
        let data = Arc::make_mut(&mut settings.context);
        ensure!(
            !self.name.is_empty()
                && self
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "definition.name: invalid resource name {}",
            self.name
        );
        ensure!(
            !data.glossaries.contains_key(&self.name),
            "definition.name: duplicate {}",
            self.name
        );
        ensure!(!self.terms.is_empty(), "definition.terms: empty glossary");
        let mut seen = BTreeSet::new();
        for (i, term) in self.terms.into_iter().enumerate() {
            ensure!(
                !term.term.trim().is_empty() && seen.insert(term.term.clone()),
                "definition.terms[{i}].term: empty or duplicate {}",
                term.term
            );
            ensure!(
                !term.definition.trim().is_empty(),
                "definition.terms[{i}].definition: empty"
            );
            let mut links = Vec::new();
            for (j, link) in term.relates_to.into_iter().enumerate() {
                let link = link
                    .resolve(metadata, graph)
                    .map_err(|err| anyhow::anyhow!("definition.terms[{i}].relatesTo[{j}].{err}"))?;
                ensure!(
                    !ambiguous.contains(&link.0),
                    "definition.terms[{i}].relatesTo[{j}]: ambiguous resource for {}",
                    link.0
                );
                links.push(link);
            }
            data.add_term(&self.name, term.term, term.definition, links);
        }
        Ok(())
    }
}
