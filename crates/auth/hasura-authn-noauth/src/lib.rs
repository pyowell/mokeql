// MokeQL modified this upstream file: the example noAuth config sets an x-mokeql-* session variable and fixed roles cannot supply a principal
use hasura_authn_core::{JsonSessionVariableValue, PRINCIPAL_FIELD, Role, SessionVariableName};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Deserialize, Clone, Debug, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
#[schemars(title = "NoAuthConfig")]
#[schemars(example = "NoAuthConfig::example")]
/// Configuration used when running engine without authentication
pub struct NoAuthConfig {
    /// role to assume whilst running the engine
    pub role: Role,
    /// static session variables to use whilst running the engine
    #[schemars(title = "SessionVariables")]
    #[serde(deserialize_with = "deserialize_session_variables")]
    pub session_variables: HashMap<SessionVariableName, JsonSessionVariableValue>,
}

fn deserialize_session_variables<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<SessionVariableName, JsonSessionVariableValue>, D::Error> {
    let variables = HashMap::deserialize(deserializer)?;
    if variables.keys().any(SessionVariableName::is_principal) {
        return Err(serde::de::Error::custom(format!(
            "{PRINCIPAL_FIELD} is reserved and cannot be a noAuth session variable"
        )));
    }
    Ok(variables)
}

impl NoAuthConfig {
    fn example() -> Self {
        serde_json::from_value(json! {
            {
                "role": "admin",
                "sessionVariables": {
                    "x-mokeql-user-id": "100"
                }
            }
        })
        .unwrap()
    }
}

pub fn identity_from_config(no_auth_config: &NoAuthConfig) -> hasura_authn_core::Identity {
    let mut allowed_roles = HashMap::new();

    // allow role
    allowed_roles.insert(
        no_auth_config.role.clone(),
        hasura_authn_core::RoleAuthorization {
            role: no_auth_config.role.clone(),
            session_variables: no_auth_config
                .session_variables
                .iter()
                .map(|(k, v)| (k.clone(), v.clone().into()))
                .collect(),
            allowed_session_variables_from_request: hasura_authn_core::SessionVariableList::Some(
                HashSet::new(),
            ),
        },
    );

    hasura_authn_core::Identity::Specific {
        principal: None,
        default_role: no_auth_config.role.clone(),
        allowed_roles,
    }
}

#[test]
fn fixed_sessions_reject_the_reserved_principal_name() {
    for name in ["x-mokeql-principal", " X-MokeQL-Principal "] {
        let error = serde_json::from_value::<NoAuthConfig>(json!({
            "role":"reader", "sessionVariables":{(name):"spoof"}
        }))
        .unwrap_err();
        assert!(error.to_string().contains("x-mokeql-principal"));
    }
}

#[test]
fn a_fixed_role_and_user_variable_supply_no_principal() {
    assert!(
        identity_from_config(&NoAuthConfig::example())
            .principal()
            .is_none()
    );
}
