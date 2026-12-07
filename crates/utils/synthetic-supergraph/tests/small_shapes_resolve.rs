//! Metadata resolution accepts shapes off the presets too, with either
//! permission shape: one model (no relationships), odd model counts (an actor
//! model with no movie model after it) and role counts that are not 1, 10 or
//! 20.

use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Permissions, Shape, to_bytes};

#[test]
fn small_and_odd_shapes_resolve() {
    for permissions in Permissions::ALL {
        for (models, roles) in [(1, 1), (1, 3), (2, 2), (3, 5), (7, 4), (12, 1)] {
            let shape = Shape::new(models, roles)
                .unwrap()
                .with_permissions(permissions);
            let json = String::from_utf8(to_bytes(&shape, DEFAULT_CONNECTOR_URL)).unwrap();
            let metadata = open_dds::Metadata::from_json_str(&json)
                .unwrap_or_else(|error| panic!("{shape:?} does not parse: {error}"));
            let (resolved, _warnings) = metadata_resolve::resolve(
                metadata,
                &metadata_resolve::configuration::Configuration::default(),
            )
            .unwrap_or_else(|error| panic!("{shape:?} does not resolve: {error}"));
            assert_eq!(resolved.models.len(), models, "{shape:?}");
        }
    }
}
