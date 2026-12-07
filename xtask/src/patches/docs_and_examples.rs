//! The upstream files of ticket #22 (docs and examples use `x-mokeql-*`
//! session variables) that cannot carry the MokeQL notice: example metadata
//! and auth configs in JSON, which hold no comment line.
//!
//! - `static/metadata.json`, the metadata `just run` and the compose `engine`
//!   service serve: a model permission reads the user id session variable,
//!   which under upstream's prefix made the metadata build warn (#15).
//! - `static/auth/*.json`, the example auth configs whose `noAuth` mode sets
//!   that session variable.
//! - `crates/open-dds/examples/reference.json`, the reference metadata of the
//!   open-dds round-trip tests, whose permissions read two session variables.
//!
//! Only session variable names change. Dev hosts and the plugin example
//! header in `static/metadata.json` are left to phase B and #21.

/// Why these files differ from upstream without a notice.
pub(super) const REASON: &str = "Example session variables renamed to x-mokeql-* (#22): example \
                                 metadata or auth config in JSON, which cannot hold a comment.";

/// The files, sorted.
pub(super) const FILES: &[&str] = &[
    "crates/open-dds/examples/reference.json",
    "static/auth/auth_config.json",
    "static/auth/auth_config_v4.json",
    "static/auth/noauth_config_v3.json",
    "static/metadata.json",
];
