//! The conversion of one JSON document: which members hold a name the
//! converter rewrites, and the walk that rewrites them.
//!
//! The walk reads the document as plain JSON, not as OpenDD types, so it
//! takes any version of metadata or auth config, and a file that is neither,
//! and keeps everything it does not rewrite as it was (members in their
//! order). A name is recognized by the member that holds it:
//!
//! | Where (member names, innermost last) | What changes |
//! | --- | --- |
//! | `sessionVariable` (a string) | old prefix to new, anywhere |
//! | `forward` (a string or each string of a list) | old prefix to new |
//! | keys of `sessionVariables` (noAuth) | old prefix to new |
//! | keys of `claimsConfig` / `locations` (JWT claim mappings) | old prefix to new |
//! | keys of `additional` (headers a hook, link or webhook adds) | upstream's plugin header to MokeQL's |
//! | `claimsConfig` / `namespace` / `location` (a JSON pointer) | upstream's namespace token to MokeQL's |
//! | `$schema`, `$id`, `$ref` | upstream's JSON Schema URLs to MokeQL's |
//!
//! Nothing inside a `literal` is rewritten: it is data. Every key and string
//! that still holds an old name afterwards is reported as left as is.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::old_names;

/// A converted document and what the conversion did.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversion {
    /// The document with every name the converter recognized rewritten.
    pub document: Value,
    /// Every rewrite, in document order.
    pub changes: Vec<Change>,
    /// Every key or string that still holds an old name, in document order.
    pub left_as_is: Vec<LeftAsIs>,
}

/// One rewritten key or string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Where, as a JSON pointer into the input document. For a renamed key,
    /// the pointer to the member under its old key.
    pub path: String,
    pub old: String,
    pub new: String,
}

/// A key or string that holds an old name the converter did not rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftAsIs {
    /// Where, as a JSON pointer into the input document.
    pub path: String,
    pub text: String,
    pub why: Why,
}

/// Why a name was left as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// It is not in a place the converter rewrites: a literal value, a JWT
    /// claim path (tokens decide it), a header another service reads, free
    /// text.
    NotRewritten,
    /// It is a key the converter would rename, but its object already has a
    /// member with the new name.
    NewNameTaken { new: String },
}

/// Converts one document. Converting the result again changes nothing.
pub fn convert(mut document: Value) -> Conversion {
    let mut walk = Walk::default();
    walk.value(&mut document, Context::default(), &mut String::new());
    Conversion {
        document,
        changes: walk.changes,
        left_as_is: walk.left_as_is,
    }
}

/// The member names that hold a value: its own and its two enclosing
/// objects' (an array's items take the array's). `in_literal` is set inside a
/// `literal`.
#[derive(Clone, Copy, Default)]
struct Context<'a> {
    key: Option<&'a str>,
    parent_key: Option<&'a str>,
    grandparent_key: Option<&'a str>,
    in_literal: bool,
}

impl<'a> Context<'a> {
    /// The context of the member `key` of the object this context holds.
    fn member(self, key: &'a str) -> Self {
        Context {
            key: Some(key),
            parent_key: self.key,
            grandparent_key: self.parent_key,
            in_literal: self.in_literal || key == "literal",
        }
    }

    /// How the keys of the object this context holds are renamed, if at all.
    fn key_rule(self) -> Option<fn(&str) -> Option<String>> {
        if self.in_literal {
            return None;
        }
        match (self.key?, self.parent_key) {
            ("sessionVariables", _) | ("locations", Some("claimsConfig")) => Some(renamed_prefix),
            ("additional", _) => Some(renamed_plugin_header),
            _ => None,
        }
    }

    /// The string this context holds, rewritten, if its place holds a name
    /// the converter rewrites and the name is an old one.
    fn rewritten(self, text: &str) -> Option<String> {
        if self.in_literal {
            return None;
        }
        match self.key? {
            "sessionVariable" | "forward" => renamed_prefix(text),
            "location"
                if self.parent_key == Some("namespace")
                    && self.grandparent_key == Some("claimsConfig") =>
            {
                renamed_namespace(text)
            }
            "$schema" | "$id" | "$ref" => renamed_schema_id(text),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Walk {
    changes: Vec<Change>,
    left_as_is: Vec<LeftAsIs>,
}

impl Walk {
    fn value(&mut self, value: &mut Value, context: Context<'_>, path: &mut String) {
        match value {
            Value::Object(object) => self.object(object, context, path),
            Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    let end = path.len();
                    push_index(path, index);
                    self.value(item, context, path);
                    path.truncate(end);
                }
            }
            Value::String(text) => {
                if let Some(new) = context.rewritten(text) {
                    self.changes.push(Change {
                        path: path.clone(),
                        old: std::mem::replace(text, new.clone()),
                        new,
                    });
                }
                self.check(path, text);
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    fn object(&mut self, object: &mut Map<String, Value>, context: Context<'_>, path: &mut String) {
        let key_rule = context.key_rule();
        let original_keys: HashSet<String> = match key_rule {
            Some(_) => object.keys().cloned().collect(),
            None => HashSet::new(),
        };

        // Rename keys, keeping the members in their order. Each entry is
        // (key in the input, key now).
        let mut keys = Vec::with_capacity(object.len());
        for (old_key, member) in std::mem::take(object) {
            let end = path.len();
            push_key(path, &old_key);
            let new_key = key_rule.and_then(|rule| rule(&old_key));
            let key = match new_key {
                Some(new) if original_keys.contains(&new) || object.contains_key(&new) => {
                    self.left_as_is.push(LeftAsIs {
                        path: path.clone(),
                        text: old_key.clone(),
                        why: Why::NewNameTaken { new },
                    });
                    old_key.clone()
                }
                Some(new) => {
                    self.changes.push(Change {
                        path: path.clone(),
                        old: old_key.clone(),
                        new: new.clone(),
                    });
                    new
                }
                None => {
                    self.check(path, &old_key);
                    old_key.clone()
                }
            };
            path.truncate(end);
            object.insert(key.clone(), member);
            keys.push((old_key, key));
        }

        for (old_key, key) in &keys {
            let end = path.len();
            push_key(path, old_key);
            if let Some(member) = object.get_mut(key) {
                self.value(member, context.member(key), path);
            }
            path.truncate(end);
        }
    }

    /// Reports `text` as left as is if it still holds an old name.
    fn check(&mut self, path: &str, text: &str) {
        if holds_old_name(text) {
            self.left_as_is.push(LeftAsIs {
                path: path.to_owned(),
                text: text.to_owned(),
                why: Why::NotRewritten,
            });
        }
    }
}

/// Whether `text` holds one of upstream's names, in any case.
fn holds_old_name(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    old_names::markers()
        .iter()
        .any(|marker| lower.contains(marker))
}

/// `name` with upstream's prefix (in any case) swapped for MokeQL's; the
/// rest of the name is kept as written.
fn renamed_prefix(name: &str) -> Option<String> {
    let old = mokeql_brand::UPSTREAM_NAME_PREFIX;
    let head = name.get(..old.len())?;
    head.eq_ignore_ascii_case(old)
        .then(|| format!("{}{}", mokeql_brand::NAME_PREFIX, &name[old.len()..]))
}

/// MokeQL's plugin header, if `name` is upstream's (header names compare in
/// any case).
fn renamed_plugin_header(name: &str) -> Option<String> {
    name.eq_ignore_ascii_case(old_names::PLUGIN_AUTH_HEADER)
        .then(|| mokeql_brand::PLUGIN_AUTH_HEADER.to_owned())
}

/// The JSON pointer with each token that is upstream's claims namespace
/// replaced by MokeQL's. Neither namespace holds a `/` or `~`, so tokens
/// compare unescaped.
fn renamed_namespace(pointer: &str) -> Option<String> {
    let old = old_names::JWT_DEFAULT_NAMESPACE;
    if !pointer.split('/').any(|token| token == old) {
        return None;
    }
    let tokens: Vec<&str> = pointer
        .split('/')
        .map(|token| {
            if token == old {
                mokeql_brand::JWT_DEFAULT_NAMESPACE
            } else {
                token
            }
        })
        .collect();
    Some(tokens.join("/"))
}

/// The JSON Schema URL under MokeQL's base, if `url` is under upstream's.
fn renamed_schema_id(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix(old_names::SCHEMA_ID_BASE) {
        return Some(format!("{}{rest}", mokeql_brand::SCHEMA_ID_BASE));
    }
    let rest = url.strip_prefix(old_names::ENVIRONMENT_VALUE_SCHEMA_ID)?;
    (rest.is_empty() || rest.starts_with('#'))
        .then(|| format!("{}{rest}", mokeql_brand::ENVIRONMENT_VALUE_SCHEMA_ID))
}

/// Appends a JSON pointer token for the object key `key` (RFC 6901).
fn push_key(path: &mut String, key: &str) {
    path.push('/');
    for character in key.chars() {
        match character {
            '~' => path.push_str("~0"),
            '/' => path.push_str("~1"),
            other => path.push(other),
        }
    }
}

/// Appends a JSON pointer token for the array index `index`.
fn push_index(path: &mut String, index: usize) {
    path.push('/');
    path.push_str(&index.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    /// Upstream's prefix, from the brand crate, so this file spells no
    /// upstream name.
    fn old(rest: &str) -> String {
        format!("{}{rest}", mokeql_brand::UPSTREAM_NAME_PREFIX)
    }

    fn change(path: &str, old: &str, new: &str) -> Change {
        Change {
            path: path.to_owned(),
            old: old.to_owned(),
            new: new.to_owned(),
        }
    }

    fn left(path: &str, text: &str) -> LeftAsIs {
        LeftAsIs {
            path: path.to_owned(),
            text: text.to_owned(),
            why: Why::NotRewritten,
        }
    }

    #[test]
    fn a_session_variable_anywhere_gets_the_new_prefix_keeping_the_rest() {
        let input = json!({
            "mapping": [{
                "source": { "value": { "sessionVariable": old("User-Id") } },
                "target": { "argument": { "argumentName": "id" } }
            }]
        });

        let conversion = convert(input);

        assert_eq!(
            conversion.document,
            json!({
                "mapping": [{
                    "source": { "value": { "sessionVariable": "x-mokeql-User-Id" } },
                    "target": { "argument": { "argumentName": "id" } }
                }]
            })
        );
        assert_eq!(
            conversion.changes,
            vec![change(
                "/mapping/0/source/value/sessionVariable",
                &old("User-Id"),
                "x-mokeql-User-Id"
            )]
        );
        assert_eq!(conversion.left_as_is, vec![]);
    }

    #[test]
    fn the_prefix_matches_in_any_case_and_only_at_the_start() {
        assert_eq!(
            renamed_prefix(&old("role").to_uppercase()),
            Some("x-mokeql-ROLE".to_owned())
        );
        assert_eq!(renamed_prefix(&format!("my-{}", old("role"))), None);
        assert_eq!(renamed_prefix("x-mokeql-role"), None);
        assert_eq!(renamed_prefix("x-"), None);
        assert_eq!(renamed_prefix("x-ü"), None);
    }

    #[test]
    fn nothing_inside_a_literal_is_rewritten_but_old_names_there_are_reported() {
        let input = json!({ "literal": { "sessionVariable": old("user-id") } });

        let conversion = convert(input.clone());

        assert_eq!(conversion.document, input);
        assert_eq!(conversion.changes, vec![]);
        assert_eq!(
            conversion.left_as_is,
            vec![left("/literal/sessionVariable", &old("user-id"))]
        );
    }

    #[test]
    fn a_renamed_key_whose_new_name_is_taken_stays_and_is_reported() {
        let input = json!({
            "sessionVariables": { (old("user-id")): "1", "x-mokeql-user-id": "2" }
        });

        let conversion = convert(input.clone());

        assert_eq!(conversion.document, input);
        assert_eq!(conversion.changes, vec![]);
        assert_eq!(
            conversion.left_as_is,
            vec![LeftAsIs {
                path: format!("/sessionVariables/{}", old("user-id")),
                text: old("user-id"),
                why: Why::NewNameTaken {
                    new: "x-mokeql-user-id".to_owned()
                },
            }]
        );
    }

    #[test]
    fn two_old_keys_with_one_new_name_rename_only_the_first() {
        // The prefix matches in any case and the rest is kept, so only keys
        // that differ in the case of the prefix get one new name.
        let first = old("user-id");
        let second = format!(
            "{}user-id",
            mokeql_brand::UPSTREAM_NAME_PREFIX.to_uppercase()
        );
        let input = json!({ "sessionVariables": { (first): "1", (second.clone()): "2" } });

        let conversion = convert(input);

        assert_eq!(
            conversion.document,
            json!({ "sessionVariables": { "x-mokeql-user-id": "1", (second.clone()): "2" } })
        );
        assert_eq!(conversion.changes.len(), 1);
        assert_eq!(conversion.left_as_is.len(), 1);
        assert_eq!(conversion.left_as_is[0].text, second);
    }

    #[test]
    fn renamed_keys_keep_their_place() {
        let input = json!({
            "claimsConfig": { "locations": {
                "a": { "literal": "1" },
                (old("default-role")): { "literal": "user" },
                "z": { "literal": "2" }
            } }
        });

        let conversion = convert(input);

        let keys: Vec<&String> = conversion.document["claimsConfig"]["locations"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(keys, ["a", "x-mokeql-default-role", "z"]);
    }

    /// `locations` renames keys only as a JWT claims config's member.
    #[test]
    fn locations_elsewhere_keep_their_keys() {
        let input = json!({ "locations": { (old("default-role")): 1 } });
        let conversion = convert(input.clone());
        assert_eq!(conversion.document, input);
        assert_eq!(conversion.left_as_is.len(), 1);
    }

    #[test]
    fn the_namespace_is_rewritten_only_as_a_whole_pointer_token() {
        let new = format!("/{}", mokeql_brand::JWT_DEFAULT_NAMESPACE);
        let ns = old_names::JWT_DEFAULT_NAMESPACE;
        assert_eq!(renamed_namespace(&format!("/{ns}")), Some(new.clone()));
        assert_eq!(
            renamed_namespace(&format!("/outer/{ns}")),
            Some(format!("/outer{new}"))
        );
        assert_eq!(renamed_namespace(&format!("/{ns}.v2")), None);
        assert_eq!(renamed_namespace(&new), None);
    }

    #[test]
    fn schema_urls_move_to_the_new_base() {
        let base = old_names::SCHEMA_ID_BASE;
        let environment = old_names::ENVIRONMENT_VALUE_SCHEMA_ID;
        assert_eq!(
            renamed_schema_id(&format!("{base}Model#/definitions/x")),
            Some(format!(
                "{}Model#/definitions/x",
                mokeql_brand::SCHEMA_ID_BASE
            ))
        );
        assert_eq!(
            renamed_schema_id(environment),
            Some(mokeql_brand::ENVIRONMENT_VALUE_SCHEMA_ID.to_owned())
        );
        assert_eq!(renamed_schema_id(&format!("{environment}2")), None);
        assert_eq!(renamed_schema_id(mokeql_brand::SCHEMA_ID_BASE), None);
    }

    #[test]
    fn the_plugin_header_is_renamed_as_a_key_of_added_headers() {
        let input = json!({
            "headers": { "additional": { (old_names::PLUGIN_AUTH_HEADER.to_uppercase()): { "value": "secret" } } }
        });

        let conversion = convert(input);

        assert_eq!(
            conversion.document,
            json!({ "headers": { "additional": { "mokeql-plugin-auth": { "value": "secret" } } } })
        );
        assert_eq!(conversion.left_as_is, vec![]);
    }

    #[test]
    fn pointers_escape_tilde_and_slash_in_keys() {
        let input = json!({ "a/b~c": { "sessionVariable": old("x") } });
        let conversion = convert(input);
        assert_eq!(conversion.changes[0].path, "/a~1b~0c/sessionVariable");
    }

    #[test]
    fn converting_twice_changes_nothing_the_second_time() {
        let input = json!({
            "forward": [old("role"), "Authorization"],
            "sessionVariables": { (old("user-id")): "1" },
            "value": { "literal": old("kept") }
        });

        let once = convert(input);
        let twice = convert(once.document.clone());

        assert_eq!(once.changes.len(), 2);
        assert_eq!(twice.document, once.document);
        assert_eq!(twice.changes, vec![]);
        assert_eq!(twice.left_as_is, once.left_as_is);
    }
}
