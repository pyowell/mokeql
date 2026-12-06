//! The schema and capabilities a generated data connector link claims are a
//! subset of what the custom connector itself reports, so the copy in the
//! generator cannot drift from the connector unnoticed.

use serde_json::Value;
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Shape, generate};

fn link_schema() -> Value {
    let supergraph = generate(&Shape::new(2, 1).unwrap(), DEFAULT_CONNECTOR_URL);
    let link = supergraph["subgraphs"][0]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["kind"] == "DataConnectorLink")
        .expect("a supergraph has a data connector link");
    link["definition"]["schema"].clone()
}

/// Every key of `ours` is in `theirs`, recursively; other values are equal.
fn assert_subset(ours: &Value, theirs: &Value, path: &str) {
    match ours {
        Value::Object(fields) => {
            for (key, value) in fields {
                assert!(
                    theirs.get(key).is_some(),
                    "{path}.{key}: the connector has none"
                );
                assert_subset(value, &theirs[key], &format!("{path}.{key}"));
            }
        }
        _ => assert_eq!(ours, theirs, "{path}"),
    }
}

#[test]
fn the_link_schema_is_a_subset_of_the_connectors() {
    let ours = &link_schema()["schema"];
    let theirs = serde_json::to_value(custom_connector::schema::get_schema()).unwrap();

    assert_subset(
        &ours["scalar_types"],
        &theirs["scalar_types"],
        "scalar_types",
    );
    assert_subset(
        &ours["object_types"],
        &theirs["object_types"],
        "object_types",
    );
    let collections = ours["collections"].as_array().unwrap();
    assert!(!collections.is_empty());
    for collection in collections {
        let name = &collection["name"];
        let their_collection = theirs["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|their_collection| their_collection["name"] == *name)
            .unwrap_or_else(|| panic!("the connector has no collection {name}"));
        assert_subset(collection, their_collection, &format!("collections.{name}"));
    }
}

#[test]
fn the_link_capabilities_are_a_subset_of_the_connectors() {
    let ours = &link_schema()["capabilities"]["capabilities"];
    let mut state = custom_connector::state::init_app_state().unwrap();
    state.enable_relationship_support = true;
    let theirs = serde_json::to_value(custom_connector::schema::get_capabilities(&state)).unwrap();
    assert_subset(ours, &theirs["capabilities"], "capabilities");
}
