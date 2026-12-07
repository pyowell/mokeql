//! The MCP catalog: per role, the `server/discover` and list results as prebuilt bytes.

use std::collections::BTreeMap;
use std::fmt;

use bytes::Bytes;
use http::HeaderValue;
use open_dds::permissions::Role;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::jsonrpc::PROTOCOL_VERSION;
use crate::settings::McpSettings;

/// What a request reads: every role's catalog, built once per metadata version.
///
/// A pure function of the resolved metadata and the settings. It holds no lock
/// and no per-request state.
#[derive(Debug)]
pub struct Catalog {
    roles: BTreeMap<Role, RoleCatalog>,
    /// What a role with no entry gets: discover with only `tools: {}`, and empty lists.
    unknown_role: RoleCatalog,
}

/// Something `Catalog::new` noticed while building: a model skipped for a role,
/// a name collision, a description cut. None yet: tools arrive with #96.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::pedantic)] // its empty-enum lint, until #96 adds the first warning
pub enum Warning {}

impl fmt::Display for Warning {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {}
    }
}

impl Catalog {
    /// Builds every role's catalog. It never touches the network.
    pub fn new(
        metadata: &metadata_resolve::Metadata,
        settings: &McpSettings,
    ) -> (Catalog, Vec<Warning>) {
        let roles = metadata
            .roles
            .iter()
            .map(|role| {
                (
                    role.clone(),
                    RoleCatalog::new(settings, MetadataRole::Known),
                )
            })
            .collect();
        let catalog = Catalog {
            roles,
            unknown_role: RoleCatalog::new(settings, MetadataRole::Unknown),
        };
        (catalog, Vec::new())
    }

    /// The catalog of `role`, or the empty one when metadata does not know the role.
    pub(crate) fn role(&self, role: &Role) -> &RoleCatalog {
        self.roles.get(role).unwrap_or(&self.unknown_role)
    }
}

/// Whether a catalog is for a role of the metadata, or the one a role it does not know gets.
#[derive(Clone, Copy)]
enum MetadataRole {
    Known,
    Unknown,
}

/// One role's prebuilt results.
#[derive(Debug)]
pub(crate) struct RoleCatalog {
    pub discover: Prebuilt,
    pub tools_list: Prebuilt,
    pub resources_list: Prebuilt,
    pub resource_templates: Prebuilt,
}

impl RoleCatalog {
    fn new(settings: &McpSettings, role: MetadataRole) -> Self {
        // The lists are empty until tools (#96) and resources (#101) arrive.
        let capabilities = match role {
            MetadataRole::Known => json!({
                "tools": { "listChanged": false },
                "resources": { "listChanged": false },
            }),
            MetadataRole::Unknown => json!({ "tools": {} }),
        };
        let mut discover = serde_json::Map::new();
        discover.insert("supportedVersions".into(), json!([PROTOCOL_VERSION]));
        discover.insert("capabilities".into(), capabilities);
        RoleCatalog {
            discover: Prebuilt::result(discover, settings),
            tools_list: Prebuilt::list("tools", settings),
            resources_list: Prebuilt::list("resources", settings),
            resource_templates: Prebuilt::list("resourceTemplates", settings),
        }
    }
}

/// A complete `result` object, as bytes, and the `ETag` of those bytes.
#[derive(Debug, Clone)]
pub(crate) struct Prebuilt {
    /// The bytes after `"result":`.
    pub body: Bytes,
    /// A SHA-256 of `body`: it changes only when what the role sees changes.
    pub etag: HeaderValue,
}

impl Prebuilt {
    /// A list result with no items and no `nextCursor`: every list is one page.
    fn list(items: &str, settings: &McpSettings) -> Self {
        let mut fields = serde_json::Map::new();
        fields.insert(items.into(), Value::Array(Vec::new()));
        Self::result(fields, settings)
    }

    /// `fields` with what every 2026-07-28 result of a cacheable method carries
    /// around them: `resultType` first, then `ttlMs`, `cacheScope` and the server's
    /// identity. `cacheScope` is `private` because the catalog is per role.
    fn result(fields: serde_json::Map<String, Value>, settings: &McpSettings) -> Self {
        let mut result = serde_json::Map::new();
        result.insert("resultType".into(), json!("complete"));
        result.extend(fields);
        result.insert("ttlMs".into(), json!(settings.ttl_ms));
        result.insert("cacheScope".into(), json!("private"));
        result.insert(
            "_meta".into(),
            json!({
                "io.modelcontextprotocol/serverInfo": {
                    "name": mokeql_brand::PRODUCT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        );
        let body = serde_json::to_vec(&Value::Object(result)).expect("a JSON value serializes");
        Self::new(Bytes::from(body))
    }

    fn new(body: Bytes) -> Self {
        let digest = Sha256::digest(&body);
        let mut etag = String::with_capacity(2 + 2 * digest.len());
        etag.push('"');
        for byte in digest {
            etag.push(char::from(HEX[usize::from(byte >> 4)]));
            etag.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        etag.push('"');
        let etag = HeaderValue::try_from(etag).expect("a quoted hex string is a header value");
        Self { body, etag }
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";
