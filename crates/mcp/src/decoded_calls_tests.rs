//! The decoded-call cache (`decoded_calls.rs`, #142): a hit gives the call
//! the uncached decode gives; keys are exact (role, tool, argument bytes), so
//! two roles never share an entry, and the test of that catches a narrowed
//! key; errors and commands are never cached; `tools/call` reads its call
//! from the cache; and the weight reads no decoded call.

use std::sync::Arc;

use http::{HeaderMap, HeaderValue};
use open_dds::permissions::Role;
use serde_json::{Value as Json, json};

use super::{Built, build, chinook, compose, relationships, repo};
use crate::decode::{Decoded, DecodedCall};
use crate::decoded_calls::{
    BYTES_PER_FIELD, BYTES_PER_KEY_BYTE, DecodedCalls, FIXED_BYTES, KEY_PREFIX_BYTES, weakened,
    weight,
};
use crate::tools::CompiledTool;

/// The reference call's arguments (the MCP twin of `albums_artist_50`).
const REFERENCE: &[u8] = br#"{"fields":["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}}"#;

/// `role`'s tool `name`, its index in the role's tools, and the role's cache.
fn tool<'b>(
    built: &'b Built,
    role: &str,
    name: &str,
) -> (usize, &'b CompiledTool, &'b DecodedCalls) {
    let catalog = built.catalog.role(&Role::new(role));
    let (index, _, tool) = catalog
        .tools
        .get_full(name)
        .unwrap_or_else(|| panic!("role {role} has no tool {name}"));
    (index, tool, &catalog.calls)
}

/// The MCP headers of a `tools/call` of `query_albums`.
fn headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", "query_albums"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers
}

/// The one query of a per-model tool's call.
fn one(decoded: &Decoded) -> &DecodedCall {
    match decoded {
        Decoded::Call(call) => call,
        other => panic!("not a one-query call: {other:?}"),
    }
}

/// The same call, compared by what planning and writing read.
fn assert_same_call(cached: &Decoded, uncached: &Decoded) {
    let (cached, uncached) = (one(cached), one(uncached));
    assert_eq!(cached.request, uncached.request);
    assert_eq!(
        format!("{:?}", cached.shape),
        format!("{:?}", uncached.shape)
    );
    assert_eq!(
        format!("{:?}", cached.process_response_as),
        format!("{:?}", uncached.process_response_as)
    );
}

#[test]
fn a_repeated_call_is_a_hit_that_equals_the_uncached_decode() {
    let built = build(&chinook());
    let (index, tool, calls) = tool(&built, "admin", "query_albums");
    let first = calls
        .decode(index, tool, REFERENCE)
        .expect("the call decodes");
    let second = calls
        .decode(index, tool, REFERENCE)
        .expect("the call decodes");
    assert!(Arc::ptr_eq(&first, &second), "the second call is a hit");
    assert_same_call(&second, &tool.decode(REFERENCE).expect("the call decodes"));
    assert_eq!(calls.entry_count(), 1);

    // Other bytes, even for the same call written differently, are another entry.
    let spaced = br#"{"fields": ["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}}"#;
    let third = calls.decode(index, tool, spaced).expect("the call decodes");
    assert!(!Arc::ptr_eq(&first, &third));
    assert_same_call(&third, &first);
    let limit_10 = br#"{"limit":10}"#;
    let fourth = calls
        .decode(index, tool, limit_10)
        .expect("the call decodes");
    assert_same_call(&fourth, &tool.decode(limit_10).expect("the call decodes"));
    assert_ne!(one(&fourth).request, one(&first).request);
    assert_eq!(calls.entry_count(), 3);
}

/// Calls two query tools that admin and `user_1` share, in each role, twice
/// each; gives every call that read another role's or tool's entry, or that
/// missed its own.
fn shared_entries(built: &Built) -> Vec<String> {
    let admin = built.catalog.role(&Role::new("admin"));
    let user = built.catalog.role(&Role::new("user_1"));
    let shared: Vec<&str> = admin
        .tools
        .iter()
        .filter(|(name, tool)| {
            name.starts_with("query_")
                && tool.decode(b"{}").is_ok()
                && user
                    .tools
                    .get(&***name)
                    .is_some_and(|tool| tool.decode(b"{}").is_ok())
        })
        .map(|(name, _)| &**name)
        .collect();
    assert!(shared.len() >= 2, "admin and user_1 share query tools");
    let arguments = b"{}";
    let mut seen: Vec<Arc<Decoded>> = Vec::new();
    let mut leaks = Vec::new();
    for name in &shared[..2] {
        for role in ["admin", "user_1"] {
            let (index, tool, calls) = tool(built, role, name);
            let call = calls
                .decode(index, tool, arguments)
                .expect("the call decodes");
            if seen.iter().any(|other| Arc::ptr_eq(other, &call)) {
                leaks.push(format!("{role}'s {name} read another entry"));
            }
            let again = calls
                .decode(index, tool, arguments)
                .expect("the call decodes");
            if !Arc::ptr_eq(&call, &again) {
                leaks.push(format!("{role}'s {name} missed its own entry"));
            }
            seen.push(call);
        }
    }
    leaks
}

#[test]
fn two_tools_or_two_roles_never_share_an_entry() {
    let built = build(&relationships());
    assert_eq!(shared_entries(&built), Vec::<String>::new());
    // One cache for the catalog: every role's entries in it.
    assert_eq!(
        built.catalog.role(&Role::new("admin")).calls.entry_count(),
        4
    );
}

/// ADR 0015, "The test can catch a leak": with a part of the key left out,
/// the test above fails.
#[test]
fn the_key_sharing_test_catches_a_narrowed_key() {
    for part in [weakened::Drop::Role, weakened::Drop::Tool] {
        let built = build(&relationships());
        let leaks = weakened::with(part, || shared_entries(&built));
        assert!(
            !leaks.is_empty(),
            "a key with no {part:?} part goes unnoticed"
        );
    }
}

#[test]
fn null_arguments_are_empty_arguments() {
    let built = build(&chinook());
    let read = |arguments: &str| {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}}}},"name":"query_albums"{arguments}}}}}"#
        );
        let headers = headers();
        let read = built
            .catalog
            .read_tools_call(&Role::new("admin"), &headers, body.as_bytes());
        read.call().expect("a decoded call")
    };
    let empty = read(r#","arguments":{}"#);
    assert_same_call(&read(r#","arguments":null"#), &empty);
    assert_same_call(&read(""), &empty);
}

#[test]
fn the_key_is_the_arguments_bytes_wherever_they_sit_in_the_body() {
    // The one pass keys the cache on the arguments' bytes as written, found
    // in the request text: in the middle of `params`, last in `params` before
    // another member of the body, last in `params` last in the body, with any
    // whitespace around them.
    let built = build(&chinook());
    let headers = headers();
    let role = Role::new("admin");
    let (index, tool, calls) = tool(&built, "admin", "query_albums");
    let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;
    let envelope = r#""jsonrpc":"2.0","id":1,"method":"tools/call""#;
    let arguments = [
        r#"{"limit":1}"#,
        "{ \"limit\" : 2 ,\n \"fields\" : [ \"Title\" ] }",
        r#"{"fields":["AlbumId"],"limit":3}"#,
        r#"{"limit":4,"fields":["Title","AlbumId"]}"#,
    ];
    let bodies = [
        format!(
            r#"{{{envelope},"params":{{"name":"query_albums","arguments":{},{meta}}}}}"#,
            arguments[0]
        ),
        format!(
            "{{{envelope},\"params\":{{{meta},\"name\":\"query_albums\",\"arguments\" :\n {} \n,\n\"x\":[1]}}}}",
            arguments[1]
        ),
        format!(
            "{{\"params\":{{{meta},\"name\":\"query_albums\",\"arguments\":{} \t}} ,\r\n{envelope}}}",
            arguments[2]
        ),
        format!(
            "{{{envelope},\"params\":{{{meta},\"name\":\"query_albums\",\"arguments\":  {}\n}}\n}}\n",
            arguments[3]
        ),
    ];
    for (arguments, body) in arguments.iter().zip(&bodies) {
        let read = built
            .catalog
            .read_tools_call(&role, &headers, body.as_bytes());
        let call = read.call().expect("a decoded call");
        let keyed = calls
            .decode(index, tool, arguments.as_bytes())
            .expect("the call decodes");
        assert!(Arc::ptr_eq(&call, &keyed), "{body}");
    }
    // A key written with an escape is read through the generic path, uncached.
    let body = format!(
        r#"{{{envelope},"params":{{{meta},"name":"query_albums","arguments":{{"limit":5}}}}}}"#
    );
    let read = built
        .catalog
        .read_tools_call(&role, &headers, body.as_bytes());
    assert_same_call(
        &read.call().expect("a decoded call"),
        &tool.decode(br#"{"limit":5}"#).expect("the call decodes"),
    );
}

#[test]
fn a_refused_call_is_never_cached() {
    let built = build(&chinook());
    let (index, tool, calls) = tool(&built, "admin", "query_albums");
    for arguments in [
        &br#"{"limit":100000}"#[..],
        br#"{"fields":["NoSuchField"]}"#,
        br#"{"fields":"#,
        b"\xff",
    ] {
        let cached = calls.decode(index, tool, arguments).expect_err("refused");
        assert_eq!(cached, tool.decode(arguments).expect_err("refused"));
        assert_eq!(calls.decode(index, tool, arguments).err(), Some(cached));
    }
    assert_eq!(calls.entry_count(), 0);
}

#[test]
fn a_command_tool_is_never_cached() {
    let tests = repo().join("crates/engine/tests/execute");
    let built = build(&compose(&[
        tests.join("common_metadata/custom_connector_v02_schema.json"),
        tests.join("common_metadata/command_metadata.json"),
        tests.join("commands/functions/metadata.json"),
    ]));
    let catalog = built.catalog.role(&Role::new("admin"));
    let (index, _, tool) = catalog
        .tools
        .iter()
        .enumerate()
        .find_map(|(index, (name, tool))| {
            (matches!(tool, CompiledTool::Command(_)) && tool.decode(b"{}").is_ok())
                .then_some((index, name, tool))
        })
        .expect("a function tool that takes no argument");
    let first = catalog
        .calls
        .decode(index, tool, b"{}")
        .expect("the call decodes");
    let second = catalog
        .calls
        .decode(index, tool, b"{}")
        .expect("the call decodes");
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(catalog.calls.entry_count(), 0);
}

#[test]
fn a_tools_call_reads_its_call_from_the_cache() {
    let built = build(&chinook());
    let headers = headers();
    let body = |id: u32| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "query_albums",
                "arguments": serde_json::from_slice::<Json>(REFERENCE).expect("JSON"),
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        })
        .to_string()
    };
    let role = Role::new("admin");
    let call = |body: &str| {
        let read = built
            .catalog
            .read_tools_call(&role, &headers, body.as_bytes());
        assert!(read.decoded());
        read.call().expect("a decoded call")
    };
    let (first, second) = (call(&body(1)), call(&body(2)));
    // Another id, the same arguments: a hit.
    assert!(Arc::ptr_eq(&first, &second));
    let (index, tool, calls) = tool(&built, "admin", "query_albums");
    assert!(Arc::ptr_eq(
        &first,
        &calls
            .decode(index, tool, REFERENCE)
            .expect("the call decodes")
    ));
    assert_same_call(&first, &tool.decode(REFERENCE).expect("the call decodes"));
}

#[test]
fn the_weight_reads_the_key_length_and_the_tool_s_fields() {
    let built = build(&chinook());
    let (_, albums, _) = tool(&built, "admin", "query_albums");
    let (_, tracks, _) = tool(&built, "admin", "query_tracks");
    assert!(weight(100, albums) > weight(10, albums));
    // Tracks has more fields and more includes than Albums.
    assert!(weight(10, tracks) > weight(10, albums));
    let CompiledTool::Query(model) = albums else {
        panic!("query_albums is a query tool");
    };
    let fields = model.tables.fields.0.len()
        + model
            .includes
            .0
            .values()
            .map(|include| include.tables.fields.0.len())
            .sum::<usize>();
    assert_eq!(
        weight(KEY_PREFIX_BYTES + REFERENCE.len(), albums),
        FIXED_BYTES
            + BYTES_PER_KEY_BYTE * u32::try_from(KEY_PREFIX_BYTES + REFERENCE.len()).unwrap()
            + BYTES_PER_FIELD * u32::try_from(fields).unwrap()
    );
}
