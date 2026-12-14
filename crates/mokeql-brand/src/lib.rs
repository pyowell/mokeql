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
//!
//! Names under MokeQL's domain (the default JWT claims namespace and the JSON
//! Schema `$id` URLs, #17) are built from one `domain!` literal (#33).
//!
//! One name is not `x-mokeql-*`: `PLUGIN_AUTH_HEADER`, a header the plugin
//! examples choose rather than one the engine reads or sends (#46).

/// The product name, as users see it.
pub const PRODUCT_NAME: &str = "MokeQL";

/// The session variable, and request header, that selects the role a request
/// runs as.
pub const ROLE_SESSION_VARIABLE: &str = "x-mokeql-role";

/// Reserved webhook response field, never a request header or session variable.
pub const PRINCIPAL_FIELD: &str = "x-mokeql-principal";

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

/// Outcome of a policy-covered result-cache lookup.
pub const CACHE_HEADER: &str = "x-mokeql-cache";

/// The response header of an overload `503` (admission control, ADR 0020
/// section 7), naming why the request was shed: `queue_full`, `wait_timeout`
/// (and `connection_bound` with the connection limit). The name is
/// provisional: ADR 0020's open question 4 leaves it to Paul, and a rename is
/// this one line. Lower case, as `http::HeaderName::from_static` requires.
pub const OVERLOAD_REASON_HEADER: &str = "x-mokeql-overload-reason";

/// The prefix of every name above (of the auth mode header once lowered, as
/// HTTP compares header names), and of the session variables clients send.
pub const NAME_PREFIX: &str = "x-mokeql-";

/// Upstream's spelling of [`NAME_PREFIX`]. The engine accepts no name with it;
/// the metadata build warns when permissions read a session variable with it
/// (#15), and the metadata converter rewrites it to [`NAME_PREFIX`].
pub const UPSTREAM_NAME_PREFIX: &str = "x-hasura-";

/// MokeQL's domain, as a literal so `concat!` can build the constants below.
macro_rules! domain {
    () => {
        "mokeql.com"
    };
}

/// The key of the JWT claim object holding the role claims in the example
/// JWT auth config (`claimsConfig.namespace.location`), and in the tests'
/// tokens. A token that keeps its claims elsewhere needs that location set.
pub const JWT_DEFAULT_NAMESPACE: &str = concat!("claims.jwt.", domain!());

/// The base of the `$id` of every OpenDD metadata JSON Schema definition; the
/// definition's name follows it.
pub const SCHEMA_ID_BASE: &str = concat!("https://", domain!(), "/jsonschemas/metadata/");

/// The `$id` of the OpenDD metadata JSON Schema definition named `name`:
/// `SCHEMA_ID_BASE` followed by the name.
pub fn schema_id(name: &str) -> String {
    format!("{SCHEMA_ID_BASE}{name}")
}

/// The `$id` of the `EnvironmentValue` JSON Schema definition, which sits
/// beside the metadata definitions rather than under `SCHEMA_ID_BASE`.
pub const ENVIRONMENT_VALUE_SCHEMA_ID: &str =
    concat!("https://", domain!(), "/jsonschemas/EnvironmentValue");

/// The header the plugin examples use to authenticate the engine's requests
/// to a plugin: a lifecycle plugin hook's config adds it with a shared
/// secret. Not `x-mokeql-*`: spec 08 names it so, and it is a convention of
/// the examples, not a header the engine reads or sends of its own accord
/// (it sends whatever header a hook's config names). The metadata
/// converter writes it in place of upstream's (#46), and open-dds's
/// lifecycle plugin hook example, which the metadata JSON Schema carries,
/// uses it (#21). Lower case, as header names in metadata are written.
pub const PLUGIN_AUTH_HEADER: &str = "mokeql-plugin-auth";

#[cfg(test)]
mod tests {
    use super::*;

    /// Session variable names are compared lower case (`SessionVariableName`
    /// lowercases what it parses), and every name is `x-mokeql-*`.
    #[test]
    fn names_are_lower_case_and_x_mokeql() {
        for name in [
            ROLE_SESSION_VARIABLE,
            PRINCIPAL_FIELD,
            JWT_DEFAULT_ROLE_CLAIM,
            JWT_ALLOWED_ROLES_CLAIM,
            CONNECTOR_NAME_HEADER,
            CACHE_HEADER,
            OVERLOAD_REASON_HEADER,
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

    /// The plugin example's header is spelled as spec 08 gives it, lower
    /// case, as `http::HeaderName::from_static` requires.
    #[test]
    fn the_plugin_auth_header_is_mokeql_plugin_auth() {
        assert_eq!(PLUGIN_AUTH_HEADER, "mokeql-plugin-auth");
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

    /// The domain names are built on the domain: the claims namespace is one
    /// JSON pointer token (no `/` or `~` to escape), and the schema base
    /// ends in `/` so a definition's name follows it.
    #[test]
    fn domain_names_are_built_on_the_domain() {
        const DOMAIN: &str = domain!();
        assert_eq!(DOMAIN, DOMAIN.to_lowercase());
        assert!(!DOMAIN.contains(['/', '~', ' ']), "{DOMAIN}");

        assert_eq!(JWT_DEFAULT_NAMESPACE, format!("claims.jwt.{DOMAIN}"));
        assert_eq!(
            SCHEMA_ID_BASE,
            format!("https://{DOMAIN}/jsonschemas/metadata/")
        );
        assert_eq!(
            ENVIRONMENT_VALUE_SCHEMA_ID,
            format!("https://{DOMAIN}/jsonschemas/EnvironmentValue")
        );
        assert_eq!(
            schema_id("Model"),
            format!("https://{DOMAIN}/jsonschemas/metadata/Model")
        );
    }
}
