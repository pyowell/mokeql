//! Synthetic signed requests shared by the route tests and instruction bench.
use axum::http::HeaderMap;
use entitlements::{Denied, EntitlementResolver, EntitlementStage, Lookup, Resolution};
pub use hasura_authn::{self as authn, entitlements};
use hasura_authn_core::{Session, authorize_identity};
use serde_json::{Value, json};

pub struct Memberships;

impl EntitlementResolver for Memberships {
    fn resolve(&self, _: Lookup<'_>) -> Resolution<'_> {
        Box::pin(async { Ok([("x-mokeql-projects".parse().unwrap(), json!([7]))].into()) })
    }
}

pub fn stage() -> EntitlementStage {
    EntitlementStage::new(42, ["x-mokeql-projects"], Memberships).unwrap()
}

pub fn state(config: &Value, stage: Option<EntitlementStage>) -> engine::EngineState {
    state_with_metadata(include_str!("../mokeql_names/metadata.json"), config, stage)
}

pub fn state_with_metadata(
    graph: &str,
    config: &Value,
    stage: Option<EntitlementStage>,
) -> engine::EngineState {
    let (metadata, mut auth) = engine::resolve_metadata(
        graph,
        &config.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    if let Some(stage) = stage {
        let (configured, warnings) = auth.with_entitlements(stage).unwrap();
        engine::print_warnings(warnings);
        auth = configured;
    }
    engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
    )
    .unwrap()
}

pub fn jwt_config(cache: bool) -> Value {
    let mut config: Value =
        serde_json::from_str(include_str!("../mokeql_names/auth_config.json")).unwrap();
    let jwt = &mut config["definition"]["mode"]["jwt"];
    jwt["issuer"] = json!("directory");
    jwt["verifiedTokenCache"] = json!({"enabled":cache});
    config
}

pub fn token(nonce: u8) -> String {
    token_for("user-7", nonce)
}

pub fn token_for(subject: &str, nonce: u8) -> String {
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({
            "sub":subject, "iss":"directory", "exp":4_102_444_800_u64, "nonce":nonce,
            "claims":{"x-mokeql-allowed-roles":["user","editor"], "x-mokeql-default-role":"user",
            "x-mokeql-projects":[7,9], "x-mokeql-extra":true, "x-mokeql-user-id":"user-7"}
        }),
        &jsonwebtoken::EncodingKey::from_secret(b"mokeql-names-test-secret"),
    )
    .unwrap()
}

pub async fn authorize(
    state: &engine::EngineState,
    headers: &HeaderMap,
) -> Result<Session, Denied> {
    let response = authn::authenticate(
        headers,
        &state.http_context.client,
        &state.auth_config,
        &state.auth_mode_header,
    )
    .await
    .map_err(|error| match error {
        authn::AuthError::Entitlements(reason) => reason,
        _ => Denied::Invalid,
    })?;
    authorize_identity(&response.identity, headers).map_err(|_| Denied::Invalid)
}
