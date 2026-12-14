// MokeQL modified this upstream file: the example JWT claims location is the default claims namespace, from mokeql-brand, and the session variable example uses x-mokeql-*; the webhook header examples send the user agent mokeql; resolving the auth config builds each JWT mode's keys and caches once (ADR 0020, section 3), keeps the principal outside trace mappings and separates JWT and webhook issuers before the shared entitlement stage and keeps its validated auth policy immutable
pub mod entitlements;
use std::{fmt::Display, str::FromStr};

use all_or_list::AllOrList;
use axum::http::HeaderMap;
use hasura_authn_core::{AuthenticateResponse, Identity, Principal, Role, SessionVariableValue};
use hasura_authn_jwt::{auth as jwt_auth, jwt};
use hasura_authn_noauth as noauth;
use hasura_authn_webhook::webhook;
use open_dds::session_variables::SessionVariableName;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd)]
#[serde(rename_all = "camelCase")]
#[schemars(title = "AuthModeConfig")]
/// The configuration for the authentication mode to use - webhook, JWT or NoAuth.
pub enum AuthModeConfig {
    Webhook(webhook::AuthHookConfig),
    Jwt(Box<jwt::JWTConfig>),
    NoAuth(noauth::NoAuthConfig),
}

#[derive(Serialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd, Deserialize)]
#[serde(tag = "version", content = "definition")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[opendd(as_versioned_with_definition)]
#[opendd(json_schema(title = "AuthConfig"))]
/// Definition of the authentication configuration used by the API server.
pub enum AuthConfig {
    /// Definition of the authentication configuration v1, used by the API server.
    #[opendd(json_schema(title = "AuthConfigV1"))]
    V1(AuthConfigV1),
    /// Definition of the authentication configuration v2, used by the API server.
    #[opendd(json_schema(title = "AuthConfigV2"))]
    V2(AuthConfigV2),
    // Definition of the authentication configuration v3, used by the API server.
    #[opendd(json_schema(title = "AuthConfigV3"))]
    V3(AuthConfigV3),
    // Definition of the authentication configuration v4, used by the API server.
    #[opendd(json_schema(title = "AuthConfigV4"))]
    V4(AuthConfigV4),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, opendds_derive::OpenDd, JsonSchema)]
#[schemars(
    title = "AlternativeMode",
    description = "An alternative authentication mode"
)]
/// Alternative Authentication Modes
pub struct AlternativeMode {
    identifier: String,
    config: AuthModeConfigV3,
}

#[derive(Serialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "AuthConfigV4")]
#[schemars(example = "AuthConfigV4::example")]
/// Definition of the authentication configuration v4, used by the API server.
pub struct AuthConfigV4 {
    pub mode: AuthModeConfigV3,
    /// Protect HTTP MCP with bearer tokens issued for its public resource.
    #[opendd(rename = "mcpOAuth")]
    #[serde(rename = "mcpOAuth", skip_serializing_if = "Option::is_none")]
    pub mcp_oauth: Option<McpOAuth>,
    #[schemars(title = "Alternative Modes")]
    #[schemars(description = "Optional alternative authentication modes")]
    pub alternative_modes: Option<Vec<AlternativeMode>>,
    /// Optional mapping of session variables to trace attributes.
    /// When configured, the specified session variable values will be
    /// extracted after authentication and propagated as trace context
    /// to downstream services. Works with all auth modes (JWT, webhook, noAuth).
    /// For webhook auth, explicitly returned baggage values take precedence
    /// over values from this mapping for the same key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_variable_to_trace_attribute_map:
        Option<Vec<SessionVariableToTraceAttributeMapping>>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, opendds_derive::OpenDd)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// OAuth protection for HTTP MCP using the primary JWT issuer and JWKS.
pub struct McpOAuth {
    /// Exact public HTTPS endpoint, including any proxy prefix and /mcp.
    pub resource: String,
    /// If present, only these roles can use MCP. Each requires its scope in addition to mokeql:read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_scopes: Option<Vec<RoleScope>>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, opendds_derive::OpenDd)]
#[serde(deny_unknown_fields)]
/// An allowed MCP role and the scope required to select it.
pub struct RoleScope {
    /// A role that the token must also allow.
    pub role: Role,
    /// One OAuth scope, checked together with mokeql:read.
    pub scope: String,
}

impl ResolvedAuthConfig {
    /// Use only the configured primary issuer. The ordinary mode selector must
    /// never be consulted for a protected request.
    pub async fn authenticate_mcp(
        &self,
        client: &reqwest::Client,
        token: &str,
        headers: &HeaderMap,
        check_scope: impl FnOnce(&Role, Option<&str>) -> Result<(), jwt_auth::ResourceError>,
    ) -> Result<(AuthenticateResponse, Option<std::sync::Arc<str>>), jwt_auth::ResourceError> {
        let (policy, jwt) = self
            .mcp_oauth()
            .ok_or(jwt_auth::ResourceError::Unavailable)?;
        let (mut identity, scope) = jwt_auth::authenticate_resource(
            client,
            jwt,
            token,
            &policy.resource,
            self.auth_config_flags.allow_switching_role,
        )
        .await?;
        if let Some(stage) = &self.entitlements {
            // The stage cannot change role selection. Reject ambiguous input
            // before either the scope check or session construction.
            let mut roles = headers.get_all(mokeql_brand::ROLE_SESSION_VARIABLE).iter();
            let role = roles
                .next()
                .map(|value| value.to_str().map(Role::new))
                .transpose()
                .map_err(|_| jwt_auth::ResourceError::RoleDenied)?;
            if roles.next().is_some() {
                return Err(jwt_auth::ResourceError::RoleDenied);
            }
            let selected = identity
                .get_role_authorization(role.as_ref())
                .map_err(|_| jwt_auth::ResourceError::RoleDenied)?;
            check_scope(&selected.role, scope.as_deref())?;
            stage
                .apply(
                    &mut identity,
                    Some(entitlements::TokenMarker::Jwt(jwt_auth::token_digest(
                        token,
                    ))),
                )
                .await
                .map_err(|reason| match reason {
                    entitlements::Denied::TooLarge => jwt_auth::ResourceError::EntitlementsTooLarge,
                    _ => jwt_auth::ResourceError::EntitlementDenied,
                })?;
        }
        Ok((
            self.with_trace_attributes(AuthenticateResponse::new(identity)),
            scope,
        ))
    }

    pub fn downgrade_policy(&self) -> WeakVerificationPolicy {
        WeakVerificationPolicy {
            auth: std::sync::Arc::downgrade(&self.auth_config),
            flags: self.auth_config_flags,
        }
    }

    pub fn auth_config_flags(&self) -> AuthConfigFlags {
        self.auth_config_flags
    }

    pub fn auth_config(&self) -> &AuthConfig {
        &self.auth_config
    }

    /// Test transports can substitute a loopback key URL only before a
    /// provider is attached. An installed policy is never mutable.
    #[doc(hidden)]
    pub fn unbound_auth_config_mut(&mut self) -> Option<&mut AuthConfig> {
        if self.has_entitlements() {
            return None;
        }
        std::sync::Arc::get_mut(&mut self.auth_config)
    }

    pub fn mcp_oauth(&self) -> Option<(&McpOAuth, &jwt::JWTConfig)> {
        match self.auth_config() {
            AuthConfig::V4(AuthConfigV4 {
                mode: AuthModeConfigV3::Jwt(jwt),
                mcp_oauth: Some(policy),
                ..
            }) => Some((policy, jwt)),
            _ => None,
        }
    }

    /// Recover the exact token authenticated on the ordinary HTTP path. Only
    /// use with the identity and unchanged headers from the same request.
    /// At load we reject issuer collisions across all modes, including hooks.
    pub fn authenticated_jwt(&self, principal: &Principal, headers: &HeaderMap) -> Option<String> {
        let config = jwt_modes(self.auth_config())
            .find(|jwt| jwt.issuer.as_deref() == Some(principal.issuer()))?;
        jwt::get_authorization_token(&config.token_location, headers).ok()
    }
}

/// Mapping of a session variable to a trace attribute.
/// The session variable value from the authenticated identity will be
/// propagated as a trace attribute to downstream services.
#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug, opendds_derive::OpenDd)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "SessionVariableToTraceAttributeMapping")]
pub struct SessionVariableToTraceAttributeMapping {
    /// The session variable name (e.g. "x-mokeql-tenant-id").
    pub session_variable: SessionVariableName,
    /// The trace attribute key to use when propagating this value
    /// (e.g. "tenant-id").
    pub trace_attribute: String,
}

impl AuthConfigV4 {
    fn example() -> Self {
        open_dds::traits::OpenDd::deserialize(
            serde_json::json!(
                {
                    "mode": {
                        "webhook": {
                            "method": "GET",
                            "url": {
                                "value": "http://auth_hook:3060/validate-request"
                            },
                            "customHeadersConfig": {
                                "headers": {
                                    "forward": ["Authorization"],
                                    "additional": {
                                        "user-agent": "mokeql"
                                    }
                                }
                            }
                        }
                    },
                    "alternativeModes": [
                        {
                            "identifier": "internal",
                            "config": {
                                "jwt": {
                                    "claimsConfig": {
                                        "namespace": {
                                            "claimsFormat": "Json",
                                            "location": format!("/{}", mokeql_brand::JWT_DEFAULT_NAMESPACE)
                                        }
                                    },
                                    "tokenLocation": {
                                        "type": "BearerAuthorization"
                                    },
                                    "key": {
                                        "fixed": {
                                            "algorithm": "HS256",
                                            "key": {
                                                "valueFromEnv": "AUTH_SECRET"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    ]
                }
            ),
            jsonpath::JSONPath::new(),
        )
        .unwrap()
    }
}

#[derive(Serialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "AuthConfigV3")]
#[schemars(example = "AuthConfigV3::example")]
/// Definition of the authentication configuration v3, used by the API server.
pub struct AuthConfigV3 {
    pub mode: AuthModeConfigV3,
}

impl AuthConfigV3 {
    fn example() -> Self {
        open_dds::traits::OpenDd::deserialize(
            serde_json::json!(
                {
                    "mode": {
                        "webhook": {
                            "method": "GET",
                            "url": {
                                "value": "http://auth_hook:3060/validate-request"
                            },
                            "customHeadersConfig": {
                                "headers": {
                                    "forward": ["Authorization"],
                                    "additional": {
                                        "user-agent": "mokeql"
                                    }
                                }
                            }
                        }
                    }
                }
            ),
            jsonpath::JSONPath::new(),
        )
        .unwrap()
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd)]
#[serde(rename_all = "camelCase")]
#[schemars(title = "AuthModeConfigV3")]
/// The configuration for the authentication mode to use - webhook, JWT or NoAuth.
pub enum AuthModeConfigV3 {
    Webhook(webhook::AuthHookConfigV3),
    Jwt(Box<jwt::JWTConfig>),
    NoAuth(noauth::NoAuthConfig),
}

#[derive(Serialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "AuthConfigV2")]
#[schemars(example = "AuthConfigV2::example")]
/// Definition of the authentication configuration v2, used by the API server.
pub struct AuthConfigV2 {
    pub mode: AuthModeConfig,
}

impl AuthConfigV2 {
    fn example() -> Self {
        open_dds::traits::OpenDd::deserialize(
            serde_json::json!(
                {
                    "mode": {
                      "webhook": {
                        "url": "http://auth_hook:3060/validate-request",
                        "method": "Post"
                      }
                    }
                }
            ),
            jsonpath::JSONPath::new(),
        )
        .unwrap()
    }
}

#[derive(Serialize, Debug, Clone, JsonSchema, PartialEq, opendds_derive::OpenDd, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "AuthConfigV1")]
#[schemars(example = "AuthConfigV1::example")]
/// Definition of the authentication configuration v1, used by the API server.
pub struct AuthConfigV1 {
    pub allow_role_emulation_by: Option<Role>,
    pub mode: AuthModeConfig,
}

impl AuthConfigV1 {
    fn example() -> Self {
        open_dds::traits::OpenDd::deserialize(
            serde_json::json!(
                {
                    "allowRoleEmulationBy": "admin",
                    "mode": {
                      "webhook": {
                        "url": "http://auth_hook:3060/validate-request",
                        "method": "Post"
                      }
                    }
                }
            ),
            jsonpath::JSONPath::new(),
        )
        .unwrap()
    }
}

/// Warnings for the user raised during auth config generation
/// These are things that don't break the build, but may do so in future
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum Warning {
    #[error(
        "With entitlements, JWT namespace claims other than role selection and x-mokeql-user-id are ignored. Move permissions to the provider."
    )]
    RestrictedJwtNamespace,
    #[error(
        "AuthConfig v1 is deprecated. `allowRoleEmulationBy` has been removed. Please consider upgrading to AuthConfig v4."
    )]
    PleaseUpgradeV1ToV4,
    #[error("AuthConfig v2 is deprecated. Please consider upgrading to AuthConfig v4.")]
    PleaseUpgradeV2ToV4,
    #[error("AuthConfig v3 is deprecated. Please consider upgrading to AuthConfig v4.")]
    PleaseUpgradeV3ToV4,
    #[error("Header '{0}', used in the auth config, is not a valid header name")]
    InvalidHeaderName(String),
    #[error("Header value '{0}' is not a valid header value for header '{1}' in the auth config")]
    InvalidHeaderValue(String, String),
}

impl Warning {
    pub fn should_be_an_error(&self, flags: &open_dds::flags::OpenDdFlags) -> bool {
        match self {
            Warning::InvalidHeaderName(_) | Warning::InvalidHeaderValue(_, _) => {
                flags.contains(open_dds::flags::Flag::DisallowInvalidHeadersInAuthConfig)
            }
            _ => false,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum Error {
    #[error("Invalid MCP OAuth configuration: {0}")]
    InvalidMcpOAuth(&'static str),
    #[error("Invalid URL for auth webhook: {0}")]
    InvalidAuthWebhookUrl(String),
    #[error(
        "Webhook principalIssuer must be nonblank, at most 512 bytes and free of control characters and surrounding whitespace"
    )]
    InvalidPrincipalIssuer,
    #[error("Each auth mode must use a distinct JWT issuer or webhook principalIssuer")]
    PrincipalIssuerCollision,
    #[error(
        "{} is reserved and cannot be a JWT claim mapping target",
        mokeql_brand::PRINCIPAL_FIELD
    )]
    ReservedPrincipal,
    #[error("{0}")]
    AuthConfigWarningsAsErrors(SeparatedBy<Warning>),
    #[error("Duplicate alternative mode identifier: '{0}'")]
    DuplicateAlternativeModeIdentifier(String),
}

// A small utility type which exists for the sole purpose of displaying a vector with a certain
// separator.
#[derive(Debug, PartialEq)]
pub struct SeparatedBy<T> {
    pub lines_of: Vec<T>,
    pub separator: String,
}

impl<T: Display> Display for SeparatedBy<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, elem) in self.lines_of.iter().enumerate() {
            elem.fmt(f)?;
            if index < self.lines_of.len() - 1 {
                self.separator.fmt(f)?;
            }
        }

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedAuthConfig {
    entitlements: Option<std::sync::Arc<entitlements::EntitlementStage>>,
    auth_config: std::sync::Arc<AuthConfig>,
    auth_config_flags: AuthConfigFlags,
}

/// Reload can share fixed keys across live generations. This handle cannot
/// retain or restore a previous generation's entitlement stage.
pub struct WeakVerificationPolicy {
    auth: std::sync::Weak<AuthConfig>,
    flags: AuthConfigFlags,
}

impl WeakVerificationPolicy {
    pub fn upgrade(&self) -> Option<ResolvedAuthConfig> {
        Some(ResolvedAuthConfig {
            auth_config: self.auth.upgrade()?,
            auth_config_flags: self.flags,
            entitlements: None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthConfigFlags {
    /// If true, if a JWT contains the 'aud' claim, it must be validated against
    /// the audienced configured in the AuthConfig. If the audience is missing in the AuthConfig,
    /// the JWT will be rejected.
    pub require_audience_validation: hasura_authn_jwt::jwt::AudienceValidationMode,
    /// If true, the client is allowed to indicate a role in the x-hasura-allowed-roles
    /// session variable by adding the x-hasura-role header to HTTP requests.
    pub allow_switching_role: bool,
}

impl Default for AuthConfigFlags {
    fn default() -> Self {
        Self {
            // Legacy behaviour for backwards compatibility
            require_audience_validation: hasura_authn_jwt::jwt::AudienceValidationMode::Optional,
            allow_switching_role: false,
        }
    }
}

pub fn parse_auth_config(raw_auth_config: &str) -> Result<AuthConfig, anyhow::Error> {
    Ok(open_dds::traits::OpenDd::deserialize(
        serde_json::from_str(raw_auth_config)?,
        jsonpath::JSONPath::new(),
    )?)
}

/// Resolve `AuthConfig` which is not part of metadata. Hence we resolve/build
/// it separately. This also emits warnings.
pub fn resolve_auth_config(
    mut auth_config: AuthConfig,
    flags: &open_dds::flags::OpenDdFlags,
) -> Result<(ResolvedAuthConfig, Vec<Warning>), Error> {
    let resource = std::env::var_os("MOKEQL_MCP_OAUTH_RESOURCE")
        .map(|s| {
            s.into_string()
                .map_err(|_| Error::InvalidMcpOAuth("invalid resource encoding"))
        })
        .transpose()?;
    resolve_mcp_oauth(&mut auth_config, resource)?;
    let warnings = validate_auth_config(&auth_config)?;
    let warnings = auth_config_warnings_as_error_by_compatibility(flags, warnings)?;
    let auth_config_flags = resolve_auth_config_flags(flags);
    for jwt in jwt_modes(&auth_config) {
        jwt.prepare();
    }
    Ok((
        ResolvedAuthConfig {
            entitlements: None,
            auth_config: std::sync::Arc::new(auth_config),
            auth_config_flags,
        },
        warnings,
    ))
}

fn resolve_mcp_oauth(auth: &mut AuthConfig, resource: Option<String>) -> Result<(), Error> {
    use Error::InvalidMcpOAuth as invalid;
    let AuthConfig::V4(config) = auth else {
        return if resource.is_some() {
            Err(invalid("requires auth v4"))
        } else {
            Ok(())
        };
    };
    if let Some(resource) = resource {
        match &config.mcp_oauth {
            Some(policy) if policy.resource != resource => {
                return Err(invalid("conflicting resource identifiers"));
            }
            None => {
                config.mcp_oauth = Some(McpOAuth {
                    resource,
                    role_scopes: None,
                })
            }
            Some(_) => (),
        }
    }
    let Some(policy) = &config.mcp_oauth else {
        return Ok(());
    };
    if let Some(mappings) = &policy.role_scopes {
        let mut roles = std::collections::HashSet::new();
        if mappings.is_empty()
            || mappings.iter().any(|mapping| {
                mapping.role.0.is_empty()
                    || !roles.insert(&mapping.role)
                    || mapping.scope.is_empty()
                    || mapping.scope == "offline_access"
                    || !mapping
                        .scope
                        .bytes()
                        .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
            })
        {
            return Err(invalid(
                "expected unique roles and one valid access scope per role",
            ));
        }
    }
    let resource = https_identifier(&policy.resource)
        .ok_or(invalid("expected a canonical public HTTPS resource"))?;
    // axum 0.7 interprets ':' and '*' in route patterns. Mount only literal paths.
    if !resource.path().ends_with("/mcp") || resource.path().contains([':', '*']) {
        return Err(invalid("expected a literal path ending in /mcp"));
    }
    let AuthModeConfigV3::Jwt(jwt) = &config.mode else {
        return Err(invalid("requires primary JWT authentication"));
    };
    if jwt.issuer.as_deref().and_then(https_identifier).is_none() {
        return Err(invalid("requires an HTTPS issuer"));
    }
    if !matches!(
        jwt.token_location,
        jwt::JWTTokenLocation::BearerAuthorization
    ) {
        return Err(invalid("requires BearerAuthorization"));
    }
    let jwt::JWTKey::JwkFromUrl(url) = &jwt.key else {
        return Err(invalid("requires jwkFromUrl"));
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid("requires an HTTPS JWKS URL"));
    }
    Ok(())
}

fn https_identifier(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.as_str() == value
            || (url.path() == "/" && url.as_str().strip_suffix('/') == Some(value)))
    {
        return None;
    }
    Some(url)
}

/// Preparation and provider validation must visit the same modes.
fn jwt_modes(auth: &AuthConfig) -> impl Iterator<Item = &jwt::JWTConfig> {
    let mut modes = Vec::new();
    match auth {
        AuthConfig::V1(AuthConfigV1 { mode, .. }) | AuthConfig::V2(AuthConfigV2 { mode }) => {
            if let AuthModeConfig::Jwt(jwt) = mode {
                modes.push(jwt.as_ref());
            }
        }
        AuthConfig::V3(AuthConfigV3 { mode }) | AuthConfig::V4(AuthConfigV4 { mode, .. }) => {
            if let AuthModeConfigV3::Jwt(jwt) = mode {
                modes.push(jwt.as_ref());
            }
            if let AuthConfig::V4(config) = auth {
                for alternative in config.alternative_modes.iter().flatten() {
                    if let AuthModeConfigV3::Jwt(jwt) = &alternative.config {
                        modes.push(jwt.as_ref());
                    }
                }
            }
        }
    }
    modes.into_iter()
}

fn resolve_auth_config_flags(flags: &open_dds::flags::OpenDdFlags) -> AuthConfigFlags {
    AuthConfigFlags {
        require_audience_validation: if flags
            .contains(open_dds::flags::Flag::RequireJwtAudienceValidationIfAudClaimPresent)
        {
            hasura_authn_jwt::jwt::AudienceValidationMode::Required
        } else {
            hasura_authn_jwt::jwt::AudienceValidationMode::Optional
        },
        allow_switching_role: flags.contains(open_dds::flags::Flag::AllowSwitchingRoleInJWTAuth),
    }
}

// Compare configuration only. Verified principals retain the exact issuer.
fn issuer_namespace(issuer: &str) -> &str {
    let trimmed = issuer.trim();
    trimmed.strip_suffix('/').unwrap_or(trimmed)
}

fn validate_principal_config(auth_config: &AuthConfig) -> Result<(), Error> {
    let mut issuers = std::collections::HashSet::new();
    for jwt in jwt_modes(auth_config) {
        if let jwt::JWTClaimsConfig::Locations(map) = &jwt.claims_config
            && map
                .custom_claims
                .keys()
                .any(SessionVariableName::is_principal)
        {
            return Err(Error::ReservedPrincipal);
        }
        if let Some(issuer) = jwt.issuer.as_deref()
            && !issuers.insert(issuer_namespace(issuer))
        {
            return Err(Error::PrincipalIssuerCollision);
        }
    }
    let mut webhook_issuers = Vec::<&str>::new();
    match auth_config {
        AuthConfig::V1(AuthConfigV1 { mode, .. }) | AuthConfig::V2(AuthConfigV2 { mode }) => {
            if let AuthModeConfig::Webhook(hook) = mode {
                webhook_issuers.extend(hook.principal_issuer.as_deref());
            }
        }
        AuthConfig::V3(AuthConfigV3 { mode }) => {
            if let AuthModeConfigV3::Webhook(hook) = mode {
                webhook_issuers.extend(hook.principal_issuer());
            }
        }
        AuthConfig::V4(config) => {
            let alternatives = config
                .alternative_modes
                .iter()
                .flatten()
                .map(|alt| &alt.config);
            for mode in std::iter::once(&config.mode).chain(alternatives) {
                if let AuthModeConfigV3::Webhook(hook) = mode {
                    webhook_issuers.extend(hook.principal_issuer());
                }
            }
        }
    }
    for issuer in webhook_issuers {
        if !Principal::valid_part(issuer) || issuer != issuer.trim() {
            return Err(Error::InvalidPrincipalIssuer);
        }
        if !issuers.insert(issuer_namespace(issuer)) {
            return Err(Error::PrincipalIssuerCollision);
        }
    }
    Ok(())
}

fn validate_auth_config(auth_config: &AuthConfig) -> Result<Vec<Warning>, Error> {
    validate_principal_config(auth_config)?;
    let mut warnings = vec![];
    match auth_config {
        AuthConfig::V1(_) => warnings.push(Warning::PleaseUpgradeV1ToV4),
        AuthConfig::V2(_) => warnings.push(Warning::PleaseUpgradeV2ToV4),
        // We are not raising any warnings for v3 of AuthConfig.
        AuthConfig::V3(_) | AuthConfig::V4(_) => (),
    }
    match auth_config {
        AuthConfig::V1(_) | AuthConfig::V2(_) => (),
        AuthConfig::V3(AuthConfigV3 { mode }) | AuthConfig::V4(AuthConfigV4 { mode, .. }) => {
            if let AuthModeConfigV3::Webhook(config) = &mode {
                // Validate the URL is valid
                reqwest::Url::parse(config.get_url())
                    .map_err(|e| Error::InvalidAuthWebhookUrl(e.to_string()))?;
                match &config {
                    webhook::AuthHookConfigV3::GET(config) => {
                        if let Some(headers_config) = config
                            .custom_headers_config
                            .as_ref()
                            .and_then(|c| c.headers.as_ref())
                        {
                            warnings.extend(validate_header_config(headers_config));
                        }
                    }
                    webhook::AuthHookConfigV3::POST(config) => {
                        if let Some(headers_config) = config
                            .custom_headers_config
                            .as_ref()
                            .and_then(|c| c.headers.as_ref())
                        {
                            warnings.extend(validate_header_config(headers_config));
                        }
                        if let Some(body_header_config) = config
                            .custom_headers_config
                            .as_ref()
                            .and_then(|c| c.body.as_ref())
                            .and_then(|c| c.headers.as_ref())
                        {
                            warnings.extend(validate_header_config(body_header_config));
                        }
                    }
                }
            }
        }
    }
    match auth_config {
        AuthConfig::V1(_) | AuthConfig::V2(_) | AuthConfig::V3(_) => (),
        AuthConfig::V4(AuthConfigV4 {
            alternative_modes, ..
        }) => {
            if let Some(alternative_modes) = alternative_modes {
                let mut identifiers = std::collections::HashSet::new();
                for mode in alternative_modes {
                    if !identifiers.insert(&mode.identifier) {
                        return Err(Error::DuplicateAlternativeModeIdentifier(
                            mode.identifier.clone(),
                        ));
                    }
                }
            }
        }
    }
    Ok(warnings)
}

fn auth_config_warnings_as_error_by_compatibility(
    flags: &open_dds::flags::OpenDdFlags,
    auth_warnings: Vec<Warning>,
) -> Result<Vec<Warning>, Error> {
    let (warnings_that_are_errors, remaining_warnings): (Vec<Warning>, Vec<Warning>) =
        auth_warnings
            .into_iter()
            .partition(|warning| warning.should_be_an_error(flags));

    if warnings_that_are_errors.is_empty() {
        Ok(remaining_warnings)
    } else {
        Err(Error::AuthConfigWarningsAsErrors(SeparatedBy {
            lines_of: warnings_that_are_errors,
            separator: "\n".to_string(),
        }))
    }
}

// Validate the header config
fn validate_header_config(header_config: &webhook::AuthHookConfigV3Headers) -> Vec<Warning> {
    let mut warnings = vec![];
    if let AllOrList::List(list) = &header_config.forward {
        for header_name in list {
            if let Err(_e) = axum::http::header::HeaderName::from_str(header_name.as_str()) {
                warnings.push(Warning::InvalidHeaderName(header_name.clone()));
            }
        }
    }
    for (header_name, header_value) in &header_config.additional {
        if let Err(_e) = axum::http::header::HeaderName::from_str(header_name.as_str()) {
            warnings.push(Warning::InvalidHeaderName(header_name.clone()));
        }
        if let Err(_e) = axum::http::header::HeaderValue::from_str(header_value.as_str()) {
            warnings.push(Warning::InvalidHeaderValue(
                header_value.clone(),
                header_name.clone(),
            ));
        }
    }
    warnings
}

/// Errors that can occur during authentication
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error(transparent)]
    Entitlements(#[from] entitlements::Denied),
    #[error("JWT auth error: {0}")]
    Jwt(#[from] jwt::Error),
    #[error("Webhook auth error: {0}")]
    Webhook(#[from] webhook::Error),
    #[error("Invalid auth mode header: {0}")]
    InvalidAuthModeHeader(String),
}

impl tracing_util::TraceableError for AuthError {
    fn visibility(&self) -> tracing_util::ErrorVisibility {
        match self {
            AuthError::Jwt(e) => e.visibility(),
            AuthError::Webhook(e) => e.visibility(),
            AuthError::Entitlements(_) | AuthError::InvalidAuthModeHeader(_) => {
                tracing_util::ErrorVisibility::User
            }
        }
    }
}

impl AuthError {
    pub fn into_middleware_error(self) -> engine_types::MiddlewareError {
        match self {
            AuthError::Jwt(e) => e.into_middleware_error(),
            AuthError::Webhook(e) => e.into_middleware_error(),
            AuthError::Entitlements(_) => engine_types::MiddlewareError {
                status: axum::http::StatusCode::FORBIDDEN,
                message: self.to_string(),
                is_internal: false,
            },
            AuthError::InvalidAuthModeHeader(_) => engine_types::MiddlewareError {
                status: axum::http::StatusCode::BAD_REQUEST,
                message: self.to_string(),
                is_internal: false,
            },
        }
    }
}

pub enum PossibleAuthModeConfig<'a> {
    V1V2(&'a AuthModeConfig),
    V3V4(&'a AuthModeConfigV3),
}

/// Extract session variables from the authenticated identity and map them
/// to trace attribute baggage key-value pairs based on the provided mappings.
fn extract_session_vars_as_baggage(
    identity: &Identity,
    mappings: &[SessionVariableToTraceAttributeMapping],
) -> Vec<tracing_util::KeyValue> {
    let session_vars = match identity {
        Identity::Specific {
            default_role,
            allowed_roles,
            ..
        } => allowed_roles
            .get(default_role)
            .map(|auth| &auth.session_variables),
        Identity::RoleEmulationEnabled(..) => None,
    };

    let Some(session_vars) = session_vars else {
        return Vec::new();
    };

    mappings
        .iter()
        .filter_map(|mapping| {
            session_vars.get(&mapping.session_variable).map(|value| {
                let string_value = match value {
                    SessionVariableValue::Unparsed(s) => s.clone(),
                    SessionVariableValue::Parsed(v) => match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                };
                tracing_util::KeyValue::new(mapping.trace_attribute.clone(), string_value)
            })
        })
        .collect()
}

/// Merge two sets of baggage. `explicit` values (e.g. from webhook response)
/// take precedence over `mapped` values for the same key.
fn merge_baggage(
    mapped: Vec<tracing_util::KeyValue>,
    explicit: Vec<tracing_util::KeyValue>,
) -> Vec<tracing_util::KeyValue> {
    let mut result: std::collections::HashMap<String, String> = mapped
        .into_iter()
        .map(|kv| (kv.key.to_string(), kv.value.to_string()))
        .collect();
    // Explicit values override mapped ones
    for kv in explicit {
        result.insert(kv.key.to_string(), kv.value.to_string());
    }
    result
        .into_iter()
        .map(|(k, v)| tracing_util::KeyValue::new(k, v))
        .collect()
}

/// Authenticate the user based on the headers and the auth config
pub async fn authenticate(
    headers_map: &HeaderMap,
    client: &reqwest::Client,
    resolved_auth_config: &ResolvedAuthConfig,
    auth_mode_header: &str,
) -> Result<AuthenticateResponse, AuthError> {
    // We are still supporting AuthConfig::V1, hence we need to
    // support role emulation
    let (auth_mode, allow_role_emulation_by) = match resolved_auth_config.auth_config() {
        AuthConfig::V1(auth_config) => (
            &PossibleAuthModeConfig::V1V2(&auth_config.mode),
            auth_config.allow_role_emulation_by.as_ref(),
        ),
        // There is no role emulation in AuthConfig::V2
        AuthConfig::V2(auth_config) => (&PossibleAuthModeConfig::V1V2(&auth_config.mode), None),
        // There is no role emulation in AuthConfig::V3
        AuthConfig::V3(auth_config) => (&PossibleAuthModeConfig::V3V4(&auth_config.mode), None),
        AuthConfig::V4(auth_config) => {
            let auth_mode_header = headers_map.get(auth_mode_header);
            match (auth_mode_header, &auth_config.alternative_modes) {
                (Some(mode), Some(alt_modes)) => {
                    let mode = mode
                        .to_str()
                        .map_err(|e| AuthError::InvalidAuthModeHeader(e.to_string()))?;
                    if let Some(mode_config) = alt_modes.iter().find(|m| m.identifier == mode) {
                        (&PossibleAuthModeConfig::V3V4(&mode_config.config), None)
                    } else {
                        (&PossibleAuthModeConfig::V3V4(&auth_config.mode), None)
                    }
                }
                _ => (&PossibleAuthModeConfig::V3V4(&auth_config.mode), None),
            }
        }
    };
    let flags = resolved_auth_config.auth_config_flags;
    let response = if let Some(stage) = &resolved_auth_config.entitlements {
        if headers_map.contains_key(entitlements::MARKER) {
            return Err(entitlements::Denied::Invalid.into());
        }
        let (mut response, marker) = authenticate_mode::<true>(
            auth_mode,
            headers_map,
            client,
            flags,
            allow_role_emulation_by,
        )
        .await?;
        stage.apply(&mut response.identity, marker).await?;
        response
    } else {
        authenticate_mode::<false>(
            auth_mode,
            headers_map,
            client,
            flags,
            allow_role_emulation_by,
        )
        .await?
        .0
    };
    Ok(resolved_auth_config.with_trace_attributes(response))
}

// Specialize the unconfigured path so no verifier needs to track a marker.
async fn authenticate_mode<const WITH_STAGE: bool>(
    auth_mode: &PossibleAuthModeConfig<'_>,
    headers: &HeaderMap,
    client: &reqwest::Client,
    flags: AuthConfigFlags,
    emulate: Option<&Role>,
) -> Result<(AuthenticateResponse, Option<entitlements::TokenMarker>), AuthError> {
    let mut marker = None;
    let capture = WITH_STAGE.then_some(&mut marker);
    let mut response = match auth_mode {
        PossibleAuthModeConfig::V1V2(AuthModeConfig::NoAuth(config))
        | PossibleAuthModeConfig::V3V4(AuthModeConfigV3::NoAuth(config)) => {
            return Ok((
                AuthenticateResponse::new(noauth::identity_from_config(config)),
                None,
            ));
        }
        PossibleAuthModeConfig::V1V2(AuthModeConfig::Jwt(config))
        | PossibleAuthModeConfig::V3V4(AuthModeConfigV3::Jwt(config)) => {
            let (identity, marker) = if WITH_STAGE {
                let (identity, digest) = jwt_auth::authenticate_request_with_marker(
                    client,
                    config,
                    headers,
                    emulate,
                    flags.require_audience_validation,
                    flags.allow_switching_role,
                )
                .await?;
                (identity, Some(entitlements::TokenMarker::Jwt(digest)))
            } else {
                let identity = jwt_auth::authenticate_request(
                    client,
                    config,
                    headers,
                    emulate,
                    flags.require_audience_validation,
                    flags.allow_switching_role,
                )
                .await?;
                (identity, None)
            };
            return Ok((AuthenticateResponse::new(identity), marker));
        }
        PossibleAuthModeConfig::V1V2(AuthModeConfig::Webhook(config)) => {
            webhook::authenticate_request(client, config, headers, emulate, capture).await?
        }
        PossibleAuthModeConfig::V3V4(AuthModeConfigV3::Webhook(config)) => {
            webhook::authenticate_request_v2(client, config, headers, emulate, capture).await?
        }
    };
    if WITH_STAGE {
        // Explicit webhook baggage may echo grants under unrelated names.
        // Only validated trace mappings may propagate.
        response.baggage.clear();
    }
    Ok((response, marker.map(entitlements::TokenMarker::Webhook)))
}

impl ResolvedAuthConfig {
    fn with_trace_attributes(&self, auth_response: AuthenticateResponse) -> AuthenticateResponse {
        let session_variable_to_trace_attribute_map = match self.auth_config() {
            AuthConfig::V4(v4) => v4.session_variable_to_trace_attribute_map.as_deref(),
            _ => None,
        };
        // Apply claims-to-trace-attributes mapping if configured.
        // This works for all auth modes (JWT, webhook, noAuth).
        if let Some(mappings) = session_variable_to_trace_attribute_map {
            let mapped_baggage = extract_session_vars_as_baggage(&auth_response.identity, mappings);
            if !mapped_baggage.is_empty() {
                // Merge: explicitly returned baggage (e.g. from webhook) takes
                // precedence over config-mapped values for the same key.
                let merged = merge_baggage(mapped_baggage, auth_response.baggage);
                return AuthenticateResponse::with_baggage(auth_response.identity, merged);
            }
        }

        auth_response
    }
}

#[cfg(test)]
mod tests {
    use goldenfile::Mint;
    use open_dds::{
        test_utils::{JsonSchemaValidationConfig, validate_root_json_schema},
        traits::gen_root_schema_for,
    };
    use pretty_assertions::assert_eq;
    use std::{io::Write, path::PathBuf};

    fn resolve_error(config: &serde_json::Value) -> super::Error {
        let parsed = super::parse_auth_config(&config.to_string()).unwrap();
        super::resolve_auth_config(parsed, &Default::default()).unwrap_err()
    }

    #[test]
    fn webhook_principal_issuer_rejects_surrounding_whitespace_in_every_version() {
        use serde_json::json;
        for version in ["v1", "v2", "v3", "v4"] {
            let mut hook = match version {
                "v1" | "v2" => json!({"method":"Post","url":"https://hook.example"}),
                _ => json!({"method":"POST","url":{"value":"https://hook.example"}}),
            };
            for issuer in [" directory", "directory\u{a0}"] {
                hook["principalIssuer"] = json!(issuer);
                let config = json!({"version":version,"definition":{"mode":{"webhook":hook}}});
                assert_eq!(
                    resolve_error(&config),
                    super::Error::InvalidPrincipalIssuer,
                    "{version}"
                );
            }
        }
    }

    #[test]
    fn jwt_locations_cannot_map_the_reserved_principal_at_load() {
        use serde_json::json;
        for key in ["x-mokeql-principal", " X-MO\u{212a}EQL-Principal "] {
            let jwt = json!({"jwt":{
                "key":{"jwkFromUrl":"https://jwt.example/keys"},
                "tokenLocation":{"type":"BearerAuthorization"},
                "claimsConfig":{"locations":{
                    "x-mokeql-default-role":{"literal":"reader"},
                    "x-mokeql-allowed-roles":{"literal":["reader"]},
                    (key):{"path":{"path":"/sub"}}
                }}
            }});
            let fixed = json!({"noAuth":{"role":"reader","sessionVariables":{}}});
            for (primary, alternative) in [(&jwt, &fixed), (&fixed, &jwt)] {
                let config = json!({"version":"v4","definition":{
                    "mode":primary,
                    "alternativeModes":[{"identifier":"other","config":alternative}]
                }});
                let error = resolve_error(&config);
                assert_eq!(error, super::Error::ReservedPrincipal);
                assert!(error.to_string().contains("x-mokeql-principal"));
            }
        }
    }

    #[test]
    fn principal_issuers_must_be_distinct_across_auth_modes() {
        use serde_json::json;
        let jwt = json!({"jwt":{
            "issuer":"https://jwt.example",
            "key":{"jwkFromUrl":"https://jwt.example/keys"},
            "tokenLocation":{"type":"BearerAuthorization"},
            "claimsConfig":{"namespace":{"claimsFormat":"Json","location":"/claims"}}
        }});
        let fixed = json!({"noAuth":{"role":"reader","sessionVariables":{}}});
        let hook = json!({"webhook":{
            "method":"POST","url":{"value":"https://hook.example"},
            "principalIssuer":"https://jwt.example"
        }});
        let mut padded_jwt = jwt.clone();
        padded_jwt["jwt"]["issuer"] = json!(" https://jwt.example/ ");
        let mut slash_hook = hook.clone();
        slash_hook["webhook"]["principalIssuer"] = json!("https://jwt.example/");
        for modes in [
            [&jwt, &padded_jwt, &fixed],
            [&hook, &fixed, &slash_hook],
            [&padded_jwt, &fixed, &hook],
            [&fixed, &slash_hook, &jwt],
            [&fixed, &hook, &hook],
            [&jwt, &jwt, &fixed],
            [&fixed, &jwt, &jwt],
            [&hook, &fixed, &hook],
            [&jwt, &hook, &fixed],
            [&hook, &fixed, &jwt],
            [&fixed, &jwt, &hook],
        ] {
            let config = json!({"version":"v4","definition":{
                "mode":modes[0],
                "alternativeModes":[
                    {"identifier":"first","config":modes[1]},
                    {"identifier":"second","config":modes[2]}
                ]
            }});
            assert_eq!(
                resolve_error(&config),
                super::Error::PrincipalIssuerCollision
            );
        }
        for (issuer, valid) in [
            ("directory", true),
            ("https://jwt.example//", true),
            (" ", false),
            ("bad\nissuer", false),
        ] {
            let mut config = json!({"version":"v4","definition":{
                "mode":hook, "alternativeModes":[{"identifier":"jwt","config":jwt}]
            }});
            config["definition"]["mode"]["webhook"]["principalIssuer"] = json!(issuer);
            let parsed = super::parse_auth_config(&config.to_string()).unwrap();
            let result = super::resolve_auth_config(parsed, &Default::default());
            if valid {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err(), super::Error::InvalidPrincipalIssuer);
            }
        }
    }

    #[test]
    fn test_auth_config_schema() {
        let mut mint = Mint::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let mut expected = mint.new_goldenfile("tests/auth_config.jsonschema").unwrap();
        let schema = gen_root_schema_for::<super::AuthConfig>(
            &mut schemars::r#gen::SchemaGenerator::default(),
        );
        write!(
            expected,
            "{}",
            serde_json::to_string_pretty(&schema).unwrap()
        )
        .unwrap();
    }

    #[test]
    /// This test is a round trip test for the AuthConfig type. It reads a reference auth config file,
    /// deserializes it into a AuthConfig type, serializes it back to JSON, deserializes it back into
    /// a AuthConfig type, and compares the two AuthConfig types to ensure they are equal.
    fn test_serialize_reference_auth_config() {
        let path = {
            let mut path_buf = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            path_buf.pop();
            path_buf.pop();
            path_buf.pop();
            path_buf.join("static/auth/auth_config_v3.json")
        };
        let auth_config_from_json = <super::AuthConfig as open_dds::traits::OpenDd>::deserialize(
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap(),
            jsonpath::JSONPath::new(),
        )
        .unwrap();
        let auth_config_serialized = serde_json::to_value(auth_config_from_json.clone()).unwrap();
        let auth_config_from_serialized =
            <super::AuthConfig as open_dds::traits::OpenDd>::deserialize(
                auth_config_serialized,
                jsonpath::JSONPath::new(),
            )
            .unwrap();
        assert_eq!(auth_config_from_json, auth_config_from_serialized);
    }

    #[test]
    /// Runs various checks on the generated JSONSchema to ensure it follows certain conventions.
    fn test_validate_auth_config_json_schema() {
        validate_root_json_schema(
            gen_root_schema_for::<super::AuthConfig>(
                &mut schemars::r#gen::SchemaGenerator::default(),
            ),
            &JsonSchemaValidationConfig {
                schemas_with_arbitrary_additional_properties_allowed: vec!["JWTClaimsMap"],
            },
        );
    }
}
