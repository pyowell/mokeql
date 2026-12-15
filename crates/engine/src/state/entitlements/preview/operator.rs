//! Verify only the primary JWT policy. Never forward headers, select a
//! caller-supplied role, or run the entitlement stage before durable intent.
use super::{
    super::{
        ResolvedAuthConfig,
        authn::{AuthConfig, AuthModeConfigV3},
    },
    Refused,
};
use authn_jwt::{
    auth,
    jwt::{AudienceValidationMode, JWTConfig, JWTKey, JWTTokenLocation},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hasura_authn_core::{
    self as core, Identity, Principal, Role, RoleAuthorization, SessionVariableList,
    SessionVariableValue,
};
pub(super) type Session = core::Session;
use mokeql_metadata::entitlements::source_json;
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Verifier {
    jwt: JWTConfig,
    resource: String,
    switch: bool,
}

pub(super) struct Operator {
    identity: Identity,
    pub principal: Principal,
    pub role: Role,
    pub scope: Arc<str>,
    expires: u64,
    marker: [u8; 32],
}

impl Verifier {
    pub fn new(auth: &ResolvedAuthConfig, resource: &str) -> Result<Self, Refused> {
        let AuthConfig::V4(config) = auth.auth_config() else {
            return Err(Refused);
        };
        let AuthModeConfigV3::Jwt(jwt) = &config.mode else {
            return Err(Refused);
        };
        let flags = auth.auth_config_flags();
        let url = reqwest::Url::parse(resource).map_err(|_| Refused)?;
        if flags.require_audience_validation != AudienceValidationMode::Required
            || !matches!(jwt.token_location, JWTTokenLocation::BearerAuthorization)
            || jwt.issuer.is_none()
            || matches!(&jwt.key, JWTKey::JwkFromUrl(url) if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some())
            || jwt
                .audience
                .as_ref()
                .is_none_or(|set| set.is_empty() || set.contains(resource))
            || config
                .mcp_oauth
                .as_ref()
                .is_some_and(|policy| policy.resource == resource)
            || config
                .alternative_modes
                .as_ref()
                .is_some_and(|modes| !modes.is_empty())
            || url.scheme() != "https"
            || url.as_str() != resource
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.path().ends_with("/mcp")
        {
            return Err(Refused);
        }
        // JWTConfig::clone starts with fresh decoding and verification state.
        let mut jwt = JWTConfig::clone(jwt);
        jwt.verified_token_cache = Some(authn_jwt::jwt::JWTVerifiedTokenCacheConfig {
            enabled: Some(false),
            ..Default::default()
        });
        Ok(Self {
            jwt,
            resource: resource.to_owned(),
            switch: flags.allow_switching_role,
        })
    }

    pub async fn verify(&self, client: &reqwest::Client, token: &str) -> Result<Operator, Refused> {
        let (identity, scope) =
            auth::authenticate_resource(client, &self.jwt, token, &self.resource, self.switch)
                .await
                .map_err(|_| Refused)?;
        // The resource verifier accepts matching audience arrays. Require
        // exactly one audience and retain signed expiry through release.
        let bytes = URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1).ok_or(Refused)?)
            .map_err(|_| Refused)?;
        let claims = source_json(&bytes).ok_or(Refused)?;
        let expires = claims["exp"].as_u64().ok_or(Refused)?;
        let scope = scope.ok_or(Refused)?;
        if claims["aud"].as_str() != Some(self.resource.as_str())
            || !scope.split(' ').any(|s| s == "mokeql:preview")
            || scope.split(' ').any(|s| {
                s == "offline_access"
                    || s.is_empty()
                    || !s.bytes().all(|b| matches!(b,b'!'|b'#'..=b'['|b']'..=b'~'))
            })
            || !matches!(identity, Identity::Specific { .. })
        {
            return Err(Refused);
        }
        let role = identity
            .get_role_authorization(None)
            .map_err(|_| Refused)?
            .role
            .clone();
        let principal = identity.principal().ok_or(Refused)?.clone();
        let operator = Operator {
            identity,
            principal,
            role,
            scope,
            expires,
            marker: auth::token_digest(token),
        };
        operator.check_time()?;
        Ok(operator)
    }
}

impl Operator {
    pub fn check_time(&self) -> Result<(), Refused> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Refused)?;
        (now.as_secs() < self.expires).then_some(()).ok_or(Refused)
    }
}

pub(super) fn frontend_allows(
    auth: &ResolvedAuthConfig,
    operation: super::Operation,
    role: &Role,
    scopes: &str,
) -> bool {
    let includes = |name: &str| scopes.split(' ').any(|token| token == name);
    matches!(operation, super::Operation::GraphqlQuery)
        || (includes("mokeql:read")
            && auth
                .mcp_oauth()
                .and_then(|(policy, _)| policy.role_scopes.as_ref())
                .is_none_or(|entries| {
                    entries
                        .iter()
                        .any(|mapping| mapping.role == *role && includes(&mapping.scope))
                }))
}

impl Operator {
    pub async fn session(
        &self,
        auth: &ResolvedAuthConfig,
        evidence: &super::VerifiedIdentity,
    ) -> Result<Session, super::Denied> {
        use super::Denied::Invalid;
        if evidence.principal != self.principal || evidence.role != self.role {
            return Err(Invalid);
        }
        let mut identity = self.identity.clone();
        auth.resolve_preview_operator(&mut identity, self.marker)
            .await?;
        let session = core::authorize_identity(&identity, &axum::http::HeaderMap::new())
            .map_err(|_| Invalid)?;
        let user = session
            .variables
            .get(&"x-mokeql-user-id".parse().unwrap())
            .and_then(SessionVariableValue::as_str);
        if user != Some(&evidence.user_id) || session.role != self.role {
            return Err(Invalid);
        }
        Ok(session)
    }
}

pub(super) fn target_session(target: super::VerifiedIdentity, values: super::Variables) -> Session {
    let mut session_variables: std::collections::HashMap<_, _> = values
        .into_iter()
        .map(|(name, value)| (name, SessionVariableValue::Parsed(value)))
        .collect();
    session_variables.insert(
        "x-mokeql-user-id".parse().unwrap(),
        SessionVariableValue::Parsed(target.user_id.into()),
    );
    RoleAuthorization {
        role: target.role,
        session_variables,
        allowed_session_variables_from_request: SessionVariableList::Some(
            std::collections::HashSet::new(),
        ),
    }
    .build_session(std::collections::BTreeMap::new())
}
