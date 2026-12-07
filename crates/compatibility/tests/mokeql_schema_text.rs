//! The compatibility config's JSON Schema names MokeQL, never the upstream
//! brand, in its titles and descriptions (#18; docs/spec/08-rebranding.md,
//! "Phase A"). Its `$id` URLs move with #17, so only titles and descriptions
//! are checked here. The same check of the metadata schema is in
//! `crates/open-dds/tests/mokeql_schema_text.rs`.

use compatibility::{CompatibilityConfigV1, CompatibilityConfigV2};
use open_dds::traits::{OpenDd, gen_root_schema_for};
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

fn schema<T: OpenDd>() -> Value {
    serde_json::to_value(gen_root_schema_for::<T>(
        &mut schemars::r#gen::SchemaGenerator::default(),
    ))
    .unwrap()
}

#[test]
fn no_title_or_description_names_the_upstream_brand() {
    for schema in [
        schema::<CompatibilityConfigV1>(),
        schema::<CompatibilityConfigV2>(),
    ] {
        assert_eq!(
            titles_and_descriptions_naming_the_brand(&schema),
            Vec::<String>::new()
        );
    }
}

#[test]
fn the_date_is_described_against_the_mokeql_engine() {
    let text = schema::<CompatibilityConfigV2>().to_string();
    assert!(
        text.contains(
            "Any backwards incompatible changes made to the MokeQL engine after this date \
             won't impact the metadata"
        ),
        "{text}"
    );
}
