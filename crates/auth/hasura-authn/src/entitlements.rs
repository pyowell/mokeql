//! Mandatory authorization after authentication (ADR 0031). One stage per
//! provider and metadata generation, shared across every authentication mode.
use super::{Identity, Principal, ResolvedAuthConfig, SessionVariableName, SessionVariableValue};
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

#[derive(Debug, thiserror::Error)]
#[error("Entitlement resolution denied")]
pub struct Denied;

pub type Variables = BTreeMap<SessionVariableName, serde_json::Value>;
pub type Resolution<'a> = Pin<Box<dyn Future<Output = Result<Variables, Denied>> + Send + 'a>>;

/// Supply the complete typed map for this exact lookup, or deny. Adapters
/// enforce source types and limits before returning. Empty lists are valid.
pub trait EntitlementResolver: Send + Sync {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a>;
}

const USER_ID: &str = "x-mokeql-user-id";
pub(super) const MARKER: &str = "x-mokeql-token-marker";

/// No policy may fall back to caller or authentication variables.
#[derive(Default, Clone, Copy)]
pub enum FailurePolicy {
    #[default]
    Deny,
}

pub struct EntitlementStage {
    pub on_failure: FailurePolicy,
    user_id: SessionVariableName,
    metadata_version: u64,
    targets: BTreeSet<SessionVariableName>,
    resolver: Box<dyn EntitlementResolver>,
}

impl EntitlementStage {
    pub(super) fn webhook_marker(
        response: &mut super::AuthenticateResponse,
        emulate: Option<&super::Role>,
    ) -> Result<Option<TokenMarker>, Denied> {
        let Identity::Specific {
            principal,
            default_role,
            allowed_roles,
        } = &mut response.identity
        else {
            return Err(Denied);
        };
        let role = allowed_roles.get_mut(default_role).ok_or(Denied)?;
        let marker = role
            .session_variables
            .remove(&MARKER.parse::<SessionVariableName>().unwrap())
            .map(|value| {
                let id = value
                    .as_str()
                    .filter(|s| {
                        !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
                    })
                    .ok_or(Denied)?;
                Ok::<_, Denied>(TokenMarker::Webhook(id.to_owned()))
            })
            .transpose()?;
        // Explicit webhook baggage is arbitrary, and may echo grant values
        // under unrelated names. Only validated trace mappings may propagate.
        response.baggage.clear();
        if Some(&*default_role) == emulate {
            response.identity = Identity::RoleEmulationEnabled(
                default_role.clone(),
                principal.take(),
                std::collections::HashMap::new(),
            );
        }
        Ok(marker)
    }

    pub(super) async fn apply(
        &self,
        identity: &mut Identity,
        marker: Option<TokenMarker>,
    ) -> Result<(), Denied> {
        let jwt = matches!(marker, Some(TokenMarker::Jwt(_)));
        let values = match self.resolve(identity, marker).await {
            Ok(values) => values,
            Err(Denied) => match self.on_failure {
                FailurePolicy::Deny => return Err(Denied),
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
        let values = self
            .resolver
            .resolve(Lookup {
                principal: identity.principal().ok_or(Denied)?,
                marker,
                metadata_version: self.metadata_version,
            })
            .await?;
        if !values.keys().eq(self.targets.iter()) || values.values().any(serde_json::Value::is_null)
        {
            return Err(Denied);
        }
        Ok(values)
    }

    pub fn new<'a>(
        metadata_version: u64,
        targets: impl IntoIterator<Item = &'a str>,
        resolver: impl EntitlementResolver + 'static,
    ) -> Result<Self, &'static str> {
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
        Ok(Self {
            on_failure: FailurePolicy::default(),
            user_id: USER_ID.parse().unwrap(),
            metadata_version,
            targets: names,
            resolver: Box::new(resolver),
        })
    }
}

impl ResolvedAuthConfig {
    pub fn has_entitlements(&self) -> bool {
        self.entitlements.is_some()
    }

    pub fn with_entitlements(
        mut self,
        stage: EntitlementStage,
    ) -> Result<(Self, Vec<super::Warning>), &'static str> {
        let mut namespace = false;
        for jwt in super::jwt_modes(&self.auth_config) {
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
        if let super::AuthConfig::V4(config) = &self.auth_config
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
                    matches!(key.as_str(), USER_ID | mokeql_brand::PRINCIPAL_FIELD | MARKER)
                        || stage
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
