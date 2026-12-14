// MokeQL modified this upstream file: tests select the role with x-mokeql-role and put their claims in the default claims namespace; the claims span is named for JWT claims, and both JWT policies carry the verified principal and support full-token markers and distinguish entitlement overflow
use axum::http::HeaderMap;
use hasura_authn_core::{self as auth_base, Identity, Role, SESSION_VARIABLE_ROLE};
use std::collections::{HashMap, HashSet};
use tracing_util::SpanVisibility;

use crate::jwt::*;

fn build_allowed_roles(
    hasura_claims: &HasuraClaims,
) -> Result<HashMap<Role, auth_base::RoleAuthorization>, Error> {
    let mut allowed_roles = HashMap::new();
    for role in &hasura_claims.allowed_roles {
        let role_authorization = auth_base::RoleAuthorization {
            role: role.clone(),
            // Note: The same `custom_claims` is being cloned
            // for every role present in the allowed roles.
            // We should think of having common claims.
            session_variables: hasura_claims
                .custom_claims
                .iter()
                .filter(|(k, _)| !SESSION_VARIABLE_ROLE.eq(k))
                .map(|(k, v)| (k.clone(), v.clone().into()))
                .collect(),
            allowed_session_variables_from_request: auth_base::SessionVariableList::Some(
                HashSet::new(),
            ),
        };
        if allowed_roles
            .insert(role.clone(), role_authorization)
            .is_some()
        {
            Err(InternalError::DuplicateAllowedRoleFound)?;
        }
    }
    Ok(allowed_roles)
}

/// Authenticates the request by accepting the `Authorization` header along
/// with the `JWTSecretConfig` and returns `Identity`
pub async fn authenticate_request(
    http_client: &reqwest::Client,
    jwt_config: &JWTConfig,
    headers: &HeaderMap,
    allow_role_emulation_for: Option<&Role>,
    audience_validation_mode: AudienceValidationMode,
    allow_switching_role: bool,
) -> Result<Identity, Error> {
    authenticate(
        http_client,
        jwt_config,
        headers,
        allow_role_emulation_for,
        audience_validation_mode,
        allow_switching_role,
        |identity, _| identity,
    )
    .await
}

/// Bind the marker to the exact bytes just verified, including on cache hits.
pub async fn authenticate_request_with_marker(
    http_client: &reqwest::Client,
    jwt_config: &JWTConfig,
    headers: &HeaderMap,
    allow_role_emulation_for: Option<&Role>,
    audience_validation_mode: AudienceValidationMode,
    allow_switching_role: bool,
) -> Result<(Identity, [u8; 32]), Error> {
    authenticate(
        http_client,
        jwt_config,
        headers,
        allow_role_emulation_for,
        audience_validation_mode,
        allow_switching_role,
        |identity, token| (identity, token_digest(token)),
    )
    .await
}

async fn authenticate<T: Send>(
    http_client: &reqwest::Client,
    jwt_config: &JWTConfig,
    headers: &HeaderMap,
    allow_role_emulation_for: Option<&Role>,
    audience_validation_mode: AudienceValidationMode,
    allow_switching_role: bool,
    finish: impl FnOnce(Identity, &str) -> T + Send,
) -> Result<T, Error> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "jwt_authenticate_request",
            "Authenticate request using JSON Web Token",
            SpanVisibility::Internal,
            || {
                Box::pin({
                    async {
                        let authorization_token: String =
                            get_authorization_token(&jwt_config.token_location, headers)?;
                        let verified = tracer
                            .in_span_async(
                                "decode_and_parse_jwt_claims",
                                "Decode and parse JWT claims",
                                SpanVisibility::Internal,
                                || {
                                    Box::pin(verify(
                                        http_client,
                                        jwt_config,
                                        &authorization_token,
                                        Policy::Standard(audience_validation_mode),
                                    ))
                                },
                            )
                            .await?;

                        let identity = identity(
                            &verified.claims,
                            verified.principal,
                            allow_role_emulation_for,
                            allow_switching_role,
                        )?;
                        Ok(finish(identity, &authorization_token))
                    }
                })
            },
        )
        .await
}

/// Digest the complete verified token, independent of verification policy
/// and of whether the verified-token cache is enabled.
pub fn token_digest(token: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes()).into()
}

/// Only stable error categories cross the HTTP seam or enter traces.
#[derive(Debug, thiserror::Error)]
pub enum ResourceError {
    #[error("Invalid bearer token")]
    InvalidToken,
    #[error("Entitlement resolution denied")]
    EntitlementDenied,
    #[error("ENTITLEMENTS_TOO_LARGE")]
    EntitlementsTooLarge,
    #[error("Role denied")]
    RoleDenied,
    #[error("Insufficient scope")]
    InsufficientScope(String),
    #[error("Verification keys unavailable")]
    Unavailable,
}

impl tracing_util::TraceableError for ResourceError {
    fn visibility(&self) -> tracing_util::ErrorVisibility {
        tracing_util::ErrorVisibility::Internal
    }
}

impl From<Error> for ResourceError {
    fn from(error: Error) -> Self {
        match error {
            Error::DisallowedRole | Error::DisallowedDefaultRole => Self::RoleDenied,
            Error::Internal(
                InternalError::JWKSetUnavailable
                | InternalError::ErrorFetchingJWKSet(_)
                | InternalError::UnsuccessfulJWKFetch(_)
                | InternalError::ReqwestError(_)
                | InternalError::JWTDecodingKeyError(_),
            ) => Self::Unavailable,
            _ => Self::InvalidToken,
        }
    }
}

/// The primary bearer mode, bound to one resource even when ordinary JWT
/// authentication accepts a token without an audience.
pub async fn authenticate_resource(
    client: &reqwest::Client,
    config: &JWTConfig,
    token: &str,
    resource: &str,
    allow_switching_role: bool,
) -> Result<(Identity, Option<std::sync::Arc<str>>), ResourceError> {
    let verified = verify(client, config, token, Policy::ProtectedResource(resource)).await?;
    Ok((
        identity(
            &verified.claims,
            verified.principal,
            None,
            allow_switching_role,
        )?,
        verified.scope,
    ))
}

fn identity(
    claims: &HasuraClaims,
    principal: Option<auth_base::Principal>,
    emulate: Option<&Role>,
    allow_switching_role: bool,
) -> Result<Identity, Error> {
    let mut default_role = claims.default_role.clone();
    if let Some(value) = claims.custom_claims.get(&SESSION_VARIABLE_ROLE) {
        let role = Role::new(value.0.as_str().ok_or_else(|| Error::ClaimMustBeAString {
            claim_name: SESSION_VARIABLE_ROLE.to_string(),
        })?);
        if Some(&role) == emulate {
            return Ok(Identity::RoleEmulationEnabled(
                role,
                principal,
                HashMap::new(),
            ));
        }
        if allow_switching_role {
            if !claims.allowed_roles.contains(&role) {
                return Err(Error::DisallowedRole);
            }
            default_role = role;
        }
    }
    Ok(Identity::Specific {
        principal,
        default_role,
        allowed_roles: build_allowed_roles(claims)?,
    })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use auth_base::{JsonSessionVariableValue, RoleAuthorization, SessionVariableValue};
    use jsonwebtoken as jwt;
    use jsonwebtoken::Algorithm;
    use jwt::{EncodingKey, encode};
    use open_dds::session_variables::SessionVariableName;
    use reqwest::header::AUTHORIZATION;
    use serde_json::json;
    use tokio;

    use super::*;

    fn get_claims(
        hasura_claims: &serde_json::Value,
        insert_hasura_claims_at: &str,
    ) -> anyhow::Result<Claims> {
        let mut claims_json = json!(
            {
                "sub": "1234567890",
                "name": "John Doe",
                "iat": 1693439022,
                "exp": 1916239022,
                (mokeql_brand::JWT_DEFAULT_NAMESPACE): {}
            }
        );
        *claims_json
            .pointer_mut(insert_hasura_claims_at)
            .ok_or(anyhow::anyhow!(
                "Could not find {insert_hasura_claims_at:?}"
            ))? = hasura_claims.clone();
        let claims = serde_json::from_value(claims_json)?;
        Ok(claims)
    }

    fn get_encoded_claims(
        alg: jwt::Algorithm,
        hasura_claims: &HasuraClaims,
    ) -> anyhow::Result<String> {
        let claims: Claims = get_claims(
            &serde_json::to_value(hasura_claims)?,
            jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]).as_str(),
        )?;
        let jwt_header = jwt::Header {
            alg,
            ..Default::default()
        };

        let encoded_claims = encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?;
        Ok(encoded_claims)
    }

    fn get_default_hasura_claims() -> HasuraClaims {
        let mut hasura_custom_claims = HashMap::new();
        hasura_custom_claims.insert(
            SessionVariableName::from_str("x-hasura-user-id").unwrap(),
            JsonSessionVariableValue(json!("1")),
        );
        HasuraClaims {
            default_role: Role::new("user"),
            allowed_roles: vec![Role::new("foo"), Role::new("bar"), Role::new("user")],
            custom_claims: hasura_custom_claims,
        }
    }

    fn get_specific_identity(test_role: Role) -> Identity {
        let mut expected_allowed_roles = HashMap::new();
        let mut role_authorization_session_variables = HashMap::new();

        role_authorization_session_variables.insert(
            SessionVariableName::from_str("x-hasura-user-id").unwrap(),
            SessionVariableValue::Parsed(json!("1")),
        );
        expected_allowed_roles.insert(
            Role::new("user"),
            RoleAuthorization {
                role: Role::new("user"),
                session_variables: role_authorization_session_variables.clone(),
                allowed_session_variables_from_request: auth_base::SessionVariableList::Some(
                    HashSet::new(),
                ),
            },
        );
        expected_allowed_roles.insert(
            Role::new("foo"),
            RoleAuthorization {
                role: Role::new("foo"),
                session_variables: role_authorization_session_variables.clone(),
                allowed_session_variables_from_request: auth_base::SessionVariableList::Some(
                    HashSet::new(),
                ),
            },
        );

        expected_allowed_roles.insert(
            Role::new("bar"),
            RoleAuthorization {
                role: Role::new("bar"),
                session_variables: role_authorization_session_variables,
                allowed_session_variables_from_request: auth_base::SessionVariableList::Some(
                    HashSet::new(),
                ),
            },
        );

        Identity::Specific {
            principal: None,
            default_role: test_role,
            allowed_roles: expected_allowed_roles,
        }
    }

    fn get_default_jwt_config() -> JWTConfig {
        let jwt_secret_config_json = json!({
            "key": {
                "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token",
                    },
                }
            },
            "tokenLocation": {
                "type": "BearerAuthorization",
            },
            "claimsConfig": {
                "namespace": {
                    "claimsFormat": "Json",
                    "location": jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]),
                },
            },
        });

        serde_json::from_value(jwt_secret_config_json).unwrap()
    }

    #[tokio::test]
    async fn test_unsuccessful_role_emulation() -> anyhow::Result<()> {
        let encoded_claims = get_encoded_claims(Algorithm::HS256, &get_default_hasura_claims())?;

        let jwt_config: JWTConfig = get_default_jwt_config();

        let http_client = reqwest::Client::new();

        let mut header_map = HeaderMap::new();
        header_map.insert(
            AUTHORIZATION,
            ("Bearer ".to_owned() + &encoded_claims).parse()?,
        );

        let authenticated_identity = authenticate_request(
            &http_client,
            &jwt_config,
            &header_map,
            Some(&Role::new("admin")),
            AudienceValidationMode::Required,
            false,
        )
        .await?;

        let expected_identity = get_specific_identity(Role::new("user"));

        assert_eq!(authenticated_identity, expected_identity);

        Ok(())
    }

    #[tokio::test]
    async fn test_successful_role_emulation() -> anyhow::Result<()> {
        let mut hasura_claims = get_default_hasura_claims();
        hasura_claims.custom_claims.insert(
            SESSION_VARIABLE_ROLE,
            JsonSessionVariableValue(json!("admin")),
        );
        let encoded_claims = get_encoded_claims(Algorithm::HS256, &hasura_claims)?;

        let jwt_config: JWTConfig = get_default_jwt_config();

        let http_client = reqwest::Client::new();

        let mut header_map = HeaderMap::new();
        header_map.insert(
            AUTHORIZATION,
            ("Bearer ".to_owned() + &encoded_claims).parse()?,
        );

        let authenticated_identity = authenticate_request(
            &http_client,
            &jwt_config,
            &header_map,
            Some(&Role::new("admin")),
            AudienceValidationMode::Required,
            false,
        )
        .await?;

        assert_eq!(authenticated_identity, Identity::admin(Role::new("admin")));
        Ok(())
    }

    #[tokio::test]
    async fn test_successful_specified_role() -> anyhow::Result<()> {
        let test_role = Role::new("bar");
        let mut hasura_claims = get_default_hasura_claims();
        hasura_claims.custom_claims.insert(
            SESSION_VARIABLE_ROLE,
            JsonSessionVariableValue(json!(test_role)),
        );
        let encoded_claims = get_encoded_claims(Algorithm::HS256, &hasura_claims)?;

        let jwt_config: JWTConfig = get_default_jwt_config();

        let http_client = reqwest::Client::new();

        let mut header_map = HeaderMap::new();
        header_map.insert(
            AUTHORIZATION,
            ("Bearer ".to_owned() + &encoded_claims).parse()?,
        );

        let authenticated_identity = authenticate_request(
            &http_client,
            &jwt_config,
            &header_map,
            None,
            AudienceValidationMode::Required,
            true,
        )
        .await?;

        let expected_identity = get_specific_identity(Role::new("bar"));

        assert_eq!(authenticated_identity, expected_identity);
        Ok(())
    }

    #[tokio::test]
    async fn test_disallowed_specified_role() -> anyhow::Result<()> {
        let test_role = Role::new("admin");
        let mut hasura_claims = get_default_hasura_claims();
        hasura_claims.custom_claims.insert(
            SESSION_VARIABLE_ROLE,
            JsonSessionVariableValue(json!(test_role)),
        );
        let encoded_claims = get_encoded_claims(Algorithm::HS256, &hasura_claims)?;

        let jwt_config: JWTConfig = get_default_jwt_config();

        let http_client = reqwest::Client::new();

        let mut header_map = HeaderMap::new();
        header_map.insert(
            AUTHORIZATION,
            ("Bearer ".to_owned() + &encoded_claims).parse()?,
        );

        let authenticated_identity = authenticate_request(
            &http_client,
            &jwt_config,
            &header_map,
            None,
            AudienceValidationMode::Required,
            true,
        )
        .await;

        assert!(authenticated_identity.is_err_and(|err| matches!(err, Error::DisallowedRole)));

        Ok(())
    }
}
