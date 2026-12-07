//! The OpenDD metadata JSON Schema (`metadata.jsonschema`) names MokeQL, never
//! the upstream brand, in its titles and descriptions (#18;
//! docs/spec/08-rebranding.md, "Phase A"). Its `$id` URLs move with #17 and
//! its example values with #21 and #22, so only titles and descriptions are
//! checked here.

use open_dds::traits::gen_root_schema_for;
use serde_json::{Value, json};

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

fn metadata_schema() -> Value {
    let schema =
        gen_root_schema_for::<open_dds::Metadata>(&mut schemars::r#gen::SchemaGenerator::default());
    serde_json::to_value(schema).unwrap()
}

#[test]
fn no_title_or_description_names_the_upstream_brand() {
    assert_eq!(
        titles_and_descriptions_naming_the_brand(&metadata_schema()),
        Vec::<String>::new()
    );
}

#[test]
fn the_root_description_names_the_mokeql_engine() {
    assert_eq!(
        metadata_schema()["description"],
        "All of the metadata required to run the MokeQL engine."
    );
}

/// The check finds the brand at any depth and in any case, in titles and
/// descriptions, and not in `$id`s or in a property named `description`.
#[test]
fn the_check_finds_the_brand_in_titles_and_descriptions() {
    let upper = UPSTREAM_BRAND.to_uppercase();
    let schema = json!({
        "title": format!("{upper} title"),
        "$id": format!("https://{UPSTREAM_BRAND}.example/x"),
        "definitions": {
            "X": { "anyOf": [{ "description": format!("a {UPSTREAM_BRAND} feature") }] },
            "Y": { "properties": { "description": { "type": "string" } } }
        }
    });
    assert_eq!(
        titles_and_descriptions_naming_the_brand(&schema),
        vec![
            format!("{upper} title"),
            format!("a {UPSTREAM_BRAND} feature")
        ]
    );
}
