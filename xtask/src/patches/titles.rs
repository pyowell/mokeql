//! The upstream files of ticket #18 (user-visible titles and descriptions name
//! MokeQL) that cannot carry the MokeQL notice: outputs generated from the
//! renamed text, which hold no comment line.
//!
//! - The JSON:API golden tests' insta snapshots of the OpenAPI document, whose
//!   title is now "MokeQL JSON:API (alpha)".
//!
//! The OpenDD metadata and auth config JSON Schemas change too, but are
//! already in #14's list (`role_names.rs`), and the metadata schema in #17's:
//! `MOKEQL_PATCHES.md` holds one row per file (ADR 0012).

/// Why these files differ from upstream without a notice.
pub(super) const REASON: &str = "Titles and descriptions name MokeQL (#18): generated test \
                                 output, which cannot hold a comment.";

/// The files, sorted.
pub(super) const FILES: &[&str] = &[
    "crates/jsonapi/tests/openapi/generated_openapi_for_role_admin.snap",
    "crates/jsonapi/tests/openapi/generated_openapi_for_role_user_1.snap",
    "crates/jsonapi/tests/openapi/generated_openapi_for_role_user_2.snap",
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
