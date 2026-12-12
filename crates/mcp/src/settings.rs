//! The settings the catalog is built with.
//! The loader resolves McpConfig against OpenDD at startup.

use metadata_resolve::Qualified;
use open_dds::{commands::CommandName, models::ModelName};
use std::collections::BTreeSet;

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

/// What `Catalog::new` builds with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSettings {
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
            excluded_models: BTreeSet::new(),
            excluded_commands: BTreeSet::new(),
            tool_mode: Self::DEFAULT_TOOL_MODE,
            compact_threshold: Self::DEFAULT_COMPACT_THRESHOLD,
            default_limit: Self::DEFAULT_LIMIT,
            max_limit: Self::DEFAULT_MAX_LIMIT,
            ttl_ms: Self::DEFAULT_TTL_MS,
            max_description_chars: Self::DEFAULT_MAX_DESCRIPTION_CHARS,
        }
    }
}
