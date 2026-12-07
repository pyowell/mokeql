//! The metadata build warns when permissions read a session variable with
//! upstream's prefix, which clients no longer send (#15; spec 08, "Phase A").
//!
//! Each test resolves a `tests/passing` fixture twice: as it is, where every
//! session variable is `x-mokeql-*`, and with upstream's prefix put back on
//! the session variables its permissions read.

use std::path::PathBuf;

use metadata_resolve::Warning;
use metadata_resolve::configuration::{Configuration, UnstableFeatures};
use mokeql_brand::{NAME_PREFIX, UPSTREAM_NAME_PREFIX};
use open_dds::traits::OpenDd;

/// The new name is spelled out, so a change to `NAME_PREFIX` that clients
/// would notice fails these tests. The old one is built from the brand crate,
/// which is the one place that spells upstream's prefix.
const NEW_USER_ID: &str = "x-mokeql-user-id";

fn old_user_id() -> String {
    format!("{UPSTREAM_NAME_PREFIX}user-id")
}

fn fixture(case: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/passing")
        .join(case)
        .join("metadata.json");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()))
}

/// The fixture with upstream's prefix on every session variable a permission
/// reads.
fn with_old_prefix(text: &str) -> String {
    let new = format!("\"sessionVariable\": \"{NAME_PREFIX}");
    assert!(
        text.contains(&new),
        "the fixture reads no x-mokeql-* variable"
    );
    text.replace(
        &new,
        &format!("\"sessionVariable\": \"{UPSTREAM_NAME_PREFIX}"),
    )
}

/// As the golden tests of `tests/passing` resolve.
fn configuration() -> Configuration {
    Configuration {
        unstable_features: UnstableFeatures {
            enable_aggregation_predicates: true,
        },
    }
}

/// The text of each old-prefix warning resolving `text` yields, in order.
fn old_session_variable_warnings(case: &str, text: &str) -> Vec<String> {
    let json = serde_json::from_str(text).unwrap();
    let metadata = open_dds::Metadata::deserialize(json, jsonpath::JSONPath::new())
        .unwrap_or_else(|error| panic!("{case}: could not deserialize: {error}"));
    let (_, warnings) = metadata_resolve::resolve(metadata, &configuration())
        .unwrap_or_else(|error| panic!("{case}: could not resolve: {error}"));
    warnings
        .iter()
        .filter(|warning| matches!(warning, Warning::OldSessionVariable(_)))
        .map(ToString::to_string)
        .collect()
}

const PREDICATE_CASE: &str = "boolean_expression_type/partial_supergraph";

#[test]
fn a_predicate_on_the_old_user_id_warns_once_naming_model_role_and_variable() {
    let text = fixture(PREDICATE_CASE);
    assert!(text.contains(NEW_USER_ID));
    let old = text.replace(NEW_USER_ID, &old_user_id());

    let warnings = old_session_variable_warnings(PREDICATE_CASE, &old);

    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    let warning = &warnings[0];
    assert!(warning.contains("model Articles "), "{warning}");
    assert!(warning.contains("for role user1 "), "{warning}");
    assert!(
        warning.contains(&format!("\"{}\"", old_user_id())),
        "{warning}"
    );
    assert!(warning.contains(&format!("\"{NEW_USER_ID}\"")), "{warning}");
}

#[test]
fn metadata_with_only_x_mokeql_variables_warns_nothing() {
    let text = fixture(PREDICATE_CASE);
    assert!(!text.contains(&old_user_id()));
    assert_eq!(
        old_session_variable_warnings(PREDICATE_CASE, &text),
        Vec::<String>::new()
    );
}

/// The upstream brand appears in the warning only inside the quoted variable,
/// as spec 08's output check allows.
#[test]
fn the_warning_names_the_upstream_brand_only_in_the_quoted_variable() {
    let old = fixture(PREDICATE_CASE).replace(NEW_USER_ID, &old_user_id());
    let warnings = old_session_variable_warnings(PREDICATE_CASE, &old);
    // The brand, as the old prefix spells it: `x-<brand>-`.
    let brand = UPSTREAM_NAME_PREFIX
        .strip_prefix("x-")
        .and_then(|rest| rest.strip_suffix('-'))
        .unwrap();

    let warning = warnings[0].to_lowercase();
    let quoted = format!("\"{}\"", old_user_id());
    assert_eq!(warning.matches(&quoted).count(), 1, "{warning}");
    let rest = warning.replace(&quoted, "");
    assert!(!rest.contains(brand), "{warning}");
}

/// Every kind of permission that can read a session variable, role-based and
/// rules-based: (fixture, what each warning must contain, in order).
const EVERY_KIND: &[(&str, &[&[&str]])] = &[
    // A model's select filter.
    (
        PREDICATE_CASE,
        &[&["model Articles ", "for role user1 ", "user-id\""]],
    ),
    (
        "missing_subgraph_when_ignoring_unknown_subgraphs",
        &[&["model Articles ", "for role user1 ", "user-id\""]],
    ),
    // A boolean expression preset on a model argument.
    (
        "model_permissions/predicate_args_can_be_preset",
        &[&["model Albums ", "for role user ", "album-id\""]],
    ),
    (
        "model_permissions/nullable_predicate_args_can_be_preset",
        &[&["model Albums ", "for role user ", "album-id\""]],
    ),
    // A boolean expression preset on a command argument.
    (
        "command_permissions/role_based/predicate_args_can_be_preset",
        &[&["command GetAlbums ", "for role user ", "album-id\""]],
    ),
    (
        "command_permissions/role_based/nullable_predicate_args_can_be_preset",
        &[&["command GetAlbums ", "for role user ", "album-id\""]],
    ),
    // A type's input field preset, and a command argument preset.
    (
        "command_permissions/role_based/input_type_permissions",
        &[
            &["type InsertAlbumObject ", "for role admin ", "artist-id\""],
            &["command InsertAlbum ", "for role admin ", "artist-id\""],
        ],
    ),
    // Conditions of authorization rules on a type and a command; the
    // command's two rules read the same variable and warn once.
    (
        "type_permissions/v2/rules_based",
        &[&["type Album ", "in an authorization rule ", "role\""]],
    ),
    (
        "command_permissions/rules_based/basic_allow",
        &[
            &["type Album ", "in an authorization rule ", "role\""],
            &["command getAlbums ", "in an authorization rule ", "role\""],
        ],
    ),
];

#[test]
fn every_kind_of_permission_warns_with_the_old_prefix_and_not_without() {
    for (case, expected) in EVERY_KIND {
        let text = fixture(case);
        assert_eq!(
            old_session_variable_warnings(case, &text),
            Vec::<String>::new(),
            "{case}"
        );

        let warnings = old_session_variable_warnings(case, &with_old_prefix(&text));

        assert_eq!(warnings.len(), expected.len(), "{case}: {warnings:#?}");
        for (warning, parts) in warnings.iter().zip(expected.iter()) {
            for part in *parts {
                assert!(warning.contains(part), "{case}: {part:?} not in {warning}");
            }
        }
    }
}
