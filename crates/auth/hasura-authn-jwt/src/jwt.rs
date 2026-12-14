// MokeQL modified this upstream file: the JWT role claims are x-mokeql-default-role and x-mokeql-allowed-roles, and the default claims namespace is MokeQL's, from mokeql-brand; schema descriptions and error messages name MokeQL claims; decoding keys are built once, JWKS is cached per URL and verified tokens are cached, bounded and short-lived (ADR 0020, section 3); `nbf` is validated with the `exp` leeway (#159), and verification retains the issuer-scoped subject and rejects the reserved principal variable
use std::collections::HashMap;

use axum::http::{HeaderMap, HeaderValue};
use cookie::{self, Cookie};
use hasura_authn_core::{JsonSessionVariableValue, Principal, Role};
use jsonptr::PointerBuf;
use jsonwebtoken::{self as jwt, DecodingKey, Validation, decode};
use jwt::decode_header;
use open_dds::session_variables::SessionVariableName;
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, COOKIE};
use schemars::r#gen::SchemaGenerator;
use schemars::schema::{Schema, SchemaObject};

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as SerdeDeError};
use serde_json::{Value, json};
use std::collections::HashSet;
use tracing_util::{ErrorVisibility, TraceableError};
use url::Url;

use crate::prepared::{JwtState, Prepared};
use crate::verified_token_cache;

/// Name of the key, which is by default used to lookup the MokeQL claims
/// in the claims obtained after decoding the JWT.
pub(crate) const DEFAULT_HASURA_CLAIMS_NAMESPACE: &str = mokeql_brand::JWT_DEFAULT_NAMESPACE;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Error decoding the `Authorization` header - {0}")]
    ErrorDecodingAuthorizationHeader(jwt::errors::Error),
    #[error("`kid` (Key ID) header claim not found in the header")]
    KidHeaderNotFound,
    #[error(
        "Expected the {product} claims to be a String when `claimsFormat` is `stringifiedJson`",
        product = mokeql_brand::PRODUCT_NAME
    )]
    ExpectedStringifiedJson,
    #[error("The default role is not present in the allowed roles")]
    DisallowedDefaultRole,
    #[error("The specified role is not present in the allowed roles")]
    DisallowedRole,
    #[error(
        "{} is reserved and cannot be a JWT session variable",
        mokeql_brand::PRINCIPAL_FIELD
    )]
    ReservedPrincipal,
    #[error("Error while parsing the claims map entry: {claim_name} - {err}")]
    ParseClaimsMapEntryError {
        claim_name: String,
        err: serde_json::Error,
    },
    #[error("Expected string value for claim {claim_name}")]
    ClaimMustBeAString { claim_name: String },
    #[error("Required claim {claim_name} not found")]
    RequiredClaimNotFound { claim_name: String },
    #[error("JWT Authorization token source: Header name {header_name} not found.")]
    AuthorizationHeaderSourceNotFound { header_name: String },
    #[error("JWT Authorization token source: Cookie header not found")]
    CookieNotFound,
    #[error(
        "JWT Authorization token source: cookie name {cookie_name} not found in the Cookie header"
    )]
    CookieNameNotFound { cookie_name: String },
    #[error("Error in parsing the {header_name} header: {err}")]
    AuthorizationHeaderParseError { err: String, header_name: String },
    #[error("Error in parsing the Cookie header value: {err}")]
    CookieParseError { err: cookie::ParseError },
    #[error("Missing corresponding value for the cookie with cookie name: {cookie_name}")]
    MissingCookieValue { cookie_name: String },
    #[error("JWT validation error: {0}")]
    JWTValidationError(jwt::errors::Error),
    #[error("Internal Error - {0}")]
    Internal(#[from] InternalError),
}

impl TraceableError for Error {
    fn visibility(&self) -> ErrorVisibility {
        // For the purpose of traces, all JWT errors should be developer facing.
        ErrorVisibility::User
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InternalError {
    #[error("Error while constructing the JWT decoding key: {0}")]
    JWTDecodingKeyError(jwt::errors::Error),
    #[error("Error while decoding the JWT: {0}")]
    JWTDecodingError(jwt::errors::Error),
    #[error("{product} claims not found in the JWT at {path:}", product = mokeql_brand::PRODUCT_NAME)]
    HasuraClaimsNotFound { path: String },
    #[error("{product} claims is expected to be a JSON object value.", product = mokeql_brand::PRODUCT_NAME)]
    HasuraClaimsShouldBeAnObject,
    #[error("Error in parsing the {product} claims map: {0}", product = mokeql_brand::PRODUCT_NAME)]
    JSONParseError(serde_json::Error),
    #[error("Duplicate allowed role found in the JWT claims")]
    DuplicateAllowedRoleFound,
    #[error("Internal request error: {0}")]
    ReqwestError(reqwest::Error),
    #[error("Error while fetching the JWKSet: {0}")]
    ErrorFetchingJWKSet(reqwest::Error),
    #[error("No matching JWK found for the given kid: {kid}")]
    NoMatchingJWKFound { kid: String },
    #[error("Received unsuccessful response {0} status while fetching JWK ")]
    UnsuccessfulJWKFetch(StatusCode),
    #[error("Algorithm not found in the JWK")]
    AlgorithmNotFoundInJWK,
    #[error("The JWK set is unavailable: its last fetch failed, less than 10 s ago")]
    JWKSetUnavailable,
}

impl Error {
    pub fn to_status_code(&self) -> StatusCode {
        match self {
            Error::Internal(_e) => StatusCode::INTERNAL_SERVER_ERROR,
            Error::ErrorDecodingAuthorizationHeader(_)
            | Error::KidHeaderNotFound
            | Error::ExpectedStringifiedJson
            | Error::DisallowedDefaultRole
            | Error::DisallowedRole
            | Error::ReservedPrincipal
            | Error::ParseClaimsMapEntryError {
                claim_name: _,
                err: _,
            }
            | Error::RequiredClaimNotFound { claim_name: _ }
            | Error::AuthorizationHeaderSourceNotFound { header_name: _ }
            | Error::CookieNotFound
            | Error::CookieNameNotFound { cookie_name: _ }
            | Error::AuthorizationHeaderParseError {
                err: _,
                header_name: _,
            }
            | Error::CookieParseError { err: _ }
            | Error::MissingCookieValue { cookie_name: _ }
            | Error::ClaimMustBeAString { claim_name: _ }
            | Error::JWTValidationError(_) => StatusCode::BAD_REQUEST,
        }
    }

    pub fn into_middleware_error(self) -> engine_types::MiddlewareError {
        let is_internal = match self {
            Error::Internal(_) => true,
            Error::ErrorDecodingAuthorizationHeader(_)
            | Error::KidHeaderNotFound
            | Error::ExpectedStringifiedJson
            | Error::DisallowedDefaultRole
            | Error::DisallowedRole
            | Error::ReservedPrincipal
            | Error::ParseClaimsMapEntryError {
                claim_name: _,
                err: _,
            }
            | Error::RequiredClaimNotFound { claim_name: _ }
            | Error::AuthorizationHeaderSourceNotFound { header_name: _ }
            | Error::CookieNotFound
            | Error::CookieNameNotFound { cookie_name: _ }
            | Error::AuthorizationHeaderParseError {
                err: _,
                header_name: _,
            }
            | Error::CookieParseError { err: _ }
            | Error::MissingCookieValue { cookie_name: _ }
            | Error::ClaimMustBeAString { claim_name: _ }
            | Error::JWTValidationError(_) => false,
        };
        engine_types::MiddlewareError {
            status: self.to_status_code(),
            message: self.to_string(),
            is_internal,
        }
    }
}

// Note: This enum is defined only for the `JsonSchema` implementation.
// Because the `jsonwebtoken::Algorithm` type doesn't have a `JsonSchema`
// implementation.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(remote = "jwt::Algorithm")]
#[schemars(title = "JWTAlgorithm")]
/// The algorithm used to decode the JWT.
enum JWTAlgorithm {
    /// HMAC using SHA-256
    HS256,
    /// HMAC using SHA-384
    HS384,
    /// HMAC using SHA-512
    HS512,

    /// ECDSA using SHA-256
    ES256,
    /// ECDSA using SHA-384
    ES384,

    /// RSASSA-PKCS1-v1_5 using SHA-256
    RS256,
    /// RSASSA-PKCS1-v1_5 using SHA-384
    RS384,
    /// RSASSA-PKCS1-v1_5 using SHA-512
    RS512,

    /// RSASSA-PSS using SHA-256
    PS256,
    /// RSASSA-PSS using SHA-384
    PS384,
    /// RSASSA-PSS using SHA-512
    PS512,

    /// Edwards-curve Digital Signature Algorithm (EdDSA)
    EdDSA,
}

fn serialize_url<S>(url: &Url, s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    s.serialize_str(url.as_str())
}

fn deserialize_url<'de, D>(deserializer: D) -> Result<Url, D::Error>
where
    D: Deserializer<'de>,
{
    let buf = String::deserialize(deserializer)?;

    Url::parse(&buf).map_err(SerdeDeError::custom)
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(title = "JWTKey")]
/// JWT key configuration according to which the incoming JWT will be decoded.
pub enum JWTKey {
    /// JWT mode when the algorithm `type` and `key`
    /// is known
    Fixed(JWTKeyConfig),
    /// JWT mode where the `type` and `key` parameters
    /// are obtained dynamically through JWK.
    #[serde(serialize_with = "serialize_url", deserialize_with = "deserialize_url")]
    JwkFromUrl(Url),
}

#[derive(Serialize, Deserialize, Default, PartialEq, Clone, JsonSchema, Debug)]
#[schemars(title = "JWTClaimsFormat")]
pub enum JWTClaimsFormat {
    /// Claims will be in the JSON format.
    #[default]
    Json,
    /// Claims will be in the Stringified JSON format.
    StringifiedJson,
}

fn json_pointer_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema: SchemaObject = <String>::json_schema(generator).into();
    schema.format = Some("JSON pointer".to_string());
    schema.into()
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTClaimsMappingPathEntry")]
/// Entry to lookup the MokeQL claims at the specified JSON Pointer
pub struct JWTClaimsMappingPathEntry<T> {
    /// JSON pointer to find the particular claim in the decoded
    /// JWT token.
    #[schemars(schema_with = "json_pointer_schema")]
    path: PointerBuf,
    /// Default value to be used when no value is found when
    /// looking up the value using the `path`.
    default: Option<T>,
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(rename_all = "camelCase")]
#[schemars(title = "JWTClaimsMappingEntry")]
pub enum JWTClaimsMappingEntry<T> {
    /// Literal value of the claims mapping
    Literal(T),
    /// Look up the MokeQL claims at the specified JSON Pointer
    /// and provide a default value if the lookup fails.
    Path(JWTClaimsMappingPathEntry<T>),
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[schemars(title = "JWTClaimsMap")]
// This causes the flattened custom_claims to be included in the JSON schema (see https://github.com/GREsau/schemars/issues/259)
// It is only required in v0.8 and is apparently fixed in v1.0 (which is in alpha at time of writing)
#[schemars(deny_unknown_fields)]
/// Can be used when MokeQL claims are not all present in the single object, but individual
/// claims are provided a JSON pointer within the decoded JWT and optionally a default value.
pub struct JWTClaimsMap {
    #[serde(rename = "x-mokeql-default-role")]
    /// JSON pointer to lookup the default role within the decoded JWT.
    pub default_role: JWTClaimsMappingEntry<Role>,
    #[serde(rename = "x-mokeql-allowed-roles")]
    /// JSON pointer to lookup the allowed roles within the decoded JWT.
    pub allowed_roles: JWTClaimsMappingEntry<Vec<Role>>,
    #[serde(flatten)]
    /// A dictionary of the custom claims, where the key is the name of the claim and the value
    /// is the JSON pointer to lookup the custom claims within the decoded JWT.
    pub custom_claims:
        HashMap<SessionVariableName, JWTClaimsMappingEntry<JsonSessionVariableValue>>,
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTClaimsNamespace")]
/// Used when all of the MokeQL claims are present in a single object within the decoded JWT.
pub struct JWTClaimsNamespace {
    /// Format in which the MokeQL claims will be present.
    pub claims_format: JWTClaimsFormat,
    /// Pointer to lookup the MokeQL claims within the decoded claims.
    #[schemars(schema_with = "json_pointer_schema")]
    pub location: PointerBuf,
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(rename_all = "camelCase")]
#[schemars(title = "JWTClaimsConfig")]
/// Config to describe how/where the engine should look for the claims
/// within the decoded token.
pub enum JWTClaimsConfig {
    Locations(JWTClaimsMap),
    Namespace(JWTClaimsNamespace),
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTCookieLocation")]
pub struct JWTCookieLocation {
    name: String,
}

#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTHeaderLocation")]
pub struct JWTHeaderLocation {
    name: String,
}

/// Source of the Authorization token
#[derive(Serialize, Deserialize, PartialEq, Clone, JsonSchema, Debug)]
#[serde(tag = "type")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTTokenLocation")]
pub enum JWTTokenLocation {
    /// Get the bearer token from the `Authorization` header.
    #[schemars(title = "JWTBearerAuthorizationLocation")]
    BearerAuthorization,
    /// Get the token from the Cookie header under the specified cookie name.
    Cookie(JWTCookieLocation),
    /// Custom header from where the header should be parsed from.
    Header(JWTHeaderLocation),
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTConfig")]
#[schemars(example = "JWTConfig::example")]
/// JWT config according to which the incoming JWT will be verified and decoded
/// to extract the session variable claims.
pub struct JWTConfig {
    /// Optional validation to check that the `aud` field is a member
    /// of the `audience` received, otherwise will throw error.
    pub audience: Option<HashSet<String>>,
    /// Optional validation to check that the `iss` field is
    /// a member of the `iss` received, otherwise will throw error.
    pub issuer: Option<String>,
    /// Allowed leeway (in seconds) to the `exp` and `nbf` validation
    /// to account for clock skew. Unset: 60.
    pub allowed_skew: Option<u64>,
    /// Claims config. Either specified via `claims_mappings` or `claims_namespace_path`
    pub claims_config: JWTClaimsConfig,
    /// Source of the JWT authentication token.
    pub token_location: JWTTokenLocation,
    /// Mode according to which the JWT auth is configured.
    pub key: JWTKey,
    /// The cache of verified tokens. Absent: on, with its defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_token_cache: Option<JWTVerifiedTokenCacheConfig>,
    /// What this config builds once and shares across its requests: the
    /// decoding keys and the caches. Not part of the config.
    #[serde(skip)]
    state: JwtState<Verified>,
}

/// Settings of the cache of verified tokens. With the cache on, a token that
/// verified is served from memory, without its signature check, for at most
/// `maxLifetime` seconds or until its `exp`, whichever is earlier. That is
/// also the longest a token whose user was disabled, or whose signing key was
/// revoked without a change to the configured key or key set, stays accepted.
/// Tokens without `exp` and tokens that fail are never cached.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "JWTVerifiedTokenCacheConfig")]
pub struct JWTVerifiedTokenCacheConfig {
    /// Whether verified tokens are cached. Default: true.
    pub enabled: Option<bool>,
    /// The longest time, in seconds, a verified token is served from the
    /// cache. Default: 30.
    pub max_lifetime: Option<u64>,
    /// The cap, in bytes, on the weighed size of the cached tokens of this
    /// JWT mode. Past it the least useful entries are evicted. Default:
    /// 33554432 (32 MiB).
    pub max_bytes: Option<u64>,
}

impl JWTVerifiedTokenCacheConfig {
    fn settings(&self) -> verified_token_cache::Settings {
        let defaults = verified_token_cache::Settings::default();
        verified_token_cache::Settings {
            enabled: self.enabled.unwrap_or(defaults.enabled),
            max_lifetime_seconds: self.max_lifetime.unwrap_or(defaults.max_lifetime_seconds),
            max_bytes: self.max_bytes.unwrap_or(defaults.max_bytes),
        }
    }
}

impl JWTConfig {
    /// Builds what this config shares across its requests: a fixed key's
    /// decoding key and the verified-token cache. Call it when the config is
    /// loaded; otherwise the first request builds them. A fixed key that does
    /// not build is not an error here: each request reports it, as before.
    pub fn prepare(&self) {
        let state = self.state();
        if let JWTKey::Fixed(key_config) = &self.key {
            state.fixed_key(key_config).ok();
        }
    }

    /// Drops every cached verified token (the next request for each verifies
    /// it in full).
    pub fn clear_verified_tokens(&self) {
        self.state().tokens.invalidate_all();
    }

    pub(crate) fn state(&self) -> &Prepared<Verified> {
        self.state.get_or_init(|| {
            self.verified_token_cache
                .as_ref()
                .map(JWTVerifiedTokenCacheConfig::settings)
                .unwrap_or_default()
        })
    }

    fn example() -> Self {
        let value = json!(
            {
                "key": {
                    "fixed": {
                        "algorithm": "HS256",
                        "key": {
                            "value": "token"
                        }
                    }
                },
                "tokenLocation": {
                    "type": "BearerAuthorization"
                },
                "claimsConfig": {
                    "namespace": {
                        "claimsFormat": "Json",
                        "location": jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]),
                    }
                }
            }
        );
        serde_json::from_value(value).unwrap()
    }
}

/// JWT Secret config according to which the
/// incoming JWT will be decoded.
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, JsonSchema)]
#[schemars(title = "JWTKeyConfig")]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct JWTKeyConfig {
    #[serde(with = "JWTAlgorithm")]
    /// The algorithm used to decode the JWT.
    pub algorithm: jwt::Algorithm,
    /// The key to use for decoding the JWT.
    pub key: open_dds::EnvironmentValue,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct HasuraClaims {
    /// The role that will be used when the `x-mokeql-role`
    /// is not passed by the user.
    #[serde(rename = "x-mokeql-default-role")]
    pub default_role: Role,
    /// List of the acceptable values of the `x-mokeql-role`
    /// value.
    #[serde(rename = "x-mokeql-allowed-roles")]
    pub allowed_roles: Vec<Role>,
    /// Any other session variables, that are required
    /// as per the user's defined permissions.
    /// For example, things like `x-hasura-user-id` can go here.
    #[serde(flatten)]
    pub custom_claims: HashMap<SessionVariableName, JsonSessionVariableValue>,
}

/// What a verification produces, and the verified-token cache keeps.
#[derive(Clone)]
pub(crate) struct Verified {
    pub principal: Option<Principal>,
    pub claims: HasuraClaims,
    pub scope: Option<std::sync::Arc<str>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    /// Subject of the JWT.
    pub sub: Option<String>,
    /// Issue of the JWT.
    pub iss: Option<String>,
    /// Audience, recipient for which the JWT is intended.
    pub aud: Option<String>,
    /// Expiration time, time (in seconds) after which the JWT expires.
    pub exp: u64,
    /// Issued at time, time at which the JWT was issued;
    /// can be used to determine age of the JWT.
    pub iat: u64,
    /// Parse unrecognized fields in this HashMap. Primarily, we
    /// have to parse the `HasuraClaims` from this.
    #[serde(flatten)]
    pub unrecognized_claims: HashMap<String, Value>,
}

/// Gets the decoding key according to the decrypting algorithm
pub(crate) fn get_decoding_key(secret_config: &JWTKeyConfig) -> Result<DecodingKey, Error> {
    let secret_key = secret_config.key.value.as_bytes();
    match secret_config.algorithm {
        jwt::Algorithm::HS256 | jwt::Algorithm::HS384 | jwt::Algorithm::HS512 => {
            Ok(jwt::DecodingKey::from_secret(secret_key))
        }
        jwt::Algorithm::ES256 | jwt::Algorithm::ES384 => jwt::DecodingKey::from_ec_pem(secret_key),
        jwt::Algorithm::RS256
        | jwt::Algorithm::RS384
        | jwt::Algorithm::RS512
        | jwt::Algorithm::PS256
        | jwt::Algorithm::PS384
        | jwt::Algorithm::PS512 => jwt::DecodingKey::from_rsa_pem(secret_key),
        jwt::Algorithm::EdDSA => jwt::DecodingKey::from_ed_pem(secret_key),
    }
    .map_err(|e| Error::Internal(InternalError::JWTDecodingKeyError(e)))
}

pub(crate) fn get_acceptable_algorithms_for_key(jwk: &jwt::jwk::Jwk) -> Vec<jwt::Algorithm> {
    match &jwk.algorithm {
        // Elliptic curve family algorithms
        jsonwebtoken::jwk::AlgorithmParameters::EllipticCurve(_) => {
            vec![jwt::Algorithm::ES256, jwt::Algorithm::ES384]
        }
        // RSA family algorithms
        jsonwebtoken::jwk::AlgorithmParameters::RSA(_) => vec![
            jwt::Algorithm::RS256,
            jwt::Algorithm::RS384,
            jwt::Algorithm::RS512,
            jwt::Algorithm::PS256,
            jwt::Algorithm::PS384,
            jwt::Algorithm::PS512,
        ],
        // HMAC family algorithms
        jsonwebtoken::jwk::AlgorithmParameters::OctetKey(_) => vec![
            jwt::Algorithm::HS256,
            jwt::Algorithm::HS384,
            jwt::Algorithm::HS512,
        ],
        // Edwards-curve algorithms
        jsonwebtoken::jwk::AlgorithmParameters::OctetKeyPair(_) => vec![jwt::Algorithm::EdDSA],
    }
}

fn get_claims_mapping_entry_value<T: for<'de> serde::Deserialize<'de> + Clone>(
    claim_name: String,
    claims_mapping_entry: &JWTClaimsMappingEntry<T>,
    json_value: &serde_json::Value,
) -> Result<Option<T>, Error> {
    match claims_mapping_entry {
        JWTClaimsMappingEntry::Literal(literal_value) => Ok(Some(literal_value.clone())),
        JWTClaimsMappingEntry::Path(JWTClaimsMappingPathEntry { path, default }) => {
            Ok(match json_value.pointer(path.as_str()) {
                Some(v) => Some(
                    serde_json::from_value(v.clone())
                        .map_err(|e| Error::ParseClaimsMapEntryError { claim_name, err: e })?,
                ),
                None => default.clone(),
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudienceValidationMode {
    /// If the JWT contains an aud claim, it must be validated against the audience configured in the AuthConfig.
    /// If one is not configured, the JWT will be rejected.
    Required,

    /// If the JWT contains an aud claim, it will be validated against the audience configured in the AuthConfig,
    /// but only if one is configured. This is a serious security issue, but this behaviour is retained for
    /// backwards compatibility and is disabled via the OpenDDFlag `RequireJwtAudienceValidationIfAudClaimPresent`
    Optional,
}

/// Determines whether a JWT error should be treated as a client error (4xx) or server error (5xx)
#[allow(clippy::match_same_arms)]
fn categorize_jwt_error(jwt_error: jwt::errors::Error) -> Error {
    use jwt::errors::ErrorKind;

    match jwt_error.kind() {
        // Client errors - issues with the token provided by the client These are clearly client-side validation
        // failures
        ErrorKind::ExpiredSignature
        | ErrorKind::InvalidToken
        | ErrorKind::InvalidSignature
        | ErrorKind::InvalidIssuer
        | ErrorKind::InvalidAudience
        | ErrorKind::InvalidSubject
        | ErrorKind::ImmatureSignature
        | ErrorKind::MissingRequiredClaim(_) => Error::JWTValidationError(jwt_error),

        // Server errors - issues with server configuration or key management These indicate problems with the server
        // setup, not the client's token
        ErrorKind::InvalidEcdsaKey
        | ErrorKind::InvalidRsaKey(_)
        | ErrorKind::RsaFailedSigning
        | ErrorKind::InvalidAlgorithmName
        | ErrorKind::InvalidKeyFormat
        | ErrorKind::InvalidAlgorithm
        | ErrorKind::MissingAlgorithm
        | ErrorKind::Crypto(_) => Error::Internal(InternalError::JWTDecodingError(jwt_error)),

        // Ambiguous errors - could be either client or server issues We treat these as server errors to maintain
        // backward compatibility These could be caused by malformed tokens (client) or server parsing issues
        ErrorKind::Base64(_) | ErrorKind::Json(_) | ErrorKind::Utf8(_) => {
            Error::Internal(InternalError::JWTDecodingError(jwt_error))
        }

        // Catch-all for any future error variants added to the jsonwebtoken library Default to internal error for now,
        // but when new variants are added, they should be explicitly categorized above
        _ => Error::Internal(InternalError::JWTDecodingError(jwt_error)),
    }
}

#[cfg(test)]
pub(crate) async fn decode_and_parse_hasura_claims(
    http_client: &reqwest::Client,
    jwt_config: &JWTConfig,
    jwt: String,
    audience_validation_mode: AudienceValidationMode,
) -> Result<HasuraClaims, Error> {
    verify(
        http_client,
        jwt_config,
        &jwt,
        Policy::Standard(audience_validation_mode),
    )
    .await
    .map(|v| v.claims)
}

pub(crate) enum Policy<'a> {
    Standard(AudienceValidationMode),
    ProtectedResource(&'a str),
}

pub(crate) async fn verify(
    http_client: &reqwest::Client,
    jwt_config: &JWTConfig,
    jwt: &str,
    policy: Policy<'_>,
) -> Result<Verified, Error> {
    // MokeQL: a token that verified recently is served from the
    // verified-token cache (ADR 0020, section 3); `nbf` and `exp` are
    // re-checked against the clock on every hit.
    let state = jwt_config.state();
    let now = jwt::get_current_timestamp();
    let token_key = match policy {
        Policy::Standard(mode) => state.tokens.key(jwt, mode as u8),
        Policy::ProtectedResource(resource) => state.tokens.resource_key(jwt, resource),
    };
    if let Some(verified) = state.tokens.get(token_key.as_ref(), now) {
        return Ok(verified);
    }
    // Read before the keys: a key change during this verification drops
    // what it caches. A key set this request refreshes itself comes with
    // the generation of that change.
    let mut key_generation = state.tokens.generation();

    let prepared_key = match &jwt_config.key {
        JWTKey::Fixed(conf) => state.fixed_key(conf)?,
        JWTKey::JwkFromUrl(jwk_url) => {
            let header = decode_header(jwt).map_err(Error::ErrorDecodingAuthorizationHeader)?;
            // A symmetric key published by a JWKS endpoint cannot authenticate
            // its issuer. Reject it before fetching any keys.
            if matches!(policy, Policy::ProtectedResource(_))
                && matches!(
                    header.alg,
                    jwt::Algorithm::HS256 | jwt::Algorithm::HS384 | jwt::Algorithm::HS512
                )
            {
                return Err(Error::JWTValidationError(
                    jwt::errors::ErrorKind::InvalidAlgorithm.into(),
                ));
            }
            let kid = header.kid.ok_or(Error::KidHeaderNotFound)?;
            state
                .jwks
                .key(http_client, jwk_url, &kid, || {
                    key_generation = state.tokens.invalidate_all();
                })
                .await?
        }
    };

    let mut validation = Validation::default();
    validation.algorithms.clone_from(&prepared_key.algorithms);
    match policy {
        Policy::Standard(mode) => {
            validation.validate_aud = mode == AudienceValidationMode::Required;
            if let Some(aud) = &jwt_config.audience {
                validation.set_audience(&aud.iter().collect::<Vec<_>>());
            }
            if let Some(leeway) = jwt_config.allowed_skew {
                validation.leeway = leeway;
            }
        }
        Policy::ProtectedResource(resource) => {
            validation.set_required_spec_claims(&["exp", "iss", "aud"]);
            validation.set_audience(&[resource]);
            validation.validate_aud = true;
            validation.leeway = 0;
        }
    }

    if let Some(issuer) = &jwt_config.issuer {
        validation.set_issuer(&[issuer]);
    }

    // MokeQL: a token is rejected before its `nbf`, with the same leeway as
    // `exp` (#159). The verified-token cache is stricter: it serves and
    // caches no token before its `nbf`, with no leeway.
    validation.validate_nbf = true;
    let claims: serde_json::Value = decode(jwt, &prepared_key.key, &validation)
        .map_err(categorize_jwt_error)?
        .claims;

    // jsonwebtoken 9 permits issuer arrays and exp == now, and ignores an
    // unparseable optional nbf. Require the same whole seconds the cache uses.
    if matches!(policy, Policy::ProtectedResource(_)) {
        let at = jwt::get_current_timestamp();
        if claims["iss"]
            .as_str()
            .is_none_or(|iss| Some(iss) != jwt_config.issuer.as_deref())
            || claims["exp"].as_u64().is_none_or(|exp| exp <= at)
            || claims
                .get("nbf")
                .is_some_and(|nbf| nbf.as_u64().is_none_or(|start| start > at))
        {
            return Err(Error::JWTValidationError(
                jwt::errors::ErrorKind::InvalidToken.into(),
            ));
        }
    }

    let mapped_claims = match &jwt_config.claims_config {
        // This case can be avoided, if we can use serde's `Default` and `Flatten`
        // together, but unfortunately that is not possible at the moment.
        // https://github.com/serde-rs/serde/issues/1626
        JWTClaimsConfig::Namespace(JWTClaimsNamespace {
            claims_format,
            location: claims_namespace_path,
        }) => {
            let unprocessed_hasura_claims = claims.pointer(claims_namespace_path.as_str()).ok_or(
                InternalError::HasuraClaimsNotFound {
                    path: claims_namespace_path.to_string(),
                },
            )?;

            let hasura_claims: HasuraClaims = match claims_format {
                JWTClaimsFormat::Json => serde_json::from_value(unprocessed_hasura_claims.clone())
                    .map_err(InternalError::JSONParseError),
                JWTClaimsFormat::StringifiedJson => {
                    let stringified_hasura_claims = unprocessed_hasura_claims
                        .as_str()
                        .ok_or(Error::ExpectedStringifiedJson)?;
                    serde_json::from_str(stringified_hasura_claims)
                        .map_err(InternalError::JSONParseError)
                }
            }?;
            hasura_claims
        }
        JWTClaimsConfig::Locations(claims_mappings) => {
            let default_role = get_claims_mapping_entry_value(
                mokeql_brand::JWT_DEFAULT_ROLE_CLAIM.to_string(),
                &claims_mappings.default_role,
                &claims,
            )?
            .ok_or(Error::RequiredClaimNotFound {
                claim_name: mokeql_brand::JWT_DEFAULT_ROLE_CLAIM.to_string(),
            })?;

            let allowed_roles = get_claims_mapping_entry_value(
                mokeql_brand::JWT_ALLOWED_ROLES_CLAIM.to_string(),
                &claims_mappings.allowed_roles,
                &claims,
            )?
            .ok_or(Error::RequiredClaimNotFound {
                claim_name: mokeql_brand::JWT_ALLOWED_ROLES_CLAIM.to_string(),
            })?;
            let mut custom_claims = HashMap::new();

            for (claim_name, claims_mapping_entry) in &claims_mappings.custom_claims {
                let claim_value = get_claims_mapping_entry_value(
                    claim_name.to_string(),
                    claims_mapping_entry,
                    &claims,
                )?;
                claim_value.map(|claim_val| custom_claims.insert(claim_name.clone(), claim_val));
            }

            HasuraClaims {
                default_role,
                allowed_roles,
                custom_claims,
            }
        }
    };
    if !mapped_claims
        .allowed_roles
        .contains(&mapped_claims.default_role)
    {
        return Err(Error::DisallowedDefaultRole);
    }
    // Reject both mapped and namespaced variables before build_allowed_roles
    // or role emulation. Cache hits reuse this validation.
    if mapped_claims
        .custom_claims
        .keys()
        .any(SessionVariableName::is_principal)
    {
        return Err(Error::ReservedPrincipal);
    }
    let scope = match policy {
        Policy::Standard(_) => None,
        Policy::ProtectedResource(_) => claims["scope"].as_str().map(Into::into),
    };
    // A signer for a different auth mode must not be able to assert another
    // issuer's namespace. Legacy reads without a pinned issuer still work.
    let principal = jwt_config.issuer.as_deref().and_then(|issuer| {
        if claims["iss"].as_str()? != issuer {
            return None;
        }
        Principal::from_verified(issuer, claims["sub"].as_str()?)
    });
    Ok(state.tokens.remember(
        token_key,
        key_generation,
        &claims,
        now,
        jwt.len(),
        Verified {
            principal,
            claims: mapped_claims,
            scope,
        },
    ))
}

pub(crate) fn get_authorization_token(
    token_location: &JWTTokenLocation,
    headers: &HeaderMap,
) -> Result<String, Error> {
    Ok(match token_location {
        JWTTokenLocation::BearerAuthorization => {
            let authorization_header: &HeaderValue = {
                headers
                    .get(AUTHORIZATION)
                    .ok_or(Error::AuthorizationHeaderSourceNotFound {
                        header_name: "Authorization".to_string(),
                    })?
            };
            let authorization_header: String = authorization_header
                .to_str()
                .map_err(|e| Error::AuthorizationHeaderParseError {
                    err: e.to_string(),
                    header_name: "Authorization".to_string(),
                })?
                .to_string();
            let bearer_token = match authorization_header
                .split_whitespace()
                .collect::<Vec<&str>>()
                .as_slice()
            {
                ["Bearer", auth_token] => Ok(*auth_token),
                _ => Err(Error::AuthorizationHeaderParseError {
                    err:
                    "The `Authorization` header is expected to be in the format of `Bearer <JWT>`"
                            .to_string(),
                    header_name: "Authorization".to_string(),
                }),
            }?;
            bearer_token.to_string()
        }
        JWTTokenLocation::Header(JWTHeaderLocation { name }) => headers
            .get(name)
            .ok_or(Error::AuthorizationHeaderSourceNotFound {
                header_name: name.clone(),
            })?
            .to_str()
            .map_err(|e| Error::AuthorizationHeaderParseError {
                err: e.to_string(),
                header_name: name.clone(),
            })?
            .to_string(),

        JWTTokenLocation::Cookie(JWTCookieLocation { name }) => {
            let cookie_header = headers
                .get(COOKIE)
                .ok_or(Error::CookieNotFound)?
                .to_str()
                .map_err(|e| Error::AuthorizationHeaderParseError {
                    err: e.to_string(),
                    header_name: "Cookie".to_string(),
                })?;

            let (cookie_name, cookie_value) = {
                let cookie_value =
                    Cookie::parse(cookie_header).map_err(|e| Error::CookieParseError { err: e })?;
                (cookie_value.name_raw(), cookie_value.value_raw())
            };
            if cookie_name == Some(name) {
                cookie_value
                    .ok_or(Error::MissingCookieValue {
                        cookie_name: name.clone(),
                    })?
                    .to_string()
            } else {
                return Err(Error::CookieNameNotFound {
                    cookie_name: name.clone(),
                });
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use jsonwebkey as jwk;
    use jwk::{Algorithm::ES256, JsonWebKey};
    use jwt::{EncodingKey, encode};
    use openssl::pkey::PKey;
    use openssl::rsa::Rsa;
    use tokio;

    use super::*;

    /// The names of the keys `value`, a JSON object, has.
    fn object_keys(value: &serde_json::Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    // serde's `rename` takes only string literals, so the role claim names are
    // spelled at their fields; this keeps them equal to the brand constants.
    #[test]
    fn role_claim_names_are_the_brand_constants() -> anyhow::Result<()> {
        let mut expected = vec![
            mokeql_brand::JWT_ALLOWED_ROLES_CLAIM,
            mokeql_brand::JWT_DEFAULT_ROLE_CLAIM,
        ];
        expected.sort_unstable();

        let claims = serde_json::to_value(HasuraClaims {
            default_role: Role::new("user"),
            allowed_roles: vec![Role::new("user")],
            custom_claims: HashMap::new(),
        })?;
        assert_eq!(object_keys(&claims), expected);

        let claims_map = serde_json::to_value(JWTClaimsMap {
            default_role: JWTClaimsMappingEntry::Literal(Role::new("user")),
            allowed_roles: JWTClaimsMappingEntry::Literal(vec![Role::new("user")]),
            custom_claims: HashMap::new(),
        })?;
        assert_eq!(object_keys(&claims_map), expected);
        Ok(())
    }

    /// The namespace upstream's tokens keep their claims under.
    const UPSTREAM_NAMESPACE: &str = "claims.jwt.hasura.io";

    /// A token whose role claims are the object at `namespace`, signed for
    /// `JWTConfig::example()` (HS256, key `token`).
    fn token_with_role_claims_at(namespace: &str) -> anyhow::Result<String> {
        let claims: Claims = serde_json::from_value(json!({
            "sub": "1234567890",
            "iat": 1693439022,
            "exp": 1916239022,
            (namespace): {
                "x-mokeql-default-role": "user",
                "x-mokeql-allowed-roles": ["user"],
            },
        }))?;
        Ok(encode(
            &jwt::Header::default(),
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?)
    }

    /// The default role the token authenticates with under `config`.
    async fn default_role_with(config: &JWTConfig, token: String) -> Result<Role, Error> {
        let claims = decode_and_parse_hasura_claims(
            &reqwest::Client::new(),
            config,
            token,
            AudienceValidationMode::Required,
        )
        .await?;
        Ok(claims.default_role)
    }

    // The example config, the one the auth config JSON Schema documents, reads
    // the claims from the default namespace. A token keeping its claims there
    // authenticates with it; a token under upstream's namespace does not until
    // the config's `claimsConfig.namespace.location` points at that namespace.
    // The namespaces are spelled out, so a change clients would notice fails.
    #[tokio::test]
    async fn the_default_claims_namespace_is_mokeqls() -> anyhow::Result<()> {
        let default_config = JWTConfig::example();
        let mokeql_token = token_with_role_claims_at("claims.jwt.mokeql.com")?;
        assert_eq!(
            default_role_with(&default_config, mokeql_token).await?,
            Role::new("user")
        );

        let upstream_token = token_with_role_claims_at(UPSTREAM_NAMESPACE)?;
        let error = default_role_with(&default_config, upstream_token.clone())
            .await
            .expect_err("a token under upstream's namespace needs it configured");
        assert!(matches!(error, Error::Internal(_)), "{error:?}");
        assert!(
            error.to_string().ends_with(&format!(
                " claims not found in the JWT at /{}",
                mokeql_brand::JWT_DEFAULT_NAMESPACE
            )),
            "{error}"
        );

        let mut upstream_config = JWTConfig::example();
        upstream_config.claims_config = JWTClaimsConfig::Namespace(JWTClaimsNamespace {
            claims_format: JWTClaimsFormat::Json,
            location: PointerBuf::from_tokens([UPSTREAM_NAMESPACE]),
        });
        assert_eq!(
            default_role_with(&upstream_config, upstream_token).await?,
            Role::new("user")
        );
        Ok(())
    }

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

    fn get_encoded_claims(alg: jwt::Algorithm) -> anyhow::Result<String> {
        let hasura_claims = get_default_hasura_claims();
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

    fn get_all_jwt_algorithms() -> Vec<jwt::Algorithm> {
        vec![
            jwt::Algorithm::HS256,
            jwt::Algorithm::HS384,
            jwt::Algorithm::HS512,
            jwt::Algorithm::ES256,
            jwt::Algorithm::ES384,
            jwt::Algorithm::RS256,
            jwt::Algorithm::RS384,
            jwt::Algorithm::RS512,
            jwt::Algorithm::PS256,
            jwt::Algorithm::PS384,
            jwt::Algorithm::PS512,
            jwt::Algorithm::EdDSA,
        ]
    }

    #[test]
    // This test emulates scenarios where JWT location is supplied as different sources - Bearer token, Custom header and Cookie
    fn test_jwt_header_source() -> anyhow::Result<()> {
        let mut header_map = HeaderMap::new();

        // Authorization header tests

        header_map.insert(AUTHORIZATION, "Bearer my_authorization_token".parse()?);

        assert_eq!(
            get_authorization_token(&JWTTokenLocation::BearerAuthorization, &header_map)?,
            "my_authorization_token"
        );

        header_map.insert(&AUTHORIZATION, "Bearer_my_authorization_token".parse()?);
        assert_eq!(
            get_authorization_token(&JWTTokenLocation::BearerAuthorization, &header_map)
                .unwrap_err()
                .to_string(),
            "Error in parsing the Authorization header: The `Authorization` header is expected to be in the format of `Bearer <JWT>`"
        );

        // Custom header tests

        header_map.insert("custom-jwt-header", "my_authorization_token".parse()?);
        assert_eq!(
            get_authorization_token(
                &JWTTokenLocation::Header(JWTHeaderLocation {
                    name: "custom-jwt-header".to_string()
                }),
                &header_map
            )?,
            "my_authorization_token"
        );

        // Cookie tests
        header_map.insert("Cookie", "my_cookie=my_authorization_token".parse()?);
        assert_eq!(
            get_authorization_token(
                &JWTTokenLocation::Cookie(JWTCookieLocation {
                    name: "my_cookie".to_string()
                }),
                &header_map
            )?,
            "my_authorization_token"
        );

        assert_eq!(
            get_authorization_token(
                &JWTTokenLocation::Cookie(JWTCookieLocation {
                    name: "non_existent_cookie".to_string()
                }),
                &header_map
            )
            .unwrap_err()
            .to_string(),
            "JWT Authorization token source: cookie name non_existent_cookie not found in the Cookie header"
        );
        Ok(())
    }

    #[tokio::test]
    // This test checks if the JSON claims are decoded correctly from the encoded JWT using HS256 algorithm
    async fn test_jwt_encode_and_decode() -> anyhow::Result<()> {
        let hasura_claims = get_default_hasura_claims();
        let encoded_claims = get_encoded_claims(jwt::Algorithm::HS256)?;

        let jwt_secret_config_json = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                  "namespace": {
                     "claimsFormat": "Json",
                     "location": jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]),
                  }
               }
            }
        );

        let jwt_config: JWTConfig = serde_json::from_value(jwt_secret_config_json)?;

        let http_client = reqwest::Client::new();

        let decoded_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await?;
        assert_eq!(hasura_claims, decoded_claims);
        Ok(())
    }

    #[tokio::test]
    // This test emulates if the stringified JSON claims are decoded correctly from the encoded JWT using HS256 algorithm
    async fn test_jwt_stringified_hasura_claims() -> anyhow::Result<()> {
        let jwt_secret_config_value = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                  "namespace": {
                     "claimsFormat": "StringifiedJson",
                     "location": jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]),
                  }
               }
            }
        );

        let jwt_config = serde_json::from_value(jwt_secret_config_value)?;

        let hasura_claims = get_default_hasura_claims();
        let stringified_hasura_claims = serde_json::to_string(&hasura_claims)?;
        let claims = get_claims(
            &serde_json::to_value(stringified_hasura_claims)?,
            jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]).as_str(),
        )?;
        let alg = jwt::Algorithm::HS256;
        let jwt_header = jwt::Header {
            alg,
            ..Default::default()
        };

        let encoded_claims = encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?;

        let http_client = reqwest::Client::new();

        let decoded_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await?;
        assert_eq!(hasura_claims, decoded_claims);
        Ok(())
    }

    #[tokio::test]
    // This test emulates a scenario where Hasura claims are present in a different namespace path
    async fn test_jwt_claims_namespace_path() -> anyhow::Result<()> {
        let alg = jwt::Algorithm::HS256;

        let jwt_secret_config_json = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                  "namespace": {
                     "claimsFormat": "Json",
                     "location": "/foo/hasuraClaims"
                  }
               }
            }
        );

        let jwt_config = serde_json::from_value(jwt_secret_config_json)?;

        let hasura_claims = get_default_hasura_claims();
        let claims_json = json!(
            {
                "sub": "1234567890",
                "name": "John Doe",
                "iat": 1693439022,
                "exp": 1916239022,
                "foo": {
                    "hasuraClaims": {
                        "x-mokeql-default-role": "user",
                        "x-mokeql-allowed-roles": ["foo", "bar", "user"],
                        "x-hasura-user-id": "1"
                    }
                }
            }
        );
        let claims: Claims = serde_json::from_value(claims_json)?;

        let jwt_header = jwt::Header {
            alg,
            ..Default::default()
        };
        let encoded_claims = encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?;

        let http_client = reqwest::Client::new();

        let decoded_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await?;
        assert_eq!(hasura_claims, decoded_claims);
        Ok(())
    }

    #[tokio::test]
    // This test emulates a scenario where each location of the Hasura claims is specified explicitly
    async fn test_jwt_claims_mapping() -> anyhow::Result<()> {
        let alg = jwt::Algorithm::HS256;

        let jwt_secret_config_json = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                 "locations": {
                     "x-mokeql-default-role": {
                        "path": {
                           "path": "/roles/2",
                           "default": "user"
                         }
                     },
                     "x-mokeql-allowed-roles": {
                        "path": {
                          "path": "/roles"
                        }
                     },
                     "x-hasura-user-id": {
                        "literal": "1"
                     }
                  }
               }
            }
        );

        let jwt_config = serde_json::from_value(jwt_secret_config_json)?;

        let hasura_claims = get_default_hasura_claims();
        let claims_json = json!(
            {
                "sub": "1234567890",
                "name": "John Doe",
                "iat": 1693439022,
                "exp": 1916239022,
                "roles": [
                     "foo",
                     "bar",
                     "user"
                ]
            }
        );
        let claims: Claims = serde_json::from_value(claims_json)?;
        let jwt_header = jwt::Header {
            alg,
            ..Default::default()
        };
        let encoded_claims = encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?;

        let http_client = reqwest::Client::new();

        let decoded_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await?;
        assert_eq!(hasura_claims, decoded_claims);
        Ok(())
    }

    #[tokio::test]
    // This test emulates a scenario where each location of the Hasura claims is specified explicitly, but no custom claims are present
    async fn test_jwt_claims_mapping_with_no_custom_claims() -> anyhow::Result<()> {
        let alg = jwt::Algorithm::HS256;

        let jwt_secret_config_json = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                 "locations": {
                     "x-mokeql-default-role": {
                        "path": {
                           "path": "/roles/2",
                           "default": "user"
                         }
                     },
                     "x-mokeql-allowed-roles": {
                        "path": {
                          "path": "/roles"
                        }
                     }
                  }
               }
            }
        );

        let jwt_config = serde_json::from_value(jwt_secret_config_json)?;

        let mut hasura_claims = get_default_hasura_claims();
        hasura_claims.custom_claims.clear();

        let claims_json = json!(
            {
                "sub": "1234567890",
                "name": "John Doe",
                "iat": 1693439022,
                "exp": 1916239022,
                "roles": [
                     "foo",
                     "bar",
                     "user"
                ]
            }
        );
        let claims: Claims = serde_json::from_value(claims_json)?;
        let jwt_header = jwt::Header {
            alg,
            ..Default::default()
        };
        let encoded_claims = encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?;

        let http_client = reqwest::Client::new();

        let decoded_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await?;
        assert_eq!(hasura_claims, decoded_claims);
        Ok(())
    }

    #[tokio::test]
    // This test emulates a scenario where the location of the claim is a malformed json pointer
    async fn test_jwt_claims_mapping_with_malformed_json_pointer() -> anyhow::Result<()> {
        let jwt_secret_config_json = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                 "locations": {
                     "x-mokeql-default-role": {
                        "path": {
                           "path": "/roles/2",
                           "default": "user"
                         }
                     },
                     "x-mokeql-allowed-roles": {
                        "path": {
                          "path": "/roles"
                        }
                     },
                     "x-hasura-user-id": {
                        "path": {
                            "path": "custom_claims/user_id" // This is missing a leading slash
                        }
                     }
                  }
               }
            }
        );

        let jwt_config_result = serde_json::from_value::<JWTConfig>(jwt_secret_config_json);
        assert!(
            jwt_config_result.is_err(),
            "jwt_config_result should have been an error: {jwt_config_result:?}"
        );
        assert_eq!(
            jwt_config_result.unwrap_err().to_string(),
            "json pointer failed to parse; does not start with a slash ('/') and is not empty"
        );
        Ok(())
    }

    #[derive(Serialize)]
    struct JWKWithKeys {
        keys: Vec<JsonWebKey>,
    }

    #[tokio::test]
    // This test emulates scenarios where multiple JWKs are present and only the correct encoded JWT is used to decode the Hasura claims
    async fn test_jwk() -> anyhow::Result<()> {
        tracing_util::initialize_tracing(
            None,
            "test_jwk".to_string(),
            None,
            tracing_util::PropagateBaggage::Disable,
            tracing_util::ExportTracesStdout::Disable,
        )?;
        let mut server = mockito::Server::new_async().await;

        let url = server.url();

        let mut test_jwk_1 = jwk::JsonWebKey::new(jwk::Key::generate_p256());
        test_jwk_1.set_algorithm(ES256).unwrap();
        test_jwk_1.key_id = Some("random_kid".to_string());

        let mut test_jwk_2 = jwk::JsonWebKey::new(jwk::Key::generate_p256());
        test_jwk_2.set_algorithm(ES256).unwrap();
        test_jwk_2.key_id = Some("random_kid_2".to_string());

        let jwk_with_keys = JWKWithKeys {
            keys: vec![test_jwk_1.clone(), test_jwk_2],
        };

        // Create a mock
        let non_empty = mockito::Matcher::Regex(".+".to_string());
        let mock = server
            .mock("GET", "/jwk")
            // check W3C trace headers are present
            .match_header("traceparent", non_empty.clone())
            .match_header("tracestate", mockito::Matcher::Any)
            // check B3 trace headers are present
            .match_header("x-b3-traceid", non_empty.clone())
            .match_header("x-b3-spanid", non_empty)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_header("x-api-key", "1234")
            .with_body(serde_json::to_string(&jwk_with_keys).unwrap())
            .create();

        let http_client = reqwest::Client::new();
        let hasura_claims = get_default_hasura_claims();

        let claims: Claims = get_claims(
            &serde_json::to_value(&hasura_claims)?,
            jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]).as_str(),
        )?;

        let mut jwt_header = jwt::Header::new(jwt::Algorithm::ES256);
        jwt_header.kid = Some("random_kid".to_string());

        let authorization_token_1 = jwt::encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_ec_pem(test_jwk_1.key.to_pem().as_bytes())?,
        )?;

        let jwk_url = url + "/jwk";

        let jwt_config_json = json!({
            "key": {
               "jwkFromUrl": jwk_url,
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
        }
        );

        let jwt_config: JWTConfig = serde_json::from_value(jwt_config_json)?;

        let decoded_hasura_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            authorization_token_1,
            AudienceValidationMode::Required,
        )
        .await?;

        mock.assert();

        assert_eq!(hasura_claims, decoded_hasura_claims);

        let mut test_jwk_3 = jwk::JsonWebKey::new(jwk::Key::generate_p256());
        test_jwk_3.set_algorithm(ES256)?;
        test_jwk_3.key_id = Some("random_kid_3".to_string());

        let mut jwt_header_2 = jwt::Header::new(jwt::Algorithm::ES256);
        jwt_header_2.kid = Some("random_kid_3".to_string());

        let authorization_token_2 = jwt::encode(
            &jwt_header_2,
            &claims,
            &EncodingKey::from_ec_pem(test_jwk_3.key.to_pem().as_bytes())?,
        )?;

        assert_eq!(
            decode_and_parse_hasura_claims(
                &http_client,
                &jwt_config,
                authorization_token_2,
                AudienceValidationMode::Required
            )
            .await
            .unwrap_err()
            .to_string(),
            "Internal Error - No matching JWK found for the given kid: random_kid_3"
        );
        Ok(())
    }

    #[tokio::test]
    // This test verifies that expired JWT tokens return a client error (400) instead of server error (500)
    // while other JWT errors maintain backward compatibility and still return 500
    async fn test_expired_jwt_returns_client_error() -> anyhow::Result<()> {
        let hasura_claims = get_default_hasura_claims();

        // Create a JWT with an expired timestamp
        let expired_claims = json!(
            {
                "sub": "1234567890",
                "name": "John Doe",
                "iat": 1693439022,
                "exp": 1693439022, // Same as iat, so it's immediately expired
                "claims.jwt.hasura.io": hasura_claims
            }
        );
        let claims: Claims = serde_json::from_value(expired_claims)?;

        let jwt_header = jwt::Header {
            alg: jwt::Algorithm::HS256,
            ..Default::default()
        };

        let encoded_claims = encode(
            &jwt_header,
            &claims,
            &EncodingKey::from_secret("token".as_ref()),
        )?;

        let jwt_secret_config_json = json!(
            {
               "key": {
                 "fixed": {
                    "algorithm": "HS256",
                    "key": {
                       "value": "token"
                    }
                 }
               },
               "tokenLocation": {
                  "type": "BearerAuthorization"
               },
               "claimsConfig": {
                  "namespace": {
                     "claimsFormat": "Json",
                     "location": jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]),
                  }
               }
            }
        );

        let jwt_config: JWTConfig = serde_json::from_value(jwt_secret_config_json)?;
        let http_client = reqwest::Client::new();

        let result = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await;

        // Verify that we get a JWTValidationError (client error) not an Internal error
        assert!(result.is_err());
        let error = result.unwrap_err();
        match &error {
            Error::JWTValidationError(jwt_error) => {
                assert_eq!(jwt_error.kind(), &jwt::errors::ErrorKind::ExpiredSignature);
            }
            _ => panic!("Expected JWTValidationError but got: {error:?}"),
        }

        // Verify the status code is 400 (Bad Request)
        assert_eq!(error.to_status_code(), StatusCode::BAD_REQUEST);

        Ok(())
    }

    #[tokio::test]
    // This test emulates encoding and decoding of JWTs with all the JWT algorithms supported by Hasura
    async fn test_jwt_encode_and_decode_for_all_algorithms() -> anyhow::Result<()> {
        for alg in get_all_jwt_algorithms() {
            match alg {
                jwt::Algorithm::HS256 => {
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                               "algorithm": "HS256",
                               "key": {
                                  "value": "token"
                               }
                            }
                        }
                    );
                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::HS256),
                        EncodingKey::from_secret("token".as_ref()),
                    )
                    .await?;
                }
                jwt::Algorithm::HS384 => {
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                               "algorithm": "HS384",
                               "key": {
                                  "value": "token"
                               }
                            }
                        }
                    );
                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::HS384),
                        EncodingKey::from_secret("token".as_ref()),
                    )
                    .await?;
                }
                jwt::Algorithm::HS512 => {
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                               "algorithm": "HS512",
                               "key": {
                                  "value": "token"
                               }
                            }
                        }
                    );
                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::HS512),
                        EncodingKey::from_secret("token".as_ref()),
                    )
                    .await?;
                }
                jwt::Algorithm::ES256 => {
                    let mut test_jwk = jwk::JsonWebKey::new(jwk::Key::generate_p256());
                    test_jwk.set_algorithm(ES256)?;
                    test_jwk.key_id = Some("random_kid".to_string());
                    let test_jwk_public_key = test_jwk
                        .key
                        .to_public()
                        .ok_or(anyhow::anyhow!("not a public key"))?
                        .as_ref()
                        .clone()
                        .to_pem()
                        .replace('\n', "");
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                                "algorithm": "ES256",
                                "key": { "value": test_jwk_public_key }
                            }
                        }
                    );

                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::ES256),
                        EncodingKey::from_ec_pem(test_jwk.key.to_pem().as_bytes())?,
                    )
                    .await?;
                }
                jwt::Algorithm::RS256 => {
                    let rsa = Rsa::generate(2048)?;
                    let pkey = PKey::from_rsa(rsa)?;
                    let pub_key = String::from_utf8(pkey.public_key_to_pem()?)?.replace('\n', "");
                    let priv_key = pkey.private_key_to_pem_pkcs8()?;
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                                "algorithm": "RS256",
                                "key": { "value": pub_key }
                            }
                        }
                    );

                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::RS256),
                        EncodingKey::from_rsa_pem(&priv_key)?,
                    )
                    .await?;
                }
                jwt::Algorithm::RS384 => {
                    let rsa = Rsa::generate(3072)?;
                    let pkey = PKey::from_rsa(rsa)?;
                    let pub_key = String::from_utf8(pkey.public_key_to_pem()?)?.replace('\n', "");
                    let priv_key = pkey.private_key_to_pem_pkcs8()?;
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                                "algorithm": "RS384",
                                "key": { "value": pub_key }
                            }
                        }
                    );

                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::RS384),
                        EncodingKey::from_rsa_pem(&priv_key)?,
                    )
                    .await?;
                }
                jwt::Algorithm::RS512 => {
                    let rsa = Rsa::generate(4096)?;
                    let pkey = PKey::from_rsa(rsa)?;
                    let pub_key = String::from_utf8(pkey.public_key_to_pem()?)?.replace('\n', "");
                    let priv_key = pkey.private_key_to_pem_pkcs8()?;
                    let jwt_key_config = json!(
                        {
                            "fixed": {
                                "algorithm": "RS512",
                                "key": { "value": pub_key }
                            }
                        }
                    );

                    helper_test_jwt_encode_decode(
                        &jwt_key_config,
                        jwt::Header::new(jwt::Algorithm::RS512),
                        EncodingKey::from_rsa_pem(&priv_key)?,
                    )
                    .await?;
                }
                // TODO: Add tests for ES384, PS256, PS384, PS512, EdDSA
                _ => {}
            }
        }
        Ok(())
    }

    async fn helper_test_jwt_encode_decode(
        jwt_key_config: &serde_json::Value,
        jwt_header: jwt::Header,
        encoding_key: EncodingKey,
    ) -> anyhow::Result<()> {
        let hasura_claims = get_default_hasura_claims();
        let claims: Claims = get_claims(
            &serde_json::to_value(hasura_claims.clone())?,
            jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]).as_str(),
        )?;
        let encoded_claims = encode(&jwt_header, &claims, &encoding_key)?;
        let jwt_secret_config_json = json!({
            "key": jwt_key_config,
            "tokenLocation": {
                "type": "BearerAuthorization"
            },
            "claimsConfig": {
                "namespace": {
                    "claimsFormat": "Json",
                    "location": jsonptr::PointerBuf::from_tokens([DEFAULT_HASURA_CLAIMS_NAMESPACE]),
                },
            },
        });
        let jwt_config: JWTConfig = serde_json::from_value(jwt_secret_config_json)?;
        let http_client = reqwest::Client::new();
        let decoded_claims = decode_and_parse_hasura_claims(
            &http_client,
            &jwt_config,
            encoded_claims,
            AudienceValidationMode::Required,
        )
        .await
        .unwrap();
        assert_eq!(hasura_claims, decoded_claims);
        Ok(())
    }
}
