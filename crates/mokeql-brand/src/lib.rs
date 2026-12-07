//! MokeQL's user-facing names, in one place.
//!
//! Every header, session variable and JWT claim MokeQL reads or sends is
//! `x-mokeql-*` (`docs/adr/0003-x-mokeql-headers-only.md`); the engine accepts
//! no other spelling. Upstream files use these constants, so a rename is one
//! line here and a phase A rename touches each upstream site once
//! (`docs/adr/0004-rebrand-in-two-phases-keeping-apache-attribution.md`,
//! `docs/spec/08-rebranding.md`, "Phase A").
//!
//! A constant joins this crate with the ticket that renames its site (the
//! first, #14, also brought `PRODUCT_NAME`, which later renames of titles and
//! descriptions use). Where a site can only take a string literal (a serde
//! `rename`), the literal stays at the site and a test there asserts it equals
//! the constant.
//!
//! One constant is not a MokeQL name: `UPSTREAM_NAME_PREFIX`, upstream's
//! spelling of the prefix, kept here so that MokeQL can recognize it (#15) and
//! the rest of the code never spells it.

/// The product name, as users see it.
pub const PRODUCT_NAME: &str = "MokeQL";

/// The session variable, and request header, that selects the role a request
/// runs as.
pub const ROLE_SESSION_VARIABLE: &str = "x-mokeql-role";

/// The JWT claim naming the role used when a request selects none.
pub const JWT_DEFAULT_ROLE_CLAIM: &str = "x-mokeql-default-role";

/// The JWT claim listing the roles a request may select.
pub const JWT_ALLOWED_ROLES_CLAIM: &str = "x-mokeql-allowed-roles";

/// The request header that picks one of the auth config's alternative modes
/// by its identifier: the engine binary's default for `--auth-mode-header`.
/// HTTP header names are case-insensitive; this is the spelling `--help`
/// shows.
pub const AUTH_MODE_HEADER: &str = "X-MokeQL-Auth-Mode";

/// The header the engine adds to every request it sends a data connector,
/// naming the connector as `<subgraph>:<name>`. Lower case, as
/// `http::HeaderName::from_static` requires.
pub const CONNECTOR_NAME_HEADER: &str = "x-mokeql-connector-name";

/// The prefix of every name above (of the auth mode header once lowered, as
/// HTTP compares header names), and of the session variables clients send.
pub const NAME_PREFIX: &str = "x-mokeql-";

/// Upstream's spelling of [`NAME_PREFIX`]. The engine accepts no name with it;
/// the metadata build warns when permissions read a session variable with it
/// (#15), and the metadata converter rewrites it to [`NAME_PREFIX`].
pub const UPSTREAM_NAME_PREFIX: &str = "x-hasura-";

#[cfg(test)]
mod tests {
    use super::*;

    /// Session variable names are compared lower case (`SessionVariableName`
    /// lowercases what it parses), and every name is `x-mokeql-*`.
    #[test]
    fn names_are_lower_case_and_x_mokeql() {
        for name in [
            ROLE_SESSION_VARIABLE,
            JWT_DEFAULT_ROLE_CLAIM,
            JWT_ALLOWED_ROLES_CLAIM,
            CONNECTOR_NAME_HEADER,
        ] {
            assert!(name.starts_with("x-mokeql-"), "{name}");
            assert!(name.starts_with(NAME_PREFIX), "{name}");
            assert_eq!(name, name.to_lowercase(), "{name}");
        }
    }

    /// The auth mode header is shown in mixed case, and is `x-mokeql-*` once
    /// lowered, as HTTP compares header names.
    #[test]
    fn the_auth_mode_header_is_x_mokeql_in_any_case() {
        assert!(
            AUTH_MODE_HEADER.to_lowercase().starts_with("x-mokeql-"),
            "{AUTH_MODE_HEADER}"
        );
    }

    /// Both prefixes are lower case and end in a dash, so swapping one for
    /// the other keeps the rest of a name.
    #[test]
    fn prefixes_are_lower_case_and_end_in_a_dash() {
        for prefix in [NAME_PREFIX, UPSTREAM_NAME_PREFIX] {
            assert!(
                prefix.starts_with("x-") && prefix.ends_with('-'),
                "{prefix}"
            );
            assert_eq!(prefix, prefix.to_lowercase(), "{prefix}");
        }
        assert_ne!(NAME_PREFIX, UPSTREAM_NAME_PREFIX);
    }
}
