//! The OpenAPI document of the JSON:API frontend is titled
//! "MokeQL JSON:API (alpha)" for every role (#18; docs/spec/08-rebranding.md,
//! "Phase A"). The metadata is the golden tests' (`tests/static/metadata.json`).
//!
//! The title is spelled out here rather than built from `mokeql-brand`, so a
//! change to it that clients would notice fails this test.

use std::path::PathBuf;

fn catalog() -> jsonapi::Catalog {
    let metadata_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("static")
        .join("metadata.json");
    let metadata_json =
        serde_json::from_str(&std::fs::read_to_string(metadata_path).unwrap()).unwrap();
    let metadata: open_dds::Metadata =
        open_dds::traits::OpenDd::deserialize(metadata_json, jsonpath::JSONPath::new()).unwrap();
    let configuration = metadata_resolve::configuration::Configuration::default();
    let (resolved, _warnings) = metadata_resolve::resolve(metadata, &configuration).unwrap();
    let (catalog, _warnings) = jsonapi::Catalog::new(&resolved);
    catalog
}

#[test]
fn the_openapi_title_is_mokeql_json_api_alpha() {
    let catalog = catalog();
    assert!(!catalog.state_per_role.is_empty());
    for (role, state) in &catalog.state_per_role {
        let spec = jsonapi::openapi_schema(state).unwrap();
        assert_eq!(spec.info.title, "MokeQL JSON:API (alpha)", "role {role}");
    }
}
