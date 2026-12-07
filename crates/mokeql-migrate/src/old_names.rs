//! Upstream's spellings of the names the converter rewrites.
//!
//! Apart from the brand allowlist and `mokeql_brand::UPSTREAM_NAME_PREFIX`,
//! this file is the one place MokeQL code spells upstream's names on purpose:
//! the converter has to recognize them to rewrite them. It has its own line in
//! `brand-allowlist.toml` (ADR 0011, #46). The new names come from
//! `mokeql-brand`.

/// Upstream's default JWT claims namespace, the key of the claims object in a
/// token; MokeQL's is `mokeql_brand::JWT_DEFAULT_NAMESPACE`.
pub const JWT_DEFAULT_NAMESPACE: &str = "claims.jwt.hasura.io";

/// The start of every JSON Schema `$id` upstream publishes for metadata;
/// `SCHEMA_ID_BASE` and `ENVIRONMENT_VALUE_SCHEMA_ID` replace the two below.
pub const SCHEMA_ID_ROOT: &str = "https://hasura.io/jsonschemas/";

/// Upstream's `$id` base of the OpenDD metadata definitions.
pub const SCHEMA_ID_BASE: &str = "https://hasura.io/jsonschemas/metadata/";

/// Upstream's `$id` of the `EnvironmentValue` definition.
pub const ENVIRONMENT_VALUE_SCHEMA_ID: &str = "https://hasura.io/jsonschemas/EnvironmentValue";

/// The header upstream's plugin examples authenticate with.
pub const PLUGIN_AUTH_HEADER: &str = "hasura-m-auth";

/// Text that marks an old name wherever it appears, lower case: a string
/// holding one of these after conversion is reported as left as is.
pub fn markers() -> [&'static str; 4] {
    [
        mokeql_brand::UPSTREAM_NAME_PREFIX,
        JWT_DEFAULT_NAMESPACE,
        SCHEMA_ID_ROOT,
        PLUGIN_AUTH_HEADER,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_are_lower_case() {
        for marker in markers() {
            assert_eq!(marker, marker.to_lowercase());
        }
    }

    /// The two `$id`s the converter maps one to one sit under the root that
    /// marks any other.
    #[test]
    fn schema_ids_start_with_the_root() {
        assert!(SCHEMA_ID_BASE.starts_with(SCHEMA_ID_ROOT));
        assert!(ENVIRONMENT_VALUE_SCHEMA_ID.starts_with(SCHEMA_ID_ROOT));
    }
}
