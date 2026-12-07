//! The upstream files of ticket #15 (the metadata build warns when permissions
//! read a session variable with upstream's prefix) that cannot carry the
//! MokeQL notice: JSON fixtures and the insta snapshots generated from them.
//!
//! - The `tests/passing` metadata fixtures of metadata-resolve whose
//!   permissions read a session variable with upstream's prefix. Their
//!   snapshots print the build's warnings, so the new warning broke them, and
//!   the brand check forbids the snapshots naming the old prefix more often.
//!   The session variables the permissions read are renamed to `x-mokeql-*`
//!   (what the metadata converter does); header names those fixtures forward
//!   to connectors are not session variables and keep upstream's text.
//! - Their `resolved.snap` snapshots, which print the renamed variables.
//!   Several are also in #14's list (`role_names.rs`), for the role variable.

/// Why these files differ from upstream without a notice.
pub(super) const REASON: &str = "Session variables read by permissions renamed to x-mokeql-* \
                                 (#15), which the new metadata build warning asks for: a JSON \
                                 fixture or generated test output, which cannot hold a comment.";

/// The files, sorted.
pub(super) const FILES: &[&str] = &[
    "crates/metadata-resolve/tests/passing/boolean_expression_type/partial_supergraph/metadata.json",
    "crates/metadata-resolve/tests/passing/boolean_expression_type/partial_supergraph/resolved.snap",
    "crates/metadata-resolve/tests/passing/command_permissions/role_based/input_type_permissions/metadata.json",
    "crates/metadata-resolve/tests/passing/command_permissions/role_based/input_type_permissions/resolved.snap",
    "crates/metadata-resolve/tests/passing/command_permissions/role_based/nullable_predicate_args_can_be_preset/metadata.json",
    "crates/metadata-resolve/tests/passing/command_permissions/role_based/nullable_predicate_args_can_be_preset/resolved.snap",
    "crates/metadata-resolve/tests/passing/command_permissions/role_based/predicate_args_can_be_preset/metadata.json",
    "crates/metadata-resolve/tests/passing/command_permissions/role_based/predicate_args_can_be_preset/resolved.snap",
    "crates/metadata-resolve/tests/passing/command_permissions/rules_based/basic_allow/metadata.json",
    "crates/metadata-resolve/tests/passing/command_permissions/rules_based/basic_allow/resolved.snap",
    "crates/metadata-resolve/tests/passing/missing_subgraph_when_ignoring_unknown_subgraphs/metadata.json",
    "crates/metadata-resolve/tests/passing/missing_subgraph_when_ignoring_unknown_subgraphs/resolved.snap",
    "crates/metadata-resolve/tests/passing/model_permissions/nullable_predicate_args_can_be_preset/metadata.json",
    "crates/metadata-resolve/tests/passing/model_permissions/nullable_predicate_args_can_be_preset/resolved.snap",
    "crates/metadata-resolve/tests/passing/model_permissions/predicate_args_can_be_preset/metadata.json",
    "crates/metadata-resolve/tests/passing/model_permissions/predicate_args_can_be_preset/resolved.snap",
    "crates/metadata-resolve/tests/passing/type_permissions/v2/rules_based/metadata.json",
    "crates/metadata-resolve/tests/passing/type_permissions/v2/rules_based/resolved.snap",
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
