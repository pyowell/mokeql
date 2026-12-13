//! The plugin request cases from spec 05, independently expressed in Rust.
struct Session {
    role: String,
    variables: std::collections::BTreeMap<String, serde_json::Value>,
}
use http::{HeaderMap, HeaderValue};
use mokeql_cache::{Bypass, Key};
use serde_json::{Value, json};

fn session(role: &str, variables: Value) -> Session {
    Session {
        role: role.to_owned(),
        variables: serde_json::from_value(variables).unwrap(),
    }
}

fn key(session: &Session, arguments: &str, headers: &HeaderMap) -> Result<Key, Bypass> {
    Key::new(
        1,
        0,
        "query_notes",
        &serde_json::from_str(arguments).unwrap(),
        &session.role,
        &session.variables,
        ["Accept-Language"],
        headers,
    )
}

#[test]
fn roles_and_the_entire_typed_session_partition_entries() {
    let mut headers = HeaderMap::new();
    headers.insert("accept-language", HeaderValue::from_static("en"));
    let digest = |role, variables| key(&session(role, variables), "{}", &headers).unwrap();
    for id in 0..1024 {
        let vars = json!({"x-mokeql-user":{"Parsed":id},"x-mokeql-unread":{"Unparsed":"a"}});
        let a = digest("user", vars.clone());
        assert_ne!(a, digest("admin", vars));
        for other in [
            json!({"Parsed":id+1}),
            json!({"Unparsed":id.to_string()}),
            json!({"Parsed":null}),
        ] {
            assert_ne!(
                a,
                digest(
                    "user",
                    json!({"x-mokeql-user":other,"x-mokeql-unread":{"Unparsed":"a"}})
                )
            );
        }
        assert_ne!(a, digest("user", json!({"x-mokeql-user":{"Parsed":id}})));
        assert_eq!(
            a,
            digest(
                "user",
                json!({"x-mokeql-unread":{"Unparsed":"a"},"x-mokeql-user":{"Parsed":id}})
            )
        );
    }
}

#[test]
fn canonical_values_and_forwarded_headers() {
    let session = session("user", json!({}));
    let mut headers = HeaderMap::new();
    assert_eq!(key(&session, "{}", &headers), Err(Bypass::MissingHeader));
    headers.insert("accept-language", HeaderValue::from_static("en"));
    let a = key(&session, r#"{"limit":1,"v":{"a":2,"b":3}}"#, &headers).unwrap();
    assert_eq!(
        a,
        key(
            &session,
            "  {\n \"limit\": 1, \"v\": { \"a\":2, \"b\":3 } }",
            &headers
        )
        .unwrap()
    );
    let args = json!({"v":{"b":3,"a":2},"limit":1});
    let make = |generation, epoch, tool, header, h: &HeaderMap| {
        Key::new(
            generation,
            epoch,
            tool,
            &args,
            &session.role,
            &session.variables,
            [header],
            h,
        )
        .unwrap()
    };
    assert_eq!(a, make(1, 0, "query_notes", "accept-language", &headers));
    assert_ne!(a, make(2, 0, "query_notes", "accept-language", &headers));
    assert_ne!(a, make(1, 1, "query_notes", "accept-language", &headers));
    assert_ne!(a, make(1, 0, "get_notes", "accept-language", &headers));
    assert_ne!(
        a,
        key(&session, r#" { "limit": 2, "v":{"a":2,"b":3} } "#, &headers).unwrap()
    );
    headers.append("accept-language", HeaderValue::from_static("es"));
    assert_ne!(a, make(1, 0, "query_notes", "accept-language", &headers));
    headers.insert("accept-language", HeaderValue::from_static("fr"));
    assert_ne!(a, make(1, 0, "query_notes", "accept-language", &headers));
}
