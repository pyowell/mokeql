//! Exercise the child process exactly as a local MCP client would.
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const METADATA: &str = "tests/mokeql_names/metadata.json";
const AUTH: &str = "tests/mcp_stdio/user.json";

fn command(metadata: &Path, auth: &str, role: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mokeql"));
    command
        .args(["mcp-stdio", "--metadata-path"])
        .arg(metadata)
        .args(["--authn-config-path", auth, "--role", role])
        .env("EXPORT_TRACES_STDOUT", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn exchange(mut command: Command, requests: &[Value]) -> Vec<Value> {
    let mut child = command.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    for request in requests {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.ends_with(b"\n"));
    assert!(!output.stdout.contains(&b'\r'), "{output:?}");
    let replies: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for reply in &replies {
        assert_eq!(reply["jsonrpc"], "2.0");
    }
    replies
}

#[test]
fn legacy_handshake_lists_only_allowed_tools_and_exits_on_eof() {
    let replies = exchange(
        command(Path::new(METADATA), AUTH, "user"),
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"test","version":"1"}
            }}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":"list","method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"query_articles","arguments":{}}}),
        ],
    );
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(replies[1]["id"], "list");
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "query_notes");
    assert_eq!(replies[2]["id"], 3);
    assert_eq!(replies[2]["error"]["code"], -32602);
}

fn modern(id: i32, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

#[test]
fn discover_and_call_use_the_modern_catalog_and_guardrails() {
    let replies = exchange(
        command(Path::new(METADATA), AUTH, "user"),
        &[
            modern(1, "server/discover", json!({})),
            modern(2, "tools/list", json!({})),
            modern(
                3,
                "tools/call",
                json!({"name":"query_notes","arguments":{"limit":1001}}),
            ),
            modern(
                4,
                "tools/call",
                json!({"name":"query_articles","arguments":{}}),
            ),
        ],
    );
    assert_eq!(replies.len(), 4);
    assert_eq!(
        replies[0]["result"]["supportedVersions"],
        json!(["2026-07-28"]),
        "{replies:?}"
    );
    assert_eq!(replies[1]["result"]["cacheScope"], "private");
    assert_eq!(replies[1]["result"]["tools"][0]["name"], "query_notes");
    assert_eq!(replies[2]["result"]["resultType"], "complete");
    assert_eq!(replies[2]["result"]["isError"], true);
    assert_eq!(
        replies[2]["result"]["content"][0]["text"],
        "limit 1001 is over the maximum of 1000"
    );
    assert_eq!(replies[3]["error"]["code"], -32602);
}

#[cfg(unix)]
#[test]
fn stdio_rejects_a_configured_principal_before_serving() {
    let mut config: Value = serde_json::from_str(include_str!("mcp_stdio/user.json")).unwrap();
    config["definition"]["mode"]["noAuth"]["sessionVariables"]["x-mokeql-principal"] =
        json!("spoof");
    let file = tempfile::NamedTempFile::new().unwrap();
    serde_json::to_writer(&file, &config).unwrap();
    let output = command(Path::new(METADATA), file.path().to_str().unwrap(), "user")
        .output()
        .unwrap();
    let code = output
        .status
        .code()
        .expect("infrastructure failure: stdio child terminated by signal");
    assert_eq!(code, 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("x-mokeql-principal"));
    assert!(output.stdout.is_empty());
}

#[test]
fn a_role_mismatch_or_nonlocal_auth_fails_before_serving() {
    for (auth, role, reason) in [
        (AUTH, "editor", "--role"),
        ("tests/mokeql_names/auth_config.json", "user", "noAuth"),
        // This old config also emits a warning during metadata loading.
        ("../../static/auth/auth_config.json", "admin", "Warning:"),
    ] {
        let output = command(Path::new(METADATA), auth, role).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    }
}

#[test]
fn malformed_modern_requests_do_not_fall_back_to_legacy_or_end_the_stream() {
    let mut unsupported = modern(1, "tools/list", json!({}));
    unsupported["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("unknown");
    let mut incomplete = modern(2, "tools/list", json!({}));
    incomplete["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = Value::Null;
    let replies = exchange(
        command(Path::new(METADATA), AUTH, "user"),
        &[
            unsupported,
            incomplete,
            modern(3, "resources/read", json!({"uri":"mokeql://schema"})),
        ],
    );
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[0]["error"]["code"], -32022);
    assert_eq!(replies[1]["error"]["code"], -32602);
    assert_eq!(
        replies[2]["result"]["contents"][0]["uri"],
        "mokeql://schema"
    );
}

// A loopback NDC connector keeps the full decode, plan and write path in
// the offline suite. Test both escaped string content and raw whitespace
// inside a connector cell, which the rowset writer can pass through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_eras_return_the_same_rows_with_legacy_text_only_on_legacy_calls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/query",
        axum::routing::post(|| async {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                "[{\"rows\":[{\"id\":\"a\\nb\"},{\"id\":[\n1,\r\n2\n]}]}]",
            )
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let metadata = include_str!("mokeql_names/metadata.json").replace("http://127.0.0.1:1", &url);
    let path = std::env::temp_dir().join(format!("mokeql-stdio-{}.json", rand::random::<u64>()));
    std::fs::File::create_new(&path)
        .unwrap()
        .write_all(metadata.as_bytes())
        .unwrap();
    let params = json!({"name":"query_notes","arguments":{"fields":["id"]}});
    let replies = exchange(
        command(&path, AUTH, "user"),
        &[
            modern(1, "tools/call", params.clone()),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params}),
        ],
    );
    std::fs::remove_file(path).unwrap();
    assert_eq!(replies.len(), 2);
    let expected = json!({"rows":[{"id":"a\nb"},{"id":[1,2]}]});
    for reply in &replies {
        assert_eq!(reply["result"]["structuredContent"], expected, "{reply}");
    }
    assert_eq!(replies[0]["result"]["content"], json!([]));
    let content = replies[1]["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "text");
    let text: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, expected);
}

#[test]
fn working_sets_are_http_only_even_for_an_enabled_role() {
    let mut graph: Value =
        serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap();
    graph["supergraph"] = json!({"objects":[{"kind":"McpConfig","version":"v1",
        "definition":{"workingSets":{"roles":["user"],"setRows":10,"setBytes":1024,
            "memoryThreshold":1024,"maxLeases":0,"principalSets":2,"principalRows":20,
            "principalBytes":2048,"nodeBytes":1048576}}}]});
    let file = tempfile::NamedTempFile::new().unwrap();
    serde_json::to_writer(&file, &graph).unwrap();
    for modern_era in [false, true] {
        let line = |id, method: &str, params| {
            if modern_era {
                modern(id, method, params)
            } else {
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            }
        };
        let replies = exchange(
            command(file.path(), AUTH, "user"),
            &[
                line(1, "tools/list", json!({})),
                line(2, "resources/list", json!({})),
                line(
                    3,
                    "tools/call",
                    json!({"name":"create_working_set","arguments":{"tool":"query_notes","arguments":{}}}),
                ),
                line(
                    4,
                    "tools/call",
                    json!({"name":"drop_working_set","arguments":{"uri":"mokeql://working-set/private"}}),
                ),
                line(
                    5,
                    "resources/read",
                    json!({"uri":"mokeql://working-set/private"}),
                ),
            ],
        );
        assert_eq!(replies.len(), 5);
        assert_eq!(replies[0]["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(replies[0]["result"]["tools"][0]["name"], "query_notes");
        assert!(!replies[1].to_string().contains("working-set"));
        for reply in &replies[2..] {
            assert_eq!(reply["error"]["code"], -32602);
            assert!(!reply.to_string().contains("private"));
        }
        assert_eq!(
            replies[4]["error"]["message"],
            "Working set not found. Create a new set."
        );
        let ordinary = exchange(
            command(Path::new(METADATA), AUTH, "user"),
            &[line(
                6,
                "resources/read",
                json!({"uri":"mokeql://working-set/private"}),
            )],
        );
        assert_eq!(ordinary[0]["error"]["message"], "Resource not found");
    }
}
