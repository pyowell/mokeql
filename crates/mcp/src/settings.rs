//! The settings the catalog is built with.
//! The loader resolves McpConfig against OpenDD at startup.

use metadata_resolve::Qualified;
use open_dds::{
    arguments::ArgumentName,
    relationships::RelationshipName,
    types::{CustomTypeName, FieldName},
};
use open_dds::{commands::CommandName, models::ModelName};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[path = "prompts.rs"]
pub(crate) mod prompts;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    pub models: BTreeMap<Qualified<ModelName>, Guidance>,
    pub types: BTreeMap<Qualified<CustomTypeName>, Guidance>,
    pub relationships: BTreeMap<(Qualified<CustomTypeName>, RelationshipName), Guidance>,
    pub commands: BTreeMap<Qualified<CommandName>, Guidance>,
    pub glossaries: BTreeMap<String, Vec<Term>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guidance {
    /// Source object path for operator diagnostics only.
    pub location: String,
    pub summary: Option<String>,
    pub when_to_use: Option<String>,
    pub when_not_to_use: Option<String>,
    pub business_rules: Vec<String>,
    pub arguments: BTreeMap<ArgumentName, String>,
    pub fields: BTreeMap<FieldName, String>,
    pub documents: Vec<Document>,
    pub max_rows: Option<u32>,
    pub required: Vec<FieldName>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub title: String,
    pub url: String,
    pub description: Option<String>,
    /// Empty only for a document explicitly marked global.
    pub scope: Scope,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Scope {
    pub models: Vec<Link>,
    pub commands: Vec<Qualified<CommandName>>,
    pub types: Vec<Qualified<CustomTypeName>>,
    pub relationships: Vec<(Qualified<CustomTypeName>, RelationshipName)>,
}

impl Guidance {
    pub fn add_document(
        &mut self,
        title: String,
        url: String,
        description: Option<String>,
    ) -> Option<&mut Scope> {
        let uri = url.parse::<http::Uri>().ok()?;
        if !matches!(uri.scheme_str(), Some("https" | "http"))
            || uri.host().is_none_or(str::is_empty)
            || uri.authority()?.as_str().contains('@')
        {
            return None;
        }
        self.documents.push(Document {
            title,
            url,
            description,
            scope: Scope::default(),
        });
        Some(&mut self.documents.last_mut()?.scope)
    }
}

pub type Link = (Qualified<ModelName>, Option<FieldName>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub term: String,
    pub definition: String,
    pub links: Vec<Link>,
}

impl Context {
    pub(crate) fn is_empty(&self) -> bool {
        self.models.is_empty()
            && self.types.is_empty()
            && self.commands.is_empty()
            && self.relationships.is_empty()
            && self.glossaries.is_empty()
    }
    pub fn add_term(&mut self, glossary: &str, term: String, definition: String, links: Vec<Link>) {
        self.glossaries
            .entry(glossary.to_owned())
            .or_default()
            .push(Term {
                term,
                definition,
                links,
            });
    }
}

/// How a role's tools are discovered (spec 10, "Tools generated from metadata").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    /// Per-model tools up to [`McpSettings::compact_threshold`] models the role
    /// sees, compact mode above it.
    Auto,
    /// Compact mode at any size.
    Compact,
    /// Per-model tools at any size.
    PerModel,
}

/// A resolved procedure and all its declared effects. Never a read tool.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WriteGrant {
    pub command: Qualified<CommandName>,
    pub touches: BTreeSet<Qualified<ModelName>>,
    pub destructive: bool,
}

impl WriteGrant {
    /// Preserve OpenDD spelling. V1 function tools collapse consecutive
    /// underscores and no model or compact tool has the `write_` prefix.
    pub fn tool_name(&self) -> Result<String, &'static str> {
        let name = format!("write_{}__{}", self.command.subgraph, self.command.name);
        if name.len() > crate::names::MAX_TOOL_NAME {
            return Err("write tool name exceeds the MCP limit of 128 characters");
        }
        Ok(name)
    }
}

/// What `Catalog::new` builds with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSettings {
    pub working_sets: Option<Arc<WorkingSets>>,
    /// Compiled once, before cloning the defaults for role overrides.
    pub prompts: Arc<prompts::Prompts>,
    /// Resolved once, shared by all role overrides.
    pub context: Arc<Context>,
    /// Per-model tools or compact mode.
    pub tool_mode: ToolMode,
    /// The number of models a role sees above which `ToolMode::Auto` gives compact mode.
    pub compact_threshold: usize,
    /// The row limit of a query tool when the call gives none.
    pub default_limit: u32,
    /// The largest row limit a query tool accepts.
    pub max_limit: u32,
    /// `ttlMs` of `server/discover` and the list results: how long a client may
    /// keep them.
    pub ttl_ms: u64,
    /// Descriptions are cut to this many characters when the catalog is built.
    pub max_description_chars: usize,
    /// Exposure can only remove models and commands from a role's view.
    pub excluded_models: BTreeSet<Qualified<ModelName>>,
    pub excluded_commands: BTreeSet<Qualified<CommandName>>,
    /// Only set on role overrides. Keyed by the reserved tool name.
    pub write_procedures: BTreeMap<String, Arc<WriteGrant>>,
}

impl McpSettings {
    pub const DEFAULT_TOOL_MODE: ToolMode = ToolMode::Auto;
    pub const DEFAULT_COMPACT_THRESHOLD: usize = 25;
    pub const DEFAULT_LIMIT: u32 = 50;
    pub const DEFAULT_MAX_LIMIT: u32 = 1_000;
    pub const DEFAULT_TTL_MS: u64 = 60_000;
    pub const DEFAULT_MAX_DESCRIPTION_CHARS: usize = 400;
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            working_sets: None,
            prompts: Arc::default(),
            context: Arc::default(),
            excluded_models: BTreeSet::new(),
            excluded_commands: BTreeSet::new(),
            write_procedures: BTreeMap::new(),
            tool_mode: Self::DEFAULT_TOOL_MODE,
            compact_threshold: Self::DEFAULT_COMPACT_THRESHOLD,
            default_limit: Self::DEFAULT_LIMIT,
            max_limit: Self::DEFAULT_MAX_LIMIT,
            ttl_ms: Self::DEFAULT_TTL_MS,
            max_description_chars: Self::DEFAULT_MAX_DESCRIPTION_CHARS,
        }
    }
}

/// No sizing defaults until ADR 0029 E. An incomplete policy is inert.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkingSets {
    #[serde(default)]
    pub roles: BTreeSet<String>,
    pub set_rows: Option<usize>,
    pub set_bytes: Option<usize>,
    pub memory_threshold: Option<usize>,
    pub max_leases: Option<usize>,
    pub principal_sets: Option<usize>,
    pub principal_rows: Option<usize>,
    pub principal_bytes: Option<usize>,
    pub node_bytes: Option<usize>,
}
