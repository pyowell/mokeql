//! The MCP catalog: per role, the `server/discover` and list results as prebuilt
//! bytes, and the compiled tools.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write as _;

use bytes::Bytes;
use http::HeaderValue;
use indexmap::IndexMap;
use open_dds::permissions::Role;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::cards::{self, CardCache, ResourceMap, RoleResources};
use crate::compact;
use crate::decode::{Decoded, DecodedCall, ToolError};
use crate::decoded_calls::{CallCache, DecodedCalls};
use crate::jsonrpc::{LEGACY_PROTOCOL_VERSION, PROTOCOL_VERSION};
use crate::settings::prompts::{EXTENSION, RolePrompts};
use crate::settings::{McpSettings, ToolMode};
use crate::tools::{self, CompiledTool, Ctx, ModelCache, RoleTools};
use crate::visibility::{role_view, selectable_models};

/// What a request reads: every role's catalog, built once per metadata version.
///
/// A pure function of the resolved metadata and the settings. It holds no lock
/// and no per-request state.
#[derive(Debug)]
pub struct Catalog {
    pub working_sets: Option<std::sync::Arc<crate::WorkingSets>>,
    roles: BTreeMap<Role, RoleCatalog>,
    /// One per generation. Only a decoded tool call consults it.
    pub(crate) results: Option<std::sync::Arc<crate::ResultCache>>,
    /// What a role with no entry gets: discover with only `tools: {}`, and empty lists.
    unknown_role: RoleCatalog,
}

/// Something `Catalog::new` noticed while building. The catalog is still
/// built; what the warning names is left out of it (or cut).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Warning {
    /// Two tools of a role got the same name (two models or commands whose
    /// names are the same in snake_case): the later one is left out.
    ToolNameClash { role: Role, tool: String },
    /// A tool name longer than MCP's 128 characters: the tool is left out.
    ToolNameTooLong { role: Role, tool: String },
    /// A flat equality argument or a key argument whose name a fixed argument
    /// or another field already has: the flat argument (the field stays
    /// filterable through `where`) or the `get_<model>_by_<key>` tool is left
    /// out. For a command with an argument named `fields`, the tool takes no
    /// `fields` and returns every visible field.
    ArgumentNameClash {
        role: Role,
        tool: String,
        argument: String,
    },
    /// A description longer than `max_description_chars`, cut there.
    DescriptionCut { tool: String, what: String },
    /// A role's prompt and skill descriptors use a shortened description.
    PromptDescriptionCut { role: Role, prompt: String },
    /// Free text screened from an otherwise visible context or glossary.
    ContextWithheld { role: Role, location: String },
    /// Two models a role sees, of different subgraphs, share a name, so their
    /// cards would share a URI: the later one has no card.
    ResourceNameClash { role: Role, resource: String },
    /// A description in a context resource longer than
    /// `max_description_chars`, cut there.
    ResourceDescriptionCut { resource: String, what: String },
    /// A data connector link whose `argumentPresets` forward `Authorization`:
    /// a tool call never forwards it (forwarding the client's token to a
    /// connector is token passthrough), so the connector gets it from
    /// `/graphql` and not from `/mcp`.
    AuthorizationNotForwarded { data_connector: String },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::ToolNameClash { role, tool } => {
                write!(f, "role {role}: a second tool named {tool} is left out")
            }
            Warning::ToolNameTooLong { role, tool } => {
                write!(
                    f,
                    "role {role}: tool {tool} is left out: its name is over 128 characters"
                )
            }
            Warning::ArgumentNameClash {
                role,
                tool,
                argument,
            } => write!(
                f,
                "role {role}: tool {tool} has no argument {argument}: the name is taken"
            ),
            Warning::DescriptionCut { tool, what } => {
                write!(f, "tool {tool}: the {what} is cut to the maximum length")
            }
            Warning::PromptDescriptionCut { role, prompt } => {
                write!(f, "role {role}: the description of prompt {prompt} was cut")
            }
            Warning::ContextWithheld { role, location } => write!(
                f,
                "role {role}: {location} withheld because it mentions a hidden identifier"
            ),
            Warning::ResourceNameClash { role, resource } => {
                write!(
                    f,
                    "role {role}: a second model card named {resource} is left out"
                )
            }
            Warning::ResourceDescriptionCut { resource, what } => {
                write!(
                    f,
                    "resource {resource}: the {what} is cut to the maximum length"
                )
            }
            Warning::AuthorizationNotForwarded { data_connector } => write!(
                f,
                "data connector {data_connector}: its argumentPresets forward Authorization, \
                 which tool calls on /mcp never forward"
            ),
        }
    }
}

impl Warning {
    /// The warning as `role` gets it: a role-specific warning built for one
    /// role and reused by another names the other.
    pub(crate) fn for_role(self, role: &Role) -> Warning {
        match self {
            Warning::ArgumentNameClash { tool, argument, .. } => Warning::ArgumentNameClash {
                role: role.clone(),
                tool,
                argument,
            },
            Warning::ToolNameClash { tool, .. } => Warning::ToolNameClash {
                role: role.clone(),
                tool,
            },
            Warning::ToolNameTooLong { tool, .. } => Warning::ToolNameTooLong {
                role: role.clone(),
                tool,
            },
            Warning::ResourceNameClash { resource, .. } => Warning::ResourceNameClash {
                role: role.clone(),
                resource,
            },
            Warning::ContextWithheld { .. }
            | Warning::PromptDescriptionCut { .. }
            | Warning::DescriptionCut { .. }
            | Warning::ResourceDescriptionCut { .. }
            | Warning::AuthorizationNotForwarded { .. } => self,
        }
    }
}

impl Catalog {
    /// Install once on a newly built catalog, before publishing its generation.
    pub fn install_result_cache(
        &mut self,
        metadata: &std::sync::Arc<metadata_resolve::Metadata>,
        policies: impl IntoIterator<
            Item = (
                metadata_resolve::Qualified<open_dds::models::ModelName>,
                crate::ResultPolicy,
            ),
        >,
    ) {
        self.results = crate::call::cache::Runtime::new(metadata, policies);
    }

    /// Clone this handle at generation construction to share one store and byte budget.
    pub fn result_cache(&self) -> Option<&std::sync::Arc<crate::ResultCache>> {
        self.results.as_ref()
    }

    pub fn write_result_cache_metrics(&self, output: &mut String) {
        if let Some(cache) = &self.results {
            cache.write_metrics(output);
        }
    }

    /// Builds every role's catalog. It never touches the network.
    pub fn new(
        metadata: &metadata_resolve::Metadata,
        settings: &McpSettings,
    ) -> (Catalog, Vec<Warning>) {
        Self::with_role_settings(metadata, settings, &BTreeMap::new())
    }

    /// Each override is a complete set of settings resolved for that role.
    pub fn with_role_settings(
        metadata: &metadata_resolve::Metadata,
        settings: &McpSettings,
        roles: &BTreeMap<Role, McpSettings>,
    ) -> (Catalog, Vec<Warning>) {
        let mut warnings = BTreeSet::new();
        authorization_presets(metadata, &mut warnings);
        let mut cache = ModelCache::new();
        let mut cards = CardCache::new();
        let calls = CallCache::new();
        let context_types = std::cell::OnceCell::new();
        let roles = metadata
            .roles
            .iter()
            .enumerate()
            .map(|(index, role)| {
                // Each explicit override has a unique identity for this catalog's lifetime.
                let (settings, override_index) = roles
                    .get(role)
                    .map_or((settings, None), |s| (s, Some(index)));
                let selectable = selectable_models(metadata, role, settings);
                let per_model = match settings.tool_mode {
                    ToolMode::PerModel => true,
                    ToolMode::Auto => selectable.len() <= settings.compact_threshold,
                    ToolMode::Compact => false,
                };
                // Every role's view is built: its context resources need it in
                // either tool mode.
                let view = role_view(
                    metadata,
                    role,
                    selectable,
                    settings,
                    override_index,
                    &context_types,
                );
                let mut resources = cards::build(settings, role, &view, &mut cards, &mut warnings);
                let prompts = RolePrompts::build(role, settings, &mut resources, &mut warnings);
                let describe = std::mem::take(&mut resources.describe);
                let ctx = &mut Ctx {
                    metadata,
                    role,
                    settings,
                    warnings: &mut warnings,
                };
                let tools = if per_model {
                    tools::compile(ctx, &view, &mut cache)
                } else {
                    compact::compile(ctx, &view, describe)
                };
                (
                    role.clone(),
                    RoleCatalog::new(
                        settings,
                        MetadataRole::Known {
                            role,
                            resources,
                            prompts,
                        },
                        Some(tools),
                        calls.for_role(u32::try_from(index).unwrap_or(u32::MAX)),
                    ),
                )
            })
            .collect();
        let catalog = Catalog {
            working_sets: settings.working_sets.clone(),
            roles,
            results: None,
            unknown_role: RoleCatalog::new(
                settings,
                MetadataRole::Unknown,
                None,
                DecodedCalls::uncached(),
            ),
        };
        // The engine currently discards the returned MCP warnings. Surface
        // withheld context once per source and role during catalog construction.
        let warnings = warnings
            .into_iter()
            .inspect(|warning| {
                if matches!(warning, Warning::ContextWithheld { .. }) {
                    // A closed diagnostic stream must not abort startup.
                    let _ = writeln!(std::io::stderr().lock(), "Warning: {warning}");
                }
            })
            .collect();
        (catalog, warnings)
    }

    /// The catalog of `role`, or the empty one when metadata does not know the role.
    pub(crate) fn role(&self, role: &Role) -> &RoleCatalog {
        self.roles.get(role).unwrap_or(&self.unknown_role)
    }

    /// Decodes a call of `role`'s tool `tool` from its `arguments` object:
    /// ADR 0016's internal tool-decode seam, open for the decode benches. `None`
    /// when the role has no such tool, or when the tool is not one query
    /// (compact mode's `list_models`, `describe_model` and `query`). Not part
    /// of the engine's interface: `handle` decodes `tools/call` itself.
    #[doc(hidden)]
    pub fn decode_call(
        &self,
        role: &Role,
        tool: &str,
        arguments: &[u8],
    ) -> Option<Result<DecodedCall, ToolError>> {
        self.role(role)
            .tools
            .get(tool)
            .and_then(|tool| match tool.decode(arguments) {
                Ok(Decoded::Call(call)) => Some(Ok(call)),
                Ok(Decoded::Queries(_) | Decoded::Prebuilt(_)) => None,
                Err(error) => Some(Err(error)),
            })
    }
}

/// Warns about each data connector link whose `argumentPresets` forward
/// `Authorization`, as a model or command reading through it sees them.
fn authorization_presets(metadata: &metadata_resolve::Metadata, warnings: &mut BTreeSet<Warning>) {
    let forwards_authorization = |presets: &BTreeMap<_, metadata_resolve::ArgumentPresetValue>| {
        presets.values().any(|preset| {
            preset
                .http_headers
                .forward
                .iter()
                .any(|name| name.0 == http::header::AUTHORIZATION)
        })
    };
    let models = metadata.models.values().filter_map(|model| {
        let source = model.model.source.as_deref()?;
        forwards_authorization(&source.data_connector_link_argument_presets)
            .then(|| source.data_connector.name.to_string())
    });
    let commands = metadata.commands.values().filter_map(|command| {
        let source = command.command.source.as_deref()?;
        forwards_authorization(&source.data_connector_link_argument_presets)
            .then(|| source.data_connector.name.to_string())
    });
    warnings.extend(
        models
            .chain(commands)
            .map(|data_connector| Warning::AuthorizationNotForwarded { data_connector }),
    );
}

/// Whether a catalog is for a role of the metadata, with its context
/// resources, or the one a role it does not know gets.
enum MetadataRole<'a> {
    Known {
        role: &'a Role,
        resources: RoleResources,
        prompts: Option<Box<RolePrompts>>,
    },
    Unknown,
}

/// One role's prebuilt results and compiled tools.
#[derive(Debug)]
pub(crate) struct RoleCatalog {
    pub prompts: Option<Box<RolePrompts>>,
    pub discover: Prebuilt,
    pub tools_list: Prebuilt,
    pub resources_list: Prebuilt,
    pub resource_templates: Prebuilt,
    /// `resources/read` results by URI: `mokeql://schema` and the model cards.
    pub resources: ResourceMap,
    /// The tools of `tools_list`, by name, in listing order.
    pub tools: IndexMap<Box<str>, CompiledTool>,
    /// The catalog's decoded-call cache, as this role keys it.
    pub calls: DecodedCalls,
    /// The `initialize` result of a legacy-era request (dual-era, #106):
    /// 2025-11-25, the role's capabilities and `serverInfo`. A legacy list is
    /// the modern one's members ([`Prebuilt::legacy_members`]).
    pub legacy_initialize: Bytes,
}

impl RoleCatalog {
    fn new(
        settings: &McpSettings,
        role: MetadataRole<'_>,
        tools: Option<RoleTools>,
        calls: DecodedCalls,
    ) -> Self {
        let (name, prompts, resources, mut capabilities) = match role {
            MetadataRole::Known {
                role,
                prompts,
                resources,
            } => (
                Some(role),
                prompts,
                resources,
                json!({
                    "tools": { "listChanged": false },
                    "resources": { "listChanged": false },
                }),
            ),
            MetadataRole::Unknown => (
                None,
                None,
                RoleResources {
                    list: b"[]".to_vec(),
                    templates: b"[]".to_vec(),
                    read: ResourceMap::default(),
                    describe: IndexMap::new(),
                },
                json!({ "tools": {} }),
            ),
        };
        if prompts.is_some() {
            capabilities["prompts"] = json!({"listChanged": false});
        }
        let has_skills = prompts.as_ref().is_some_and(|p| p.skills.is_some());
        if has_skills {
            // mcpfs 48b359f indexes this map by key, even for static files.
            capabilities["extensions"] = json!({(EXTENSION): {"directoryRead": false}});
        }
        let discover = [
            ("supportedVersions", to_vec(&json!([PROTOCOL_VERSION]))),
            ("capabilities", to_vec(&capabilities)),
        ];
        let legacy_initialize = legacy_result(&[
            ("protocolVersion", to_vec(&json!(LEGACY_PROTOCOL_VERSION))),
            ("capabilities", to_vec(&capabilities)),
            ("serverInfo", to_vec(&server_info())),
        ]);
        let (tools, tools_array) = match tools {
            Some(RoleTools { tools, list }) => (tools, list),
            None => (IndexMap::new(), b"[]".to_vec()),
        };
        RoleCatalog {
            discover: Prebuilt::scoped_result(
                &discover,
                settings,
                name.filter(|_| prompts.is_some()),
            ),
            prompts,
            tools_list: Prebuilt::tools_list(tools_array, settings, name),
            resources_list: Prebuilt::scoped_result(
                &[("resources", resources.list)],
                settings,
                name.filter(|_| has_skills),
            ),
            resource_templates: Prebuilt::result(
                &[("resourceTemplates", resources.templates)],
                settings,
            ),
            resources: resources.read,
            tools,
            calls,
            legacy_initialize,
        }
    }
}

fn to_vec(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value serializes")
}

/// The server's identity: `{"name": "MokeQL", "version": …}`.
pub(crate) fn server_info() -> serde_json::Value {
    json!({
        "name": mokeql_brand::PRODUCT_NAME,
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// A 2025-11-25 result: `members` (each a key and its value's JSON) alone, with
/// none of 2026-07-28's `resultType`, `ttlMs`, `cacheScope` and `_meta`.
fn legacy_result(members: &[(&str, Vec<u8>)]) -> Bytes {
    let size: usize = members.iter().map(|(_, value)| value.len() + 32).sum();
    let mut body = Vec::with_capacity(size + 2);
    body.push(b'{');
    for (i, (key, value)) in members.iter().enumerate() {
        if i > 0 {
            body.push(b',');
        }
        serde_json::to_writer(&mut body, key).expect("writing to a Vec");
        body.push(b':');
        body.extend_from_slice(value);
    }
    body.push(b'}');
    Bytes::from(body)
}

/// What opens every 2026-07-28 result body, before its own members.
const RESULT_TYPE: &[u8] = br#"{"resultType":"complete""#;

/// A complete `result` object, as bytes, and the `ETag` of those bytes.
#[derive(Debug, Clone)]
pub(crate) struct Prebuilt {
    /// The bytes after `"result":`.
    pub body: Bytes,
    /// SHA-256 of the visible bytes and any role or policy scope.
    pub etag: HeaderValue,
    /// Where in `body` the method's own members are: between `resultType`
    /// and `ttlMs`, without the commas around them.
    members: std::ops::Range<usize>,
}

impl Prebuilt {
    fn tools_list(tools: Vec<u8>, settings: &McpSettings, role: Option<&Role>) -> Self {
        let members = [("tools", tools)];
        if settings.write_procedures.is_empty() || role.is_none() {
            return Self::result(&members, settings);
        }
        // Explicit overrides already isolate the model/card build keys. The
        // validator must also distinguish policies across catalog generations.
        // Only the read-only variant exists until write discovery is enabled.
        let mut hasher = Sha256::new();
        hasher.update(b"tools/list:read-only\0");
        hasher.update(
            serde_json::to_vec(&(role, &settings.write_procedures))
                .expect("qualified write grants serialize"),
        );
        Self::hashed_result(&members, settings, hasher)
    }

    /// `members` (each a key and its value's JSON) with what every 2026-07-28
    /// result of a cacheable method carries around them: `resultType` first,
    /// then `ttlMs`, `cacheScope` and the server's identity. `cacheScope` is
    /// `private` because the catalog is per role. A list has no `nextCursor`:
    /// every list is one page.
    pub(crate) fn result(members: &[(&str, Vec<u8>)], settings: &McpSettings) -> Self {
        Self::scoped_result(members, settings, None)
    }

    /// Existing catalogs keep their original byte-for-byte validators. A
    /// prompt-bearing response gets a distinct validator even if another
    /// role currently sees exactly the same prompts.
    pub(crate) fn scoped_result(
        members: &[(&str, Vec<u8>)],
        settings: &McpSettings,
        role: Option<&Role>,
    ) -> Self {
        let mut hasher = Sha256::new();
        if let Some(role) = role {
            hasher.update(role.0.as_bytes());
            hasher.update([0]);
        }
        Self::hashed_result(members, settings, hasher)
    }

    pub(crate) fn hashed_result(
        members: &[(&str, Vec<u8>)],
        settings: &McpSettings,
        hasher: Sha256,
    ) -> Self {
        let size: usize = members.iter().map(|(_, value)| value.len() + 32).sum();
        let mut body = Vec::with_capacity(size + 192);
        body.extend_from_slice(RESULT_TYPE);
        for (key, value) in members {
            body.push(b',');
            serde_json::to_writer(&mut body, key).expect("writing to a Vec");
            body.push(b':');
            body.extend_from_slice(value);
        }
        let member_range = (RESULT_TYPE.len() + 1).min(body.len())..body.len();
        write!(
            body,
            r#","ttlMs":{},"cacheScope":"private","_meta":"#,
            settings.ttl_ms
        )
        .expect("writing to a Vec");
        serde_json::to_writer(
            &mut body,
            &json!({ "io.modelcontextprotocol/serverInfo": server_info() }),
        )
        .expect("writing to a Vec");
        body.push(b'}');
        let digest = hasher.chain_update(&body).finalize();
        let mut etag = String::with_capacity(2 + 2 * digest.len());
        etag.push('"');
        for byte in digest {
            etag.push(char::from(HEX[usize::from(byte >> 4)]));
            etag.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        etag.push('"');
        let etag = HeaderValue::try_from(etag).expect("a quoted hex string is a header value");
        Self {
            body: Bytes::from(body),
            etag,
            members: member_range,
        }
    }

    /// The result's own members, as a 2025-11-25 result holds them inside its
    /// braces: `body` without `resultType`, `ttlMs`, `cacheScope` and `_meta`.
    /// A slice of `body`, never a copy, so a legacy list costs no memory and
    /// no build time (dual-era, #106).
    pub(crate) fn legacy_members(&self) -> Bytes {
        self.body.slice(self.members.clone())
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";
