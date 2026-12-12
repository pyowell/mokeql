//! The request path of ADR 0016 ("The request path, in order", steps 2 and 4 to 8),
//! at the crate's external seam: a `Catalog` built from fixture metadata, then
//! `mcp::handle` with a resolved session, headers and body bytes, and the response
//! compared byte for byte or field by field. Every status and JSON-RPC error code
//! the crate answers is here; `405` and the body limit belong to the engine's route
//! (`crates/engine/tests/mcp_route.rs`).
//!
//! The metadata is the JSON:API golden tests' (`crates/jsonapi/tests/static`),
//! whose roles are `admin`, `user_1` and `user_2`.

use std::path::Path;
use std::sync::OnceLock;

use axum::response::Response;
use bytes::Bytes;
use hasura_authn_core::Session;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use http_body_util::BodyExt;
use mcp::{Catalog, EngineContext, McpSettings, OriginPolicy};
use open_dds::permissions::Role;
use serde_json::{Value, json};

const VERSION: &str = "2026-07-28";
/// The legacy-era version a dual-era `/mcp` also serves (#106).
const LEGACY_VERSION: &str = "2025-11-25";

/// What the errors that name the supported versions list: both eras (#106).
fn supported() -> Value {
    json!([VERSION, LEGACY_VERSION])
}

struct Fixture {
    metadata: metadata_resolve::Metadata,
    http_context: engine_types::HttpContext,
    catalog: Catalog,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let metadata = metadata();
        let (catalog, warnings) = Catalog::new(&metadata, &McpSettings::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        Fixture {
            metadata,
            http_context: engine_types::HttpContext {
                client: reqwest::Client::new(),
                ndc_response_size_limit: None,
                ndc_flights: None,
            },
            catalog,
        }
    })
}

fn metadata() -> metadata_resolve::Metadata {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../jsonapi/tests/static/metadata.json");
    let text = std::fs::read_to_string(&path).expect("read the fixture metadata");
    let metadata = open_dds::Metadata::from_json_str(&text).expect("the metadata parses");
    let (resolved, _warnings) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    resolved
}

fn session(role: &str) -> Session {
    Session {
        role: Role::new(role),
        variables: serde_json::from_value(json!({})).expect("no session variables"),
    }
}

/// The headers a 2026-07-28 client sends for `method`.
fn headers(method: &str) -> Vec<(&'static str, String)> {
    vec![
        ("mcp-protocol-version", VERSION.to_owned()),
        ("mcp-method", method.to_owned()),
    ]
}

/// `_meta` as a 2026-07-28 client sends it.
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
    })
}

/// A well-formed request for `method` with id 1.
fn request(method: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": { "_meta": meta() } })
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "the body is not JSON ({error}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    /// Asserts a JSON-RPC error with `code` under `status`, and returns its `id`.
    fn assert_error(&self, status: StatusCode, code: i64) -> Value {
        let body = self.json();
        assert_eq!(self.status, status, "{body}");
        assert_eq!(body["jsonrpc"], "2.0", "{body}");
        assert_eq!(body["error"]["code"], code, "{body}");
        assert!(body["error"]["message"].is_string(), "{body}");
        assert!(body.get("result").is_none(), "{body}");
        self.assert_json_headers();
        body["id"].clone()
    }

    fn assert_json_headers(&self) {
        assert_eq!(self.headers["content-type"], "application/json");
        assert_eq!(
            self.headers["content-length"],
            self.body.len().to_string().as_str()
        );
    }
}

async fn send(
    catalog: &Catalog,
    role: &str,
    headers: &[(&str, String)],
    body: impl Into<Bytes>,
) -> Reply {
    let fixture = fixture();
    let mut header_map = HeaderMap::new();
    for (name, value) in headers {
        header_map.insert(
            HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
            HeaderValue::from_str(value).expect("a header value"),
        );
    }
    let engine = EngineContext {
        metadata: &fixture.metadata,
        http_context: &fixture.http_context,
        expose_internal_errors: engine_types::ExposeInternalErrors::Expose,
    };
    let response = mcp::handle(catalog, engine, &session(role), &header_map, body.into()).await;
    collect(response).await
}

async fn collect(response: Response) -> Reply {
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.expect("the body").to_bytes(),
    }
}

async fn post(headers: &[(&str, String)], body: impl Into<Bytes>) -> Reply {
    send(&fixture().catalog, "admin", headers, body).await
}

async fn post_json(method: &str, body: &Value) -> Reply {
    post(&headers(method), body.to_string()).await
}

/// What every prebuilt result carries.
fn assert_cacheable_result(result: &Value, ttl_ms: u64) {
    assert_eq!(result["resultType"], "complete", "{result}");
    assert_eq!(result["ttlMs"], ttl_ms, "{result}");
    assert_eq!(result["cacheScope"], "private", "{result}");
    let server_info = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(server_info["name"], "MokeQL", "{result}");
    assert!(server_info["version"].is_string(), "{result}");
    assert!(result.get("nextCursor").is_none(), "one page: {result}");
}

// 200: server/discover and the lists, from prebuilt bytes.

#[tokio::test]
async fn discover_is_the_prebuilt_result_around_the_request_id() {
    let reply = post_json("server/discover", &request("server/discover")).await;
    assert_eq!(reply.status, StatusCode::OK);
    reply.assert_json_headers();
    assert!(reply.headers.contains_key("etag"));
    assert!(!reply.headers.contains_key("mcp-session-id"));
    let body = reply.json();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
    let result = &body["result"];
    assert_cacheable_result(result, 60_000);
    assert_eq!(result["supportedVersions"], json!([VERSION]));
    assert_eq!(
        result["capabilities"],
        json!({ "tools": { "listChanged": false }, "resources": { "listChanged": false } }),
        "no prompts, no subscribe"
    );
    assert!(result.get("instructions").is_none());
}

#[tokio::test]
async fn the_request_id_is_copied_verbatim() {
    for id in [r#""req-1""#, r#""a\"bé""#, "7", "-3", "1.50", "1e3"] {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list","params":{{"_meta":{}}}}}"#,
            meta()
        );
        let reply = post(&headers("tools/list"), body).await;
        assert_eq!(reply.status, StatusCode::OK, "id {id}");
        let prefix = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"resultType":"complete""#);
        assert!(
            reply.body.starts_with(prefix.as_bytes()),
            "id {id}: {}",
            String::from_utf8_lossy(&reply.body)
        );
        assert!(reply.body.ends_with(b"}}"));
    }
}

#[tokio::test]
async fn the_lists_are_complete_and_private() {
    // `admin` has per-model tools (#96) and context resources (#101).
    for (method, items, empty) in [
        ("tools/list", "tools", false),
        ("resources/list", "resources", false),
        ("resources/templates/list", "resourceTemplates", false),
    ] {
        let reply = post_json(method, &request(method)).await;
        assert_eq!(reply.status, StatusCode::OK, "{method}");
        reply.assert_json_headers();
        assert!(reply.headers.contains_key("etag"), "{method}");
        let result = &reply.json()["result"];
        assert_cacheable_result(result, 60_000);
        let list = result[items].as_array().expect("a list");
        assert_eq!(list.is_empty(), empty, "{method}: {result}");
    }
}

#[tokio::test]
async fn every_role_of_the_metadata_gets_its_catalog() {
    // The prebuilt bytes are per role: each role of the metadata lists the
    // tools of what it sees, and no two of these roles see the same.
    let mut lists = Vec::new();
    for role in ["admin", "user_1", "user_2"] {
        let reply = send(
            &fixture().catalog,
            role,
            &headers("tools/list"),
            request("tools/list").to_string(),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{role}");
        let tools = reply.json()["result"]["tools"].clone();
        assert!(!tools.as_array().expect("a list").is_empty(), "{role}");
        lists.push(tools);
    }
    assert!(lists[0] != lists[1] && lists[1] != lists[2] && lists[0] != lists[2]);
}

#[tokio::test]
async fn an_unknown_role_gets_the_empty_catalog() {
    let reply = send(
        &fixture().catalog,
        "nobody",
        &headers("server/discover"),
        request("server/discover").to_string(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let result = &reply.json()["result"];
    assert_cacheable_result(result, 60_000);
    assert_eq!(result["capabilities"], json!({ "tools": {} }));

    let reply = send(
        &fixture().catalog,
        "nobody",
        &headers("tools/list"),
        request("tools/list").to_string(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["result"]["tools"], json!([]));
}

#[tokio::test]
async fn the_settings_set_ttl_ms() {
    let settings = McpSettings {
        ttl_ms: 5,
        ..McpSettings::default()
    };
    let (catalog, _) = Catalog::new(&fixture().metadata, &settings);
    for method in [
        "server/discover",
        "tools/list",
        "resources/list",
        "resources/templates/list",
    ] {
        let reply = send(
            &catalog,
            "admin",
            &headers(method),
            request(method).to_string(),
        )
        .await;
        assert_cacheable_result(&reply.json()["result"], 5);
    }
}

#[test]
fn the_default_settings_are_the_spec_values() {
    let settings = McpSettings::default();
    assert_eq!(settings.tool_mode, mcp::ToolMode::Auto);
    assert_eq!(settings.compact_threshold, 25);
    assert_eq!(settings.default_limit, 50);
    assert_eq!(settings.max_limit, 1_000);
    assert_eq!(settings.ttl_ms, 60_000);
    assert_eq!(settings.max_description_chars, 400);
}

// 202: notifications.

#[tokio::test]
async fn a_notification_is_accepted_with_no_body() {
    for method in ["notifications/cancelled", "notifications/whatever"] {
        let body = json!({ "jsonrpc": "2.0", "method": method, "params": { "requestId": 1 } });
        let reply = post_json(method, &body).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{method}");
        assert!(reply.body.is_empty(), "{method}");
    }
}

// 400 with -32020: a required header missing, or not matching the body.

#[tokio::test]
async fn a_missing_protocol_version_header_is_a_header_mismatch() {
    let reply = post(
        &[("mcp-method", "tools/list".to_owned())],
        request("tools/list").to_string(),
    )
    .await;
    assert_eq!(
        reply.assert_error(StatusCode::BAD_REQUEST, -32020),
        Value::Null
    );
}

#[tokio::test]
async fn a_missing_method_header_is_a_header_mismatch() {
    let reply = post(
        &[("mcp-protocol-version", VERSION.to_owned())],
        request("tools/list").to_string(),
    )
    .await;
    reply.assert_error(StatusCode::BAD_REQUEST, -32020);
    assert_eq!(
        reply.json()["error"]["data"],
        json!({ "supported": supported() })
    );
}

#[tokio::test]
async fn a_method_header_that_differs_from_the_body_is_a_header_mismatch() {
    let reply = post_json("tools/list", &request("resources/list")).await;
    assert_eq!(reply.assert_error(StatusCode::BAD_REQUEST, -32020), 1);
}

#[tokio::test]
async fn a_meta_version_that_differs_from_the_header_is_a_header_mismatch() {
    let mut body = request("tools/list");
    body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
    let reply = post_json("tools/list", &body).await;
    assert_eq!(reply.assert_error(StatusCode::BAD_REQUEST, -32020), 1);
}

#[tokio::test]
async fn mcp_name_must_match_the_tool_or_resource() {
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "_meta": meta(), "name": "query_albums", "arguments": {} }
    });
    // Missing.
    post_json("tools/call", &call)
        .await
        .assert_error(StatusCode::BAD_REQUEST, -32020);
    // Different.
    let mut different = headers("tools/call");
    different.push(("mcp-name", "query_artists".to_owned()));
    post(&different, call.to_string())
        .await
        .assert_error(StatusCode::BAD_REQUEST, -32020);
    // Not base64.
    let mut broken = headers("tools/call");
    broken.push(("mcp-name", "=?base64?!!!?=".to_owned()));
    post(&broken, call.to_string())
        .await
        .assert_error(StatusCode::BAD_REQUEST, -32020);

    let read = json!({
        "jsonrpc": "2.0", "id": 1, "method": "resources/read",
        "params": { "_meta": meta(), "uri": "mokeql://schema" }
    });
    let mut different = headers("resources/read");
    different.push(("mcp-name", "mokeql://model/albums".to_owned()));
    post(&different, read.to_string())
        .await
        .assert_error(StatusCode::BAD_REQUEST, -32020);
}

// 400 with -32022: a version this server does not serve.

#[tokio::test]
async fn an_unsupported_version_names_the_supported_ones() {
    let mut body = request("server/discover");
    body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-06-18");
    let reply = post(
        &[
            ("mcp-protocol-version", "2025-06-18".to_owned()),
            ("mcp-method", "server/discover".to_owned()),
        ],
        body.to_string(),
    )
    .await;
    reply.assert_error(StatusCode::BAD_REQUEST, -32022);
    assert_eq!(
        reply.json()["error"]["data"],
        json!({ "supported": supported(), "requested": "2025-06-18" })
    );
}

// 400 with -32700 and -32600: the body is not one JSON-RPC request.

#[tokio::test]
async fn a_body_that_is_not_json_is_a_parse_error() {
    for body in [
        "{",
        "",
        "not json",
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list""#,
    ] {
        let reply = post(&headers("tools/list"), body.to_owned()).await;
        assert_eq!(
            reply.assert_error(StatusCode::BAD_REQUEST, -32700),
            Value::Null,
            "{body:?}"
        );
    }
}

#[tokio::test]
async fn a_batch_is_an_invalid_request() {
    let body = json!([request("tools/list"), request("tools/list")]);
    let reply = post(&headers("tools/list"), format!("  {body}")).await;
    assert_eq!(
        reply.assert_error(StatusCode::BAD_REQUEST, -32600),
        Value::Null
    );
}

#[tokio::test]
async fn a_malformed_envelope_is_an_invalid_request() {
    let meta = meta();
    let cases = [
        // A null id.
        json!({ "jsonrpc": "2.0", "id": null, "method": "tools/list", "params": { "_meta": meta } }),
        // An id that is neither a string nor a number.
        json!({ "jsonrpc": "2.0", "id": {}, "method": "tools/list", "params": { "_meta": meta } }),
        json!({ "jsonrpc": "2.0", "id": true, "method": "tools/list", "params": { "_meta": meta } }),
        // No jsonrpc, or the wrong one.
        json!({ "id": 1, "method": "tools/list", "params": { "_meta": meta } }),
        json!({ "jsonrpc": "1.0", "id": 1, "method": "tools/list", "params": { "_meta": meta } }),
        // No method, or not a string.
        json!({ "jsonrpc": "2.0", "id": 1, "params": { "_meta": meta } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": 5, "params": { "_meta": meta } }),
        // A response, which a client must not send.
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
        // Not an object.
        json!("tools/list"),
    ];
    for body in cases {
        let reply = post_json("tools/list", &body).await;
        reply.assert_error(StatusCode::BAD_REQUEST, -32600);
    }
}

// 400 with -32602: the per-request _meta is missing.

#[tokio::test]
async fn missing_meta_is_invalid_params() {
    let cases = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": [] }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/clientCapabilities": {}
        } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": VERSION
        } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": VERSION,
            "io.modelcontextprotocol/clientCapabilities": "none"
        } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": 2026,
            "io.modelcontextprotocol/clientCapabilities": {}
        } } }),
    ];
    for body in cases {
        let reply = post_json("tools/list", &body).await;
        assert_eq!(
            reply.assert_error(StatusCode::BAD_REQUEST, -32602),
            1,
            "{body}"
        );
    }
}

// 400 with -32602 and the request's id: `params` of the wrong shape. They are
// read in the same pass as the envelope, yet answered only after its checks.

#[tokio::test]
async fn params_of_the_wrong_shape_are_invalid_params() {
    let meta = meta().to_string();
    let cases = [
        r#""params""#.to_owned(),
        "5".to_owned(),
        format!(r#"{{ "_meta": {meta}, "name": 5 }}"#),
        format!(r#"{{ "_meta": {meta}, "uri": null }}"#),
        format!(r#"{{ "_meta": {meta}, "name": ["query_albums"] }}"#),
        r#"{ "_meta": "2026-07-28" }"#.to_owned(),
        r#"{ "_meta": [] }"#.to_owned(),
        format!(r#"{{ "_meta": {meta}, "_meta": {meta} }}"#),
        format!(r#"{{ "_meta": {meta}, "cursor": null, "cursor": null }}"#),
        format!(r#"{{ "_meta": {meta}, "name": "a", "name": "a" }}"#),
        format!(
            r#"{{ "_meta": {{ "io.modelcontextprotocol/protocolVersion": "{VERSION}",
                 "io.modelcontextprotocol/protocolVersion": "{VERSION}",
                 "io.modelcontextprotocol/clientCapabilities": {{}} }} }}"#
        ),
        format!(
            r#"{{ "_meta": {{ "io.modelcontextprotocol/protocolVersion": "{VERSION}",
                 "io.modelcontextprotocol/clientCapabilities": {{}},
                 "io.modelcontextprotocol/clientCapabilities": {{}} }} }}"#
        ),
        format!(
            r#"{{ "_meta": {{ "io.modelcontextprotocol/protocolVersion": null,
                 "io.modelcontextprotocol/clientCapabilities": {{}} }} }}"#
        ),
    ];
    for params in cases {
        let body =
            format!(r#"{{"jsonrpc":"2.0","id":"x","method":"tools/list","params":{params}}}"#);
        let reply = post(&headers("tools/list"), body.clone()).await;
        assert_eq!(
            reply.assert_error(StatusCode::BAD_REQUEST, -32602),
            "x",
            "{body}"
        );
    }
}

#[tokio::test]
async fn params_are_checked_after_the_envelope() {
    // A notification is accepted whatever its params hold.
    let body =
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"name":5,"name":6}}"#;
    let reply = post(&headers("notifications/cancelled"), body).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{body}");
    // A method that differs from the header is told before the params.
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"resources/list","params":[]}"#;
    let reply = post(&headers("tools/list"), body).await;
    assert_eq!(reply.assert_error(StatusCode::BAD_REQUEST, -32020), 1);
}

#[tokio::test]
async fn members_of_params_the_checks_do_not_read_are_skipped() {
    // `null` is no cursor and no capabilities object; members nobody reads may
    // hold anything, nested and repeated.
    let meta = meta().to_string();
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"_meta":{meta},"cursor":null,
            "other":[{{"a":[1,2,{{"b":null}}]}},"s\"é",true,-1.5e3],"other":{{}},"arguments":{{"x":1}}}}}}"#
    );
    let reply = post(&headers("tools/list"), body.clone()).await;
    assert_eq!(reply.status, StatusCode::OK, "{body}");
    assert_eq!(reply.json()["id"], 1, "{body}");
    assert!(reply.json()["result"]["tools"].is_array(), "{body}");

    let body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"_meta":{{
            "io.modelcontextprotocol/protocolVersion":"{VERSION}",
            "io.modelcontextprotocol/clientCapabilities":null}}}}}}"#
    );
    let reply = post(&headers("tools/list"), body.clone()).await;
    assert_eq!(
        reply.assert_error(StatusCode::BAD_REQUEST, -32602),
        1,
        "{body}"
    );
}

// 200 with -32602: dispatch refuses the params.

#[tokio::test]
async fn a_cursor_is_invalid_params() {
    for method in ["tools/list", "resources/list", "resources/templates/list"] {
        let mut body = request(method);
        body["params"]["cursor"] = json!("next");
        let reply = post_json(method, &body).await;
        assert_eq!(reply.assert_error(StatusCode::OK, -32602), 1, "{method}");
    }
}

#[tokio::test]
async fn an_unknown_tool_is_invalid_params_and_resources_read_only_known_uris() {
    let mut call_headers = headers("tools/call");
    call_headers.push(("mcp-name", "query_albums".to_owned()));
    let call = json!({
        "jsonrpc": "2.0", "id": "c", "method": "tools/call",
        "params": { "_meta": meta(), "name": "query_albums", "arguments": { "limit": 5 } }
    });
    let reply = post(&call_headers, call.to_string()).await;
    assert_eq!(reply.assert_error(StatusCode::OK, -32602), "c");

    // A name that cannot travel bare arrives base64-encoded, and is decoded.
    let mut encoded_headers = headers("tools/call");
    encoded_headers.push(("mcp-name", "=?base64?IHF1ZXJ5X+KCrA==?=".to_owned()));
    let call = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "_meta": meta(), "name": " query_€" }
    });
    let reply = post(&encoded_headers, call.to_string()).await;
    reply.assert_error(StatusCode::OK, -32602);

    // The schema resource of the role reads (#101); a URI it has no resource for does not.
    let mut read_headers = headers("resources/read");
    read_headers.push(("mcp-name", "mokeql://schema".to_owned()));
    let read = json!({
        "jsonrpc": "2.0", "id": 3, "method": "resources/read",
        "params": { "_meta": meta(), "uri": "mokeql://schema" }
    });
    let reply = post(&read_headers, read.to_string()).await;
    assert_eq!(reply.status, StatusCode::OK);
    reply.assert_json_headers();
    assert!(reply.headers.contains_key("etag"));
    assert_eq!(
        reply.json()["result"]["contents"][0]["uri"],
        "mokeql://schema"
    );

    let mut read_headers = headers("resources/read");
    read_headers.push(("mcp-name", "mokeql://model/NoSuchModel".to_owned()));
    let read = json!({
        "jsonrpc": "2.0", "id": 3, "method": "resources/read",
        "params": { "_meta": meta(), "uri": "mokeql://model/NoSuchModel" }
    });
    let reply = post(&read_headers, read.to_string()).await;
    assert_eq!(reply.assert_error(StatusCode::OK, -32602), 3);
}

// 200 with `isError`: a listed tool's call refused after the protocol checks.

impl Reply {
    /// Asserts a `CallToolResult` with `isError: true` and one text block under
    /// `200`, and returns the text.
    fn assert_tool_error(&self, id: &Value) -> String {
        let body = self.json();
        assert_eq!(self.status, StatusCode::OK, "{body}");
        assert_eq!(body["jsonrpc"], "2.0", "{body}");
        assert_eq!(&body["id"], id, "{body}");
        assert!(body.get("error").is_none(), "{body}");
        let result = &body["result"];
        assert_eq!(result["resultType"], "complete", "{result}");
        assert_eq!(result["isError"], true, "{result}");
        assert!(result.get("structuredContent").is_none(), "{result}");
        let content = result["content"].as_array().expect("content");
        assert_eq!(content.len(), 1, "{result}");
        assert_eq!(content[0]["type"], "text", "{result}");
        self.assert_json_headers();
        content[0]["text"]
            .as_str()
            .expect("a text block")
            .to_owned()
    }
}

/// A `tools/call` of `tool` with `arguments` (left out when `None`).
async fn call_tool(role: &str, tool: &str, arguments: Option<Value>) -> Reply {
    let mut call_headers = headers("tools/call");
    call_headers.push(("mcp-name", tool.to_owned()));
    let mut params = json!({ "_meta": meta(), "name": tool });
    if let Some(arguments) = arguments {
        params["arguments"] = arguments;
    }
    let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params });
    send(&fixture().catalog, role, &call_headers, call.to_string()).await
}

#[tokio::test]
async fn a_call_whose_plan_fails_on_permissions_is_an_error_result() {
    // The planner reads the role from the session's variables, which these
    // sessions do not carry: every model is refused, as for a role without
    // select permission. The arguments themselves are fine.
    let reply = call_tool(
        "admin",
        "query_album",
        Some(json!({ "fields": ["AlbumId", "Title"], "limit": 5 })),
    )
    .await;
    let text = reply.assert_tool_error(&json!(7));
    assert!(text.contains("no permission"), "{text}");

    // `user_1` sees `Album` too; its call is refused the same way.
    let reply = call_tool(
        "user_1",
        "get_album_by_album_id",
        Some(json!({ "album_id": 1 })),
    )
    .await;
    let text = reply.assert_tool_error(&json!(7));
    assert!(text.contains("no permission"), "{text}");
}

#[tokio::test]
async fn a_call_with_refused_arguments_is_an_error_result() {
    // Over the maximum limit: the guardrail's message names the maximum.
    let reply = call_tool("admin", "query_album", Some(json!({ "limit": 1_000_000 }))).await;
    let text = reply.assert_tool_error(&json!(7));
    assert!(text.contains("over the maximum of 1000"), "{text}");

    // An unknown argument: the message names the allowed ones.
    let reply = call_tool("admin", "query_album", Some(json!({ "bogus": 1 }))).await;
    let text = reply.assert_tool_error(&json!(7));
    assert!(text.contains("unknown argument `bogus`"), "{text}");
    assert!(text.contains(r#""limit""#), "{text}");

    // No arguments at all are an empty object: the key is then missing.
    let reply = call_tool("admin", "get_album_by_album_id", None).await;
    let text = reply.assert_tool_error(&json!(7));
    assert!(text.contains("`album_id` is required"), "{text}");
}

#[tokio::test]
async fn a_tool_call_is_checked_like_any_request() {
    // The one pass over a call's body takes the generic path's errors: a
    // missing `_meta`, a body method other than the header's, a missing
    // `jsonrpc`, broken JSON.
    let mut call_headers = headers("tools/call");
    call_headers.push(("mcp-name", "query_album".to_owned()));
    let arguments = json!({ "limit": 5 });
    for (body, status, code) in [
        (
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": "query_album", "arguments": arguments } })
            .to_string(),
            StatusCode::BAD_REQUEST,
            -32602,
        ),
        (
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list",
                    "params": { "_meta": meta(), "name": "query_album", "arguments": arguments } })
            .to_string(),
            StatusCode::BAD_REQUEST,
            -32020,
        ),
        (
            json!({ "id": 1, "method": "tools/call",
                    "params": { "_meta": meta(), "name": "query_album", "arguments": arguments } })
            .to_string(),
            StatusCode::BAD_REQUEST,
            -32600,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"query_album","arguments":{"limit":5}"#
                .to_owned(),
            StatusCode::BAD_REQUEST,
            -32700,
        ),
    ] {
        post(&call_headers, body).await.assert_error(status, code);
    }

    // A notification of a call is accepted with no body.
    let notification = json!({ "jsonrpc": "2.0", "method": "tools/call",
        "params": { "_meta": meta(), "name": "query_album", "arguments": arguments } });
    let reply = post(&call_headers, notification.to_string()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    assert!(reply.body.is_empty());

    // Members in any order, `arguments` first, and unknown members, are read.
    let call = format!(
        r#"{{"params":{{"arguments":{{"limit":5}},"extra":[1],"name":"query_album","_meta":{}}},"method":"tools/call","id":"x","jsonrpc":"2.0"}}"#,
        meta()
    );
    let text = post(&call_headers, call)
        .await
        .assert_tool_error(&json!("x"));
    assert!(text.contains("no permission"), "{text}");
}

// 404 with -32601: methods this server does not have.

#[tokio::test]
async fn an_unknown_method_is_not_found_with_the_supported_versions() {
    // `initialize` is not here: it is always legacy-era, and answered (#106).
    for method in [
        "ping",
        "subscriptions/listen",
        "prompts/list",
        "completion/complete",
        "no/such/method",
    ] {
        let reply = post_json(method, &request(method)).await;
        assert_eq!(
            reply.assert_error(StatusCode::NOT_FOUND, -32601),
            1,
            "{method}"
        );
        assert_eq!(
            reply.json()["error"]["data"],
            json!({ "supported": supported() }),
            "{method}"
        );
    }
}

// The auth layers' errors.

#[tokio::test]
async fn middleware_errors_keep_their_status() {
    let reply = collect(mcp::middleware_error_response(
        engine_types::MiddlewareError {
            status: StatusCode::UNAUTHORIZED,
            message: "JWT expired".to_owned(),
            is_internal: false,
        },
    ))
    .await;
    assert_eq!(
        reply.assert_error(StatusCode::UNAUTHORIZED, -32600),
        Value::Null
    );
    assert_eq!(reply.json()["error"]["message"], "JWT expired");

    let reply = collect(mcp::middleware_error_response(
        engine_types::MiddlewareError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "webhook unreachable at 10.0.0.1".to_owned(),
            is_internal: true,
        },
    ))
    .await;
    reply.assert_error(StatusCode::INTERNAL_SERVER_ERROR, -32603);
    assert_eq!(reply.json()["error"]["message"], "Internal error");
}

// 403: Origin.

fn origin(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::ORIGIN,
        HeaderValue::from_str(value).expect("an origin"),
    );
    headers
}

#[tokio::test]
async fn origin_is_checked() {
    let loopback_only = OriginPolicy::new(&[]);
    assert!(mcp::check_origin(&loopback_only, &HeaderMap::new()).is_ok());
    for allowed in [
        "http://localhost:3000",
        "http://127.0.0.1",
        "http://[::1]:8080",
    ] {
        assert!(
            mcp::check_origin(&loopback_only, &origin(allowed)).is_ok(),
            "{allowed}"
        );
    }
    for refused in ["https://example.com", "null", "http://localhost.evil.com"] {
        let response = mcp::check_origin(&loopback_only, &origin(refused))
            .expect_err("a non-loopback origin is refused");
        collect(response)
            .await
            .assert_error(StatusCode::FORBIDDEN, -32600);
    }

    let listed = OriginPolicy::new(&[
        "https://app.example.com".to_owned(),
        " https://*.tools.example.com ".to_owned(),
    ]);
    assert!(mcp::check_origin(&listed, &HeaderMap::new()).is_ok());
    assert!(mcp::check_origin(&listed, &origin("https://app.example.com")).is_ok());
    assert!(mcp::check_origin(&listed, &origin("https://ide.tools.example.com")).is_ok());
    for refused in ["https://evil.example.com", "http://localhost:3000"] {
        let response = mcp::check_origin(&listed, &origin(refused))
            .expect_err("an unlisted origin is refused when a list is given");
        collect(response)
            .await
            .assert_error(StatusCode::FORBIDDEN, -32600);
    }
}

// Dual-era (#106): 2026-07-28 replies are byte for byte as they were, and a
// 2025-11-25 client is answered statelessly from the same catalog.

/// The bytes of a reply's result: after `"result":`, without the reply's `}`.
fn result_text(reply: &Reply) -> &str {
    const KEY: &str = r#","result":"#;
    let text = std::str::from_utf8(&reply.body).expect("a UTF-8 body");
    let start = text.find(KEY).expect("a result") + KEY.len();
    &text[start..text.len() - 1]
}

/// What a 2026-07-28 result has after its own members, as it always had.
fn modern_suffix(ttl_ms: u64) -> String {
    format!(
        r#","ttlMs":{ttl_ms},"cacheScope":"private","_meta":{{"io.modelcontextprotocol/serverInfo":{{"name":"MokeQL","version":"{}"}}}}}}"#,
        env!("CARGO_PKG_VERSION")
    )
}

/// The headers a 2025-11-25 client sends after `initialize`: the version only.
fn legacy_headers() -> Vec<(&'static str, String)> {
    vec![("mcp-protocol-version", LEGACY_VERSION.to_owned())]
}

/// A 2025-11-25 request for `method` with id 1: no `_meta`.
fn legacy_request(method: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": {} })
}

/// A 2025-11-25 client's `initialize`.
fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {
            "protocolVersion": LEGACY_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "legacy", "version": "1" }
        }
    })
}

#[tokio::test]
async fn a_modern_request_is_answered_byte_for_byte_as_before() {
    // server/discover, every byte: it still names 2026-07-28 only.
    let capabilities = serde_json::to_string(
        &json!({ "tools": { "listChanged": false }, "resources": { "listChanged": false } }),
    )
    .expect("a JSON value");
    let reply = post_json("server/discover", &request("server/discover")).await;
    assert_eq!(
        std::str::from_utf8(&reply.body).expect("UTF-8"),
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{capabilities}{}}}"#,
            modern_suffix(60_000)
        )
    );
    assert!(reply.headers.contains_key("etag"));

    // The lists: `resultType`, the members a legacy list holds, then `ttlMs`,
    // `cacheScope` and `_meta`, as before; the members are the catalog
    // snapshots' (`tool_catalog.rs`, `context_resources.rs`).
    for (method, items) in [
        ("tools/list", "tools"),
        ("resources/list", "resources"),
        ("resources/templates/list", "resourceTemplates"),
    ] {
        let modern = post_json(method, &request(method)).await;
        let legacy = post(&legacy_headers(), legacy_request(method).to_string()).await;
        let members = result_text(&legacy)
            .strip_prefix('{')
            .and_then(|members| members.strip_suffix('}'))
            .expect("an object");
        assert!(members.starts_with(&format!(r#""{items}":["#)), "{members}");
        assert_eq!(
            result_text(&modern),
            format!(
                r#"{{"resultType":"complete",{members}{}"#,
                modern_suffix(60_000)
            ),
            "{method}"
        );
    }

    // A refused tool call: one text block, `resultType` first.
    let reply = call_tool("admin", "query_album", Some(json!({ "bogus": 1 }))).await;
    let text = reply.assert_tool_error(&json!(7));
    assert_eq!(
        std::str::from_utf8(&reply.body).expect("UTF-8"),
        format!(
            r#"{{"jsonrpc":"2.0","id":7,"result":{{"resultType":"complete","content":[{{"type":"text","text":{}}}],"isError":true}}}}"#,
            serde_json::to_string(&text).expect("a string")
        )
    );
}

#[tokio::test]
async fn a_legacy_initialize_is_answered_statelessly() {
    let expected = json!({
        "protocolVersion": LEGACY_VERSION,
        "capabilities": { "tools": { "listChanged": false }, "resources": { "listChanged": false } },
        "serverInfo": { "name": "MokeQL", "version": env!("CARGO_PKG_VERSION") },
    });
    // No MCP header at all, as a 2025-11-25 client's first request has; a
    // version header, which `initialize` does not check; and `Mcp-Method:
    // initialize` with 2026-07-28's headers, which is legacy-era too.
    for request_headers in [
        vec![],
        vec![("mcp-protocol-version", "2025-06-18".to_owned())],
        headers("initialize"),
    ] {
        let reply = post(&request_headers, initialize().to_string()).await;
        assert_eq!(reply.status, StatusCode::OK, "{request_headers:?}");
        reply.assert_json_headers();
        assert!(!reply.headers.contains_key("mcp-session-id"), "stateless");
        assert!(!reply.headers.contains_key("etag"));
        let body = reply.json();
        assert_eq!(body["id"], 0);
        assert_eq!(body["result"], expected, "{request_headers:?}");
    }

    // An older client gets 2025-11-25, the one legacy version served.
    let mut older = initialize();
    older["params"]["protocolVersion"] = json!("2025-06-18");
    let reply = post(&[], older.to_string()).await;
    assert_eq!(reply.json()["result"]["protocolVersion"], LEGACY_VERSION);

    // A role the metadata does not know: only `tools: {}`, as in discover.
    let reply = send(&fixture().catalog, "nobody", &[], initialize().to_string()).await;
    assert_eq!(
        reply.json()["result"]["capabilities"],
        json!({ "tools": {} })
    );
}

#[tokio::test]
async fn a_legacy_notification_is_accepted_with_no_body() {
    let body = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    for request_headers in [vec![], legacy_headers()] {
        let reply = post(&request_headers, body.to_string()).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{request_headers:?}");
        assert!(reply.body.is_empty());
    }
}

#[tokio::test]
async fn legacy_results_have_none_of_the_2026_members() {
    for (method, items) in [
        ("tools/list", "tools"),
        ("resources/list", "resources"),
        ("resources/templates/list", "resourceTemplates"),
    ] {
        for request_headers in [vec![], legacy_headers()] {
            let reply = post(&request_headers, legacy_request(method).to_string()).await;
            assert_eq!(reply.status, StatusCode::OK, "{method}");
            reply.assert_json_headers();
            assert!(!reply.headers.contains_key("mcp-session-id"));
            let result = &reply.json()["result"];
            let members: Vec<&str> = result
                .as_object()
                .expect("an object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(members, [items], "{method}: {result}");
            assert!(!result[items].as_array().expect("a list").is_empty());
        }
    }
    // They list what the 2026-07-28 lists list, for every role.
    for role in ["admin", "user_1", "user_2", "nobody"] {
        let modern = send(
            &fixture().catalog,
            role,
            &headers("tools/list"),
            request("tools/list").to_string(),
        )
        .await;
        let legacy = send(
            &fixture().catalog,
            role,
            &legacy_headers(),
            legacy_request("tools/list").to_string(),
        )
        .await;
        assert_eq!(
            modern.json()["result"]["tools"],
            legacy.json()["result"]["tools"],
            "{role}"
        );
    }

    // resources/read: the contents alone.
    let read = json!({
        "jsonrpc": "2.0", "id": 2, "method": "resources/read",
        "params": { "uri": "mokeql://schema" }
    });
    let reply = post(&legacy_headers(), read.to_string()).await;
    assert_eq!(reply.status, StatusCode::OK);
    let result = &reply.json()["result"];
    let members: Vec<&str> = result
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(members, ["contents"], "{result}");
    assert_eq!(result["contents"][0]["uri"], "mokeql://schema");

    // ping: an empty result.
    let reply = post(&legacy_headers(), legacy_request("ping").to_string()).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["result"], json!({}));
}

#[tokio::test]
async fn a_legacy_request_is_checked_like_any_request() {
    // A version header other than 2025-11-25 (and not 2026-07-28's pair):
    // -32022, naming both eras' versions.
    let reply = post(
        &[("mcp-protocol-version", "2025-06-18".to_owned())],
        legacy_request("tools/list").to_string(),
    )
    .await;
    reply.assert_error(StatusCode::BAD_REQUEST, -32022);
    assert_eq!(
        reply.json()["error"]["data"],
        json!({ "supported": supported(), "requested": "2025-06-18" })
    );
    // 2026-07-28's version header without `Mcp-Method` is a 2026-07-28
    // request missing a header, not a legacy one.
    let reply = post(
        &[("mcp-protocol-version", VERSION.to_owned())],
        legacy_request("tools/list").to_string(),
    )
    .await;
    reply.assert_error(StatusCode::BAD_REQUEST, -32020);
    // 2025-11-25's version header is legacy even beside an `Mcp-Method`.
    let mut with_method = legacy_headers();
    with_method.push(("mcp-method", "tools/list".to_owned()));
    let reply = post(&with_method, legacy_request("tools/list").to_string()).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.json()["result"].get("resultType").is_none());
    assert!(reply.json()["result"]["tools"].is_array());

    // The envelope's errors are 2026-07-28's.
    post(&[], "{".to_owned())
        .await
        .assert_error(StatusCode::BAD_REQUEST, -32700);
    post(
        &[],
        r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#.to_owned(),
    )
    .await
    .assert_error(StatusCode::BAD_REQUEST, -32600);
    post(&[], json!({ "id": 1, "method": "ping" }).to_string())
        .await
        .assert_error(StatusCode::BAD_REQUEST, -32600);
    let not_object = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": [1] });
    assert_eq!(
        post(&[], not_object.to_string())
            .await
            .assert_error(StatusCode::BAD_REQUEST, -32602),
        1
    );

    // From dispatch on, `200`: under 2025-11-25 a `404` tells a client its
    // session expired.
    for method in [
        "server/discover",
        "prompts/list",
        "logging/setLevel",
        "no/such/method",
    ] {
        let reply = post(&legacy_headers(), legacy_request(method).to_string()).await;
        assert_eq!(reply.assert_error(StatusCode::OK, -32601), 1, "{method}");
        assert_eq!(
            reply.json()["error"]["data"],
            json!({ "supported": supported() }),
            "{method}"
        );
    }
    let mut cursor = legacy_request("tools/list");
    cursor["params"]["cursor"] = json!("x");
    assert_eq!(
        post(&legacy_headers(), cursor.to_string())
            .await
            .assert_error(StatusCode::OK, -32602),
        1
    );
    let mut read = legacy_request("resources/read");
    read["params"]["uri"] = json!("mokeql://model/NoSuchModel");
    assert_eq!(
        post(&legacy_headers(), read.to_string())
            .await
            .assert_error(StatusCode::OK, -32602),
        1
    );
}

/// A 2025-11-25 `tools/call` of `tool`: no `Mcp-Name`, no `_meta`.
async fn legacy_call(tool: &str, arguments: Option<Value>) -> Reply {
    let mut params = json!({ "name": tool });
    if let Some(arguments) = arguments {
        params["arguments"] = arguments;
    }
    let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params });
    post(&legacy_headers(), call.to_string()).await
}

impl Reply {
    /// Asserts a 2025-11-25 `CallToolResult` with `isError: true` and one text
    /// block under `200`, every byte of it, and returns the text.
    fn assert_legacy_tool_error(&self) -> String {
        let body = self.json();
        assert_eq!(self.status, StatusCode::OK, "{body}");
        self.assert_json_headers();
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("a text block: {body}"))
            .to_owned();
        assert_eq!(
            std::str::from_utf8(&self.body).expect("UTF-8"),
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"result":{{"content":[{{"type":"text","text":{}}}],"isError":true}}}}"#,
                serde_json::to_string(&text).expect("a string")
            )
        );
        text
    }
}

#[tokio::test]
async fn a_legacy_call_is_decoded_from_params_and_refused_as_2025_11_25_does() {
    // Arguments the tool refuses.
    let text = legacy_call("query_album", Some(json!({ "bogus": 1 })))
        .await
        .assert_legacy_tool_error();
    assert!(text.contains("unknown argument `bogus`"), "{text}");
    // Arguments it takes, which the planner then refuses (no permission:
    // these sessions carry no variables), as for a 2026-07-28 call.
    let text = legacy_call(
        "query_album",
        Some(json!({ "fields": ["AlbumId", "Title"], "limit": 5 })),
    )
    .await
    .assert_legacy_tool_error();
    assert!(text.contains("no permission"), "{text}");
    // Missing arguments are an empty object.
    let text = legacy_call("get_album_by_album_id", None)
        .await
        .assert_legacy_tool_error();
    assert!(text.contains("`album_id` is required"), "{text}");
    // An unknown tool, or none named, is -32602 at 200.
    for tool in ["no_such_tool", ""] {
        assert_eq!(
            legacy_call(tool, Some(json!({})))
                .await
                .assert_error(StatusCode::OK, -32602),
            7,
            "{tool}"
        );
    }
}
