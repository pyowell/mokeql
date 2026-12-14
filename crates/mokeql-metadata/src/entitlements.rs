//! The supergraph declaration. The engine binds the source to its auth policy.
pub use super::document::source_json;
use anyhow::{Result, ensure};
use metadata_resolve::http::SerializableUrl;
use open_dds::{session_variables::SessionVariableName, types::InbuiltType};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provider {
    pub name: String,
    pub key: String,
    pub source: Source,
    pub mapping: Vec<Mapping>,
    #[serde(default = "default_bytes")]
    pub max_bytes_per_user: usize,
    #[serde(default = "default_entries")]
    pub max_entries_per_user: usize,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u32,
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u64,
    #[serde(default = "max_cache_bytes")]
    pub cache_bytes: usize,
    #[serde(default, deserialize_with = "super::present")]
    pub access_audit: Option<AccessAudit>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessAudit {
    pub journal: std::path::PathBuf,
    pub checkpoint: std::path::PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Source {
    File { path: String },
    Model(Model),
    Api(Api),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Api {
    #[serde(deserialize_with = "endpoint")]
    url: SerializableUrl,
    #[serde(deserialize_with = "super::object")]
    bearer_token: BearerToken,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Api(<redacted>)")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum BearerToken {
    ValueFromEnv(#[serde(deserialize_with = "env_name")] String),
    #[cfg(feature = "test-loopback")]
    #[serde(skip)]
    Fixture,
}

fn env_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let name = String::deserialize(d)?;
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return Err(serde::de::Error::custom(
            "invalid entitlement credential reference",
        ));
    }
    Ok(name)
}

fn endpoint<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SerializableUrl, D::Error> {
    let input = String::deserialize(d)?;
    let invalid = || serde::de::Error::custom("expected a fixed HTTPS entitlement endpoint");
    let url = SerializableUrl::new(&input).map_err(|_| invalid())?;
    if url.0.scheme() != "https"
        || !url.0.username().is_empty()
        || url.0.password().is_some()
        || url.0.query().is_some()
        || url.0.fragment().is_some()
        || input.chars().any(char::is_whitespace)
    {
        return Err(invalid());
    }
    Ok(url)
}

impl Api {
    pub fn url(&self) -> &SerializableUrl {
        &self.url
    }

    pub fn bearer_token(&self) -> Result<String> {
        match &self.bearer_token {
            BearerToken::ValueFromEnv(name) => std::env::var(name)
                .map_err(|_| anyhow::anyhow!("missing entitlement API credential")),
            #[cfg(feature = "test-loopback")]
            BearerToken::Fixture => Ok("synthetic-service".into()),
        }
    }

    // Integration tests and Callgrind link the library without cfg(test).
    // No metadata, even in a test build, can opt out of HTTPS.
    #[cfg(feature = "test-loopback")]
    pub fn loopback(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        Self {
            url: SerializableUrl::new(&format!("http://{address}/memberships")).unwrap(),
            bearer_token: BearerToken::Fixture,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model {
    pub name: String,
    #[serde(default, deserialize_with = "super::present")]
    pub argument: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    pub user_id_field: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mapping {
    pub field: String,
    #[serde(rename = "type")]
    pub scalar: InbuiltType,
    #[serde(default)]
    pub collect: bool,
    #[serde(deserialize_with = "target")]
    pub session_variable: SessionVariableName,
}

// SessionVariableName's derived Deserialize bypasses FromStr normalization.
fn target<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SessionVariableName, D::Error> {
    let name = String::deserialize(d)?;
    if !name.is_ascii() {
        return Err(serde::de::Error::custom("invalid entitlement target"));
    }
    Ok(name.parse().unwrap())
}

fn default_ttl() -> u64 {
    30
}
fn max_cache_bytes() -> usize {
    32 * 1024 * 1024
}

fn default_bytes() -> usize {
    64 * 1024
}
fn default_entries() -> usize {
    1000
}
fn default_timeout() -> u32 {
    500
}

pub(super) fn parse(value: Value) -> Result<Provider> {
    ensure!(
        value["source"]
            .as_object()
            .is_some_and(|s| s.len() == 1 && s.values().all(Value::is_object)),
        "expected one entitlement source object"
    );
    ensure!(
        value["mapping"]
            .as_array()
            .is_some_and(|m| !m.is_empty() && m.iter().all(Value::is_object)),
        "expected nonempty entitlement mapping"
    );
    ensure!(
        value.get("accessAudit").is_none_or(Value::is_object),
        "expected accessAudit to be an object"
    );
    let provider: Provider = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("invalid provider, source or mapping"))?;
    ensure!(
        !provider.name.trim().is_empty() && provider.key == "principal.userId",
        "expected a name and key principal.userId"
    );
    if let Source::Model(model) = &provider.source {
        ensure!(
            model.argument.is_some() != model.user_id_field.is_some(),
            "model requires exactly one argument or userIdField"
        );
    }
    ensure!(
        provider.mapping.iter().all(|m| !m.field.trim().is_empty()),
        "expected named entitlement fields"
    );
    ensure!(
        provider.max_bytes_per_user > 0 && provider.max_entries_per_user > 0,
        "entitlement limits must be positive"
    );
    if matches!(provider.source, Source::Api(_)) {
        ensure!(
            provider.max_bytes_per_user <= default_bytes()
                && provider.max_entries_per_user <= default_entries(),
            "entitlement API limits cannot exceed 65536 bytes or 1000 entries"
        );
    }
    ensure!(
        (1..=10_000).contains(&provider.timeout_ms),
        "entitlement timeoutMs must be between 1 and 10000"
    );
    ensure!(
        (30..=60).contains(&provider.ttl_seconds),
        "entitlement ttlSeconds must be between 30 and 60"
    );
    ensure!(
        provider.cache_bytes <= max_cache_bytes(),
        "entitlement cacheBytes exceeds 32 MiB"
    );
    Ok(provider)
}
