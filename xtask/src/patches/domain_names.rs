//! The upstream files of ticket #17 (the default JWT claims namespace and the
//! JSON Schema `$id` base moved to MokeQL's domain) that cannot carry the
//! MokeQL notice: JSON Schemas generated from the renamed `$id` base, golden
//! files that hold no comment line.
//!
//! The auth config JSON Schema changes too (its `$id`s, and the claims
//! location of its example), and stays listed under #14's group
//! (`role_names.rs`): listing it here as well would spell its path, in a phase
//! B crate, in a file `cargo xtask brand-check` would then have to allow.

/// Why these files differ from upstream without a notice.
pub(super) const REASON: &str = "JSON Schema $id URLs moved to MokeQL's domain (#17): a \
                                 generated test output, which cannot hold a comment.";

/// The files, sorted.
pub(super) const FILES: &[&str] = &[
    "crates/open-dds/metadata.jsonschema",
    "crates/query-usage-analytics/query_usage_analytics.jsonschema",
];

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::FILES;

    #[test]
    fn files_are_sorted_unique_and_present() {
        assert!(FILES.windows(2).all(|pair| pair[0] < pair[1]));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for file in FILES {
            assert!(root.join(file).is_file(), "{file}");
        }
    }
}
