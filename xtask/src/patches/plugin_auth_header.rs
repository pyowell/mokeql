//! The upstream files of ticket #21 (the plugin example's shared-secret
//! header renamed to `mokeql-plugin-auth`) that cannot carry the MokeQL
//! notice: the metadata JSON Schema, generated with the example in it, a
//! golden file that holds no comment line.

/// Why these files differ from upstream without a notice.
pub(super) const REASON: &str = "The plugin example's auth header renamed to mokeql-plugin-auth \
                                 (#21): a generated test output, which cannot hold a comment.";

/// The files, sorted.
pub(super) const FILES: &[&str] = &["crates/open-dds/metadata.jsonschema"];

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
