//! Fresh issuer evidence for authorized test-as-user (ADR 0031, G8).
use super::{api::PrincipalClient, authn::entitlements::Principal};
use mokeql_metadata::entitlements::{Api, source_json};
use open_dds::permissions::Role;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use tokio::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("Preview denied")]
pub struct Denied;

/// Reviewed deployment settings, parsed separately from editable metadata.
pub struct Config(Declaration);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Declaration {
    endpoint: Api,
    expected_tenant: String,
    resource: String,
    role_scopes: BTreeMap<Role, Vec<String>>,
}

fn valid_name(name: &str) -> bool {
    Principal::valid_part(name) && name == name.trim() && name != "*"
}

// One OAuth scope-token per element, as in the protected MCP role policy.
fn scope_set(scopes: &[String]) -> Option<BTreeSet<&str>> {
    let mut seen = BTreeSet::new();
    let valid = !scopes.is_empty()
        && scopes.iter().all(|scope| {
            !scope.is_empty()
                && scope != "offline_access"
                && scope
                    .bytes()
                    .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
                && seen.insert(scope.as_str())
        });
    valid.then_some(seen)
}

impl Config {
    #[cfg(test)]
    pub(super) fn use_loopback(&mut self, address: std::net::SocketAddr) {
        self.0.endpoint = Api::loopback(address);
    }

    #[cfg(all(unix, any(test, feature = "private-preview")))]
    pub(super) fn tenant(&self) -> &str {
        &self.0.expected_tenant
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, Denied> {
        let object = source_json(bytes).ok_or(Denied)?;
        if !object["endpoint"].is_object() {
            return Err(Denied);
        }
        let config: Declaration = serde_json::from_value(object).map_err(|_| Denied)?;
        if !valid_name(&config.expected_tenant)
            || !valid_name(&config.resource)
            || config.role_scopes.is_empty()
            || config
                .role_scopes
                .iter()
                .any(|(role, scopes)| !valid_name(&role.0) || scope_set(scopes).is_none())
        {
            return Err(Denied);
        }
        Ok(Self(config))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reply {
    issuer: String,
    #[serde(rename = "userId")]
    subject: String,
    tenant: String,
    active: bool,
    default_role: Role,
    resource: String,
    scopes: Vec<String>,
    #[serde(rename = "x-mokeql-user-id")]
    user_id: String,
}

/// The principal comes from the issuer and subject. The separate user ID
/// is only for the trusted Session variable.
#[non_exhaustive]
pub struct VerifiedIdentity {
    pub principal: Principal,
    pub tenant: String,
    pub role: Role,
    pub scopes: Vec<String>,
    pub user_id: String,
}

pub struct IssuerLookup(Option<Binding>);

struct Binding {
    http: PrincipalClient,
    config: Declaration,
}

#[cfg(all(unix, any(test, feature = "private-preview")))]
impl IssuerLookup {
    pub(super) fn resource_for(&self, issuer: &str, source: Option<&Api>) -> Option<&str> {
        let bound = self.0.as_ref()?;
        (bound.http.issuer() == issuer
            && source.is_none_or(|api| bound.config.endpoint.independent_of(api)))
        .then_some(bound.config.resource.as_str())
    }

    pub(super) fn permits(&self, role: &Role, scope: &str) -> bool {
        self.0
            .as_ref()
            .and_then(|b| b.config.role_scopes.get(role))
            .is_some_and(|required| {
                required
                    .iter()
                    .all(|s| scope.split(' ').any(|token| token == s))
            })
    }
}

impl IssuerLookup {
    /// Supply the pinned JWT issuer. Absence installs no client.
    pub fn bind(issuer: &str, config: Option<Config>) -> Result<Self, Denied> {
        let Some(Config(config)) = config else {
            return Ok(Self(None));
        };
        if !valid_name(issuer) {
            return Err(Denied);
        }
        let http = PrincipalClient::new(&config.endpoint, issuer.to_owned()).map_err(|_| Denied)?;
        Ok(Self(Some(Binding { http, config })))
    }

    /// Call for both principals after grant authorization and durable intent.
    /// Pass the same absolute attempt deadline and the reviewed grant tenant.
    pub async fn verify(
        &self,
        subject: &str,
        grant_tenant: &str,
        deadline: Instant,
    ) -> Result<VerifiedIdentity, Denied> {
        self.verify_timed(subject, grant_tenant, deadline)
            .await
            .map_err(|_| Denied)
    }

    // Keep the timing distinction inside the protected journal only.
    pub(super) async fn verify_timed(
        &self,
        subject: &str,
        grant_tenant: &str,
        deadline: Instant,
    ) -> Result<VerifiedIdentity, super::Denied> {
        let binding = self.0.as_ref().ok_or(super::Denied::Invalid)?;
        let now = Instant::now();
        if now >= deadline {
            return Err(super::Denied::Timeout);
        }
        if grant_tenant != binding.config.expected_tenant || !Principal::valid_part(subject) {
            return Err(super::Denied::Invalid);
        }
        let deadline = deadline.min(now + Duration::from_millis(500));
        binding
            .http
            .lookup(subject, 65_536, deadline, |bytes| {
                binding
                    .verify_reply(subject, bytes)
                    .ok_or(super::Denied::Invalid)
            })
            .await
    }
}

impl Binding {
    fn verify_reply(&self, subject: &str, bytes: &[u8]) -> Option<VerifiedIdentity> {
        // Struct deserialization alone also accepts a positional array.
        let object = source_json(bytes).filter(serde_json::Value::is_object)?;
        let reply: Reply = serde_json::from_value(object).ok()?;
        if reply.issuer != self.http.issuer()
            || reply.subject != subject
            || reply.tenant != self.config.expected_tenant
            || !reply.active
            || reply.resource != self.config.resource
            || !Principal::valid_part(&reply.user_id)
        {
            return None;
        }
        let required = self.config.role_scopes.get(&reply.default_role)?;
        let granted = scope_set(&reply.scopes)?;
        if !required
            .iter()
            .all(|scope| granted.contains(scope.as_str()))
        {
            return None;
        }
        Some(VerifiedIdentity {
            principal: Principal::from_verified(&reply.issuer, subject)?,
            tenant: reply.tenant,
            role: reply.default_role,
            scopes: reply.scopes,
            user_id: reply.user_id,
        })
    }
}

#[cfg(test)]
mod tests;
