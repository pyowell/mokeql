// MokeQL modified this upstream file: gates experimental entitlement providers pending the per-user cache
//! internal feature flags exposed with `UNSTABLE_FEATURES` environment variable

/// Set of features in development that we want to switch on in development
/// If we want to start offering user control of these, they should move out of here and into the
/// flags in Metadata, nothing here should be depended on.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    clap::ValueEnum,
    serde::Deserialize,
    serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum UnstableFeature {
    EnableAggregationPredicates,
    #[value(hide = true)]
    EntitlementSources,
}

pub fn resolve_unstable_features(
    unstable_features: &[UnstableFeature],
) -> metadata_resolve::configuration::UnstableFeatures {
    let mut features = metadata_resolve::configuration::UnstableFeatures::default();

    for unstable_feature in unstable_features {
        match unstable_feature {
            // The engine checks this when publishing its auth configuration.
            UnstableFeature::EntitlementSources => (),
            UnstableFeature::EnableAggregationPredicates => {
                features.enable_aggregation_predicates = true;
            }
        }
    }
    features
}
