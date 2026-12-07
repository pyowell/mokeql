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

/// The product name, as users see it.
pub const PRODUCT_NAME: &str = "MokeQL";

/// The session variable, and request header, that selects the role a request
/// runs as.
pub const ROLE_SESSION_VARIABLE: &str = "x-mokeql-role";

/// The JWT claim naming the role used when a request selects none.
pub const JWT_DEFAULT_ROLE_CLAIM: &str = "x-mokeql-default-role";

/// The JWT claim listing the roles a request may select.
pub const JWT_ALLOWED_ROLES_CLAIM: &str = "x-mokeql-allowed-roles";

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
        ] {
            assert!(name.starts_with("x-mokeql-"), "{name}");
            assert_eq!(name, name.to_lowercase(), "{name}");
        }
    }
}
