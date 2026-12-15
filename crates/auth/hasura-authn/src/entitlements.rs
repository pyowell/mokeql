//! Mandatory authorization after authentication (ADR 0031). One stage per
//! provider and metadata generation, shared across every authentication mode.
pub type Principal = super::Principal;
use super::{Identity, ResolvedAuthConfig, SessionVariableName, SessionVariableValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::Arc,
};

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum TokenMarker {
    Jwt([u8; 32]),
    Webhook(String),
}

impl std::fmt::Debug for TokenMarker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenMarker([redacted])")
    }
}

pub struct Lookup<'a> {
    pub marker: Option<TokenMarker>,
    pub principal: &'a Principal,
    pub metadata_version: u64,
}

/// Keep diagnostic categories bounded. Only overflow has a distinct wire error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Denied {
    #[error("Entitlement resolution denied")]
    Invalid,
    #[error("Entitlement resolution denied")]
    Missing,
    #[error("Entitlement resolution denied")]
    Malformed,
    #[error("Entitlement resolution denied")]
    Unavailable,
    #[error("Entitlement resolution denied")]
    Timeout,
    #[error("ENTITLEMENTS_TOO_LARGE")]
    TooLarge,
}

pub type Variables = BTreeMap<SessionVariableName, serde_json::Value>;
pub type Resolution<'a> = Pin<Box<dyn Future<Output = Result<Variables, Denied>> + Send + 'a>>;

/// Supply the complete typed map for this exact lookup, or deny. Adapters
/// enforce source types and limits before returning. Empty lists are valid.
pub trait EntitlementResolver: Send + Sync {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a>;

    /// Only an immutable, publication-fenced source can supply an independent
    /// resolver without grant caching or shared fills (ADR 0029).
    fn working_sets(&self) -> Option<Box<dyn EntitlementResolver>> {
        None
    }

    fn audits_access(&self) -> bool {
        false
    }

    fn missing_principal(
        &self,
        _version: u64,
    ) -> Option<Pin<Box<dyn Future<Output = ()> + Send + '_>>> {
        None
    }
    fn retire(&self) {}
    fn write_metrics(&self, _out: &mut String) {}
}

const USER_ID: &str = "x-mokeql-user-id";
pub(super) use super::webhook::TOKEN_MARKER_FIELD as MARKER;

/// No policy may fall back to caller or authentication variables.
#[derive(Default, Clone, Copy)]
pub enum FailurePolicy {
    #[default]
    Deny,
}

/// Publication-time provenance, independent of resolver capabilities and
/// metric labels. Unknown sources cannot qualify for private snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    File,
    Model,
    Api,
    Unknown,
}

pub struct EntitlementStage {
    pub source: SourceKind,
    pub on_failure: FailurePolicy,
    user_id: SessionVariableName,
    metadata_version: u64,
    targets: BTreeSet<SessionVariableName>,
    resolver: Box<dyn EntitlementResolver>,
}

impl EntitlementStage {
    pub(super) async fn apply(
        &self,
        identity: &mut Identity,
        marker: Option<TokenMarker>,
    ) -> Result<(), Denied> {
        let jwt = matches!(marker, Some(TokenMarker::Jwt(_)));
        let values = match self.resolve(identity, marker).await {
            Ok(values) => values,
            Err(reason) => match self.on_failure {
                FailurePolicy::Deny => return Err(reason),
            },
        };
        // build_session overlays these trusted values after client input.
        let variables = values
            .iter()
            .map(|(name, value)| (name.clone(), SessionVariableValue::Parsed(value.clone())));
        match identity {
            Identity::RoleEmulationEnabled(_, _, trusted) => trusted.extend(variables),
            Identity::Specific { allowed_roles, .. } => {
                for role in allowed_roles.values_mut() {
                    if jwt {
                        // Namespace claims have no statically enumerable names.
                        role.session_variables.retain(|name, value| {
                            name == &self.user_id
                                && value.as_str().is_some_and(|id| !id.trim().is_empty())
                        });
                    }
                    role.session_variables.extend(variables.clone());
                }
            }
        }
        Ok(())
    }

    async fn resolve(
        &self,
        identity: &Identity,
        marker: Option<TokenMarker>,
    ) -> Result<Variables, Denied> {
        let Some(principal) = identity.principal() else {
            if let Some(record) = self.resolver.missing_principal(self.metadata_version) {
                record.await;
            }
            return Err(Denied::Invalid);
        };
        let values = self
            .resolver
            .resolve(Lookup {
                principal,
                marker,
                metadata_version: self.metadata_version,
            })
            .await?;
        if !values.keys().eq(self.targets.iter()) || values.values().any(serde_json::Value::is_null)
        {
            return Err(Denied::Invalid);
        }
        Ok(values)
    }

    pub fn new<'a>(
        metadata_version: u64,
        targets: impl IntoIterator<Item = &'a str>,
        resolver: impl EntitlementResolver + 'static,
    ) -> Result<Self, &'static str> {
        let names = Self::validate_targets(targets)?;
        Ok(Self {
            source: SourceKind::Unknown,
            on_failure: FailurePolicy::default(),
            user_id: USER_ID.parse().unwrap(),
            metadata_version,
            targets: names,
            resolver: Box::new(resolver),
        })
    }

    pub fn validate_targets<'a>(
        targets: impl IntoIterator<Item = &'a str>,
    ) -> Result<BTreeSet<SessionVariableName>, &'static str> {
        let mut names = BTreeSet::new();
        for target in targets {
            let key = target.trim().to_ascii_lowercase();
            if !key.starts_with(mokeql_brand::NAME_PREFIX)
                || key.len() == mokeql_brand::NAME_PREFIX.len()
                || axum::http::HeaderName::from_bytes(key.as_bytes()).is_err()
                || matches!(
                    key.as_str(),
                    USER_ID
                        | MARKER
                        | mokeql_brand::PRINCIPAL_FIELD
                        | mokeql_brand::ROLE_SESSION_VARIABLE
                        | mokeql_brand::JWT_DEFAULT_ROLE_CLAIM
                        | mokeql_brand::JWT_ALLOWED_ROLES_CLAIM
                )
                || !names.insert(key.parse().unwrap())
            {
                return Err(
                    "Expected unique x-mokeql-* entitlement targets outside identity and role claims",
                );
            }
        }
        if names.is_empty() {
            return Err("Expected at least one entitlement target");
        }
        Ok(names)
    }
}

impl ResolvedAuthConfig {
    /// Only provider-free policies have no source.
    pub fn entitlement_source(&self) -> Option<SourceKind> {
        self.entitlements.as_ref().map(|stage| stage.source)
    }

    /// Build once at HTTP route publication. An unsupported provider must
    /// never become provider-free.
    pub fn working_set_policy(&self) -> Option<Self> {
        let mut policy = self.verification_policy();
        if let Some(stage) = &self.entitlements {
            policy.entitlements = Some(Arc::new(EntitlementStage {
                source: stage.source,
                resolver: stage.resolver.working_sets()?,
                targets: stage.targets.clone(),
                user_id: stage.user_id.clone(),
                metadata_version: stage.metadata_version,
                on_failure: stage.on_failure,
            }));
        }
        Some(policy)
    }

    /// The private listener verifies the resource token before intent.
    /// Only after acknowledgement may it enter the ordinary audited stage.
    pub async fn resolve_preview_operator(
        &self,
        identity: &mut Identity,
        digest: [u8; 32],
    ) -> Result<(), Denied> {
        self.entitlements
            .as_ref()
            .ok_or(Denied::Invalid)?
            .apply(identity, Some(TokenMarker::Jwt(digest)))
            .await
    }

    /// A subject-only index cannot distinguish two verifying authorities.
    pub fn entitlement_issuer(&self) -> Result<String, &'static str> {
        use super::{AuthConfig, AuthModeConfig, AuthModeConfigV3};
        let issuer = |mode: &AuthModeConfigV3| match mode {
            AuthModeConfigV3::Jwt(jwt) => jwt.issuer.clone(),
            AuthModeConfigV3::Webhook(hook) => hook.principal_issuer().map(str::to_owned),
            AuthModeConfigV3::NoAuth(_) => None,
        };
        let primary = match self.auth_config() {
            AuthConfig::V1(super::AuthConfigV1 { mode, .. })
            | AuthConfig::V2(super::AuthConfigV2 { mode }) => match mode {
                AuthModeConfig::Jwt(jwt) => jwt.issuer.clone(),
                AuthModeConfig::Webhook(hook) => hook.principal_issuer.clone(),
                AuthModeConfig::NoAuth(_) => None,
            },
            AuthConfig::V3(config) => issuer(&config.mode),
            AuthConfig::V4(config) => issuer(&config.mode),
        };
        let mut issuers = primary.into_iter().collect::<Vec<_>>();
        if let AuthConfig::V4(config) = self.auth_config() {
            issuers.extend(
                config
                    .alternative_modes
                    .iter()
                    .flatten()
                    .filter_map(|m| issuer(&m.config)),
            );
        }
        if issuers.len() != 1 || !Principal::valid_part(&issuers[0]) {
            return Err("EntitlementProvider requires one unambiguous principal issuer");
        }
        Ok(issuers.remove(0))
    }

    /// Reuse verification keys and token cache but never a retired stage.
    pub fn verification_policy(&self) -> Self {
        Self {
            auth_config: Arc::clone(&self.auth_config),
            auth_config_flags: self.auth_config_flags,
            entitlements: None,
        }
    }

    pub fn retire_entitlements(&self) {
        if let Some(stage) = &self.entitlements {
            stage.resolver.retire();
        }
    }

    pub fn write_entitlement_metrics(&self, out: &mut String) {
        if let Some(stage) = &self.entitlements {
            stage.resolver.write_metrics(out);
        }
    }

    pub fn audits_access(&self) -> bool {
        self.entitlements
            .as_ref()
            .is_some_and(|stage| stage.resolver.audits_access())
    }

    pub fn has_entitlements(&self) -> bool {
        self.entitlements.is_some()
    }

    pub fn with_entitlements(
        mut self,
        stage: EntitlementStage,
    ) -> Result<(Self, Vec<super::Warning>), &'static str> {
        let mut namespace = false;
        for jwt in super::jwt_modes(self.auth_config()) {
            namespace |= matches!(jwt.claims_config, super::jwt::JWTClaimsConfig::Namespace(_));
            if let super::jwt::JWTClaimsConfig::Locations(map) = &jwt.claims_config
                && map.custom_claims.keys().any(|key| {
                    !matches!(
                        key.to_string().as_str(),
                        USER_ID | mokeql_brand::ROLE_SESSION_VARIABLE
                    )
                })
            {
                return Err(
                    "With entitlements, JWT claim mappings may select roles and x-mokeql-user-id only. Move permission claims to the provider.",
                );
            }
        }
        if let super::AuthConfig::V4(config) = self.auth_config()
            && config
                .session_variable_to_trace_attribute_map
                .iter()
                .flatten()
                .any(|mapping| {
                    let key = mapping
                        .session_variable
                        .to_string()
                        .trim()
                        .to_ascii_lowercase();
                    matches!(
                        key.as_str(),
                        USER_ID | mokeql_brand::PRINCIPAL_FIELD | MARKER
                    ) || stage
                        .targets
                        .contains(&key.parse::<SessionVariableName>().unwrap())
                })
        {
            return Err(
                "Entitlement targets, identity and token markers cannot be mapped to trace attributes",
            );
        }
        self.entitlements = Some(Arc::new(stage));
        let warnings = if namespace {
            vec![super::Warning::RestrictedJwtNamespace]
        } else {
            Vec::new()
        };
        Ok((self, warnings))
    }
}

impl std::fmt::Debug for EntitlementStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntitlementStage")
            .field("metadata_version", &self.metadata_version)
            .finish_non_exhaustive()
    }
}
