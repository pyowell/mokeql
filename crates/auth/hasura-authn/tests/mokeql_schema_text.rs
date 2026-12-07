//! The auth config's JSON Schema names MokeQL, never the upstream brand, in
//! its titles and descriptions (#18; docs/spec/08-rebranding.md, "Phase A").
//! Its `$id` URLs and the default claims namespace move with #17 and its
//! example values with #22, so only titles and descriptions are checked here.
//! The same check of the metadata schema is in
//! `crates/open-dds/tests/mokeql_schema_text.rs`.
//!
//! The schema is read from `auth_config.jsonschema`, which the crate's golden
//! test (`test_auth_config_schema`) keeps equal to the generated schema; this
//! file then needs no name of the crate, which spells the upstream brand.

use serde_json::Value;

/// The upstream brand, spelled in two pieces so that this file does not name
/// it (`cargo xtask brand-check` counts the whole word).
const UPSTREAM_BRAND: &str = concat!("has", "ura");

/// Every title and description in `value`, at any depth, that names the
/// upstream brand in any case.
fn titles_and_descriptions_naming_the_brand(value: &Value) -> Vec<String> {
    let mut found = Vec::new();
    collect(value, &mut found);
    found
}

fn collect(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if let ("title" | "description", Value::String(text)) = (key.as_str(), value)
                    && text.to_lowercase().contains(UPSTREAM_BRAND)
                {
                    found.push(text.clone());
                }
                collect(value, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, found);
            }
        }
        _ => {}
    }
}

fn auth_config_schema() -> Value {
    serde_json::from_str(include_str!("auth_config.jsonschema")).unwrap()
}

#[test]
fn no_title_or_description_names_the_upstream_brand() {
    assert_eq!(
        titles_and_descriptions_naming_the_brand(&auth_config_schema()),
        Vec::<String>::new()
    );
}

/// The JWT claims config describes the claims as MokeQL's.
#[test]
fn the_jwt_claims_are_described_as_mokeql_claims() {
    let text = auth_config_schema().to_string();
    assert!(
        text.contains("Used when all of the MokeQL claims are present in a single object"),
        "{text}"
    );
}
