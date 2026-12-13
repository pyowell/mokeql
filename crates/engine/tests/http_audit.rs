//! The binary's HTTP routes with a synthetic JWT and stdout as a controllable sink.
#![cfg(unix)]

use std::net::{SocketAddr, TcpListener};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use jsonwebtoken::{EncodingKey, Header, encode};
use rustix::process::Signal;
use serde_json::{Value, json};

const BINARY: &str = env!("CARGO_BIN_EXE_mokeql");

enum Input {
    Metadata(String),
    Emulation,
}

fn check_exit(status: ExitStatus) {
    if let Some(signal) = status.signal() {
        panic!("infrastructure failure: server terminated by signal {signal}");
    }
    assert!(status.success(), "server exited with {status}");
}

struct Node {
    child: Child,
    address: SocketAddr,
    client: reqwest::Client,
    token: String,
}

impl Drop for Node {
    #[allow(clippy::print_stderr)]
    fn drop(&mut self) {
        // Check for a crash before our own cleanup can mask the signal.
        let status = if let Ok(Some(status)) = self.child.try_wait() {
            status
        } else {
            let killed = self.child.kill().is_ok();
            let Ok(status) = self.child.wait() else {
                return;
            };
            if killed && status.signal() == Some(Signal::KILL.as_raw()) {
                return;
            }
            status
        };
        if !std::thread::panicking() {
            check_exit(status);
        } else if let Some(signal) = status.signal() {
            eprintln!("infrastructure failure: server terminated by signal {signal}");
        }
    }
}

impl Node {
    fn checked<T>(&mut self, result: Result<T, impl std::fmt::Display>) -> T {
        result.unwrap_or_else(|error| {
            // A peer EOF can precede the child's waitable exit status. As in
            // metadata_reload, allow that race only on error. Never retry.
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(100) {
                if let Some(status) = self.child.try_wait().unwrap() {
                    check_exit(status);
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            panic!("test request failed: {error}");
        })
    }

    async fn send(&mut self, request: reqwest::RequestBuilder) -> reqwest::Response {
        self.checked(request.send().await)
    }

    async fn begin_upload(&mut self, headers: &[u8]) -> tokio::net::TcpStream {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut stream = self.checked(tokio::net::TcpStream::connect(self.address).await);
        self.checked(stream.write_all(headers).await);
        let mut head = [0; 12];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut head)).await;
        let read = self.checked(read);
        self.checked(read);
        assert_eq!(&head, b"HTTP/1.1 100");
        stream
    }

    async fn start(binary: &str, audit: bool) -> Self {
        Self::with_args(binary, audit, &[], None).await
    }
    async fn with_args(binary: &str, audit: bool, args: &[&str], metadata: Option<String>) -> Self {
        Self::launch(
            Command::new(binary),
            audit.then_some("on"),
            args,
            metadata.map(Input::Metadata),
        )
        .await
    }

    async fn launch(
        mut command: Command,
        audit: Option<&str>,
        args: &[&str],
        input: Option<Input>,
    ) -> Self {
        let address = TcpListener::bind("127.0.0.1:0")
            .expect("infrastructure failure reserving the server port")
            .local_addr()
            .unwrap();
        command
            .env_clear()
            .args(args)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &address.port().to_string(),
                "--metadata-path",
                if matches!(input, Some(Input::Metadata(_))) {
                    "/dev/stdin"
                } else {
                    "tests/mokeql_names/metadata.json"
                },
                "--authn-config-path",
                if matches!(input, Some(Input::Emulation)) {
                    "/dev/stdin"
                } else {
                    "tests/mokeql_names/auth_config.json"
                },
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(value) = audit {
            command.env("MOKEQL_AUDIT_LOG", value);
        }
        let mut claims = json!({
            "sub":"secret-sub", "exp":4_102_444_800_u64, "iat":1_700_000_000_u64,
            "claims":{"x-mokeql-default-role":"user","x-mokeql-allowed-roles":["user","editor"],
                "x-mokeql-user-id":"secret-user"}
        });
        let stdin = input.map(|input| match input {
            Input::Metadata(metadata) => metadata,
            Input::Emulation => {
                // Only AuthConfig v1 can authorize a JWT to emulate arbitrary roles.
                let mut config: Value =
                    serde_json::from_str(include_str!("mokeql_names/auth_config.json")).unwrap();
                config["version"] = json!("v1");
                config["definition"]["allowRoleEmulationBy"] = json!("admin");
                claims["claims"]["x-mokeql-role"] = json!("admin");
                config.to_string()
            }
        });
        let token = encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(b"mokeql-names-test-secret"),
        )
        .unwrap();
        let mut node = Self {
            child: command
                .spawn()
                .expect("infrastructure failure starting the test server"),
            address,
            token,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
        };
        if let Some(input) = stdin {
            use std::io::Write as _;
            let mut pipe = node.child.stdin.take().unwrap();
            node.checked(pipe.write_all(input.as_bytes()));
        }
        let started = Instant::now();
        while node
            .client
            .get(format!("http://{address}/health"))
            .send()
            .await
            .is_err()
        {
            if let Some(status) = node.child.try_wait().unwrap() {
                check_exit(status);
                panic!("server exited before readiness");
            }
            assert!(started.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        node
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("http://{}{path}", self.address))
            .bearer_auth(&self.token)
            .header("cookie", "secret-cookie")
            .header("x-mokeql-user-id", "secret-session")
            .header(
                "traceparent",
                "00-11111111111111111111111111111111-2222222222222222-00",
            )
    }

    async fn records(self) -> Vec<Value> {
        self.finish().await.0
    }

    async fn finish(mut self) -> (Vec<Value>, String) {
        use std::io::Read as _;
        assert!(
            Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let started = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "shutdown stalled"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        check_exit(self.child.wait().unwrap());
        let mut out = String::new();
        if let Some(mut pipe) = self.child.stdout.take() {
            pipe.read_to_string(&mut out).unwrap();
        }
        let mut err = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        for text in [&out, &err] {
            assert!(!text.contains("secret") && !text.contains(&self.token));
        }
        let events: Vec<Value> = out
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let ids: std::collections::HashSet<_> = events
            .iter()
            .map(|event| event["request_id"].as_u64().unwrap())
            .collect();
        assert_eq!(ids.len(), events.len(), "duplicate audit request ID");
        (events, err)
    }
}

#[tokio::test]
#[should_panic(expected = "infrastructure failure: server terminated by signal 9")]
async fn teardown_reports_an_unexpected_server_signal() {
    let mut node = Node::start(BINARY, true).await;
    node.child.kill().unwrap();
    let status = node.child.wait().unwrap();
    assert_eq!(status.signal(), Some(Signal::KILL.as_raw()));
    drop(node);
}

#[tokio::test]
async fn unrecognized_audit_switch_warns_without_echoing_the_value() {
    for value in ["1", "true", "ON", "secret-setting"] {
        let mut node = Node::launch(Command::new(BINARY), Some(value), &[], None).await;
        node.ping().await;
        let (events, diagnostics) = node.finish().await;
        assert!(events.is_empty());
        assert!(diagnostics.contains("MOKEQL_AUDIT_LOG"));
        assert!(diagnostics.contains("disabled"));
    }
}

#[tokio::test]
async fn emulated_role_is_authorized_but_never_an_audit_identity() {
    let mut node = Node::launch(
        Command::new(BINARY),
        Some("on"),
        &[],
        Some(Input::Emulation),
    )
    .await;
    let request = node
        .post("/graphql")
        .header("x-mokeql-role", "secret-role")
        .json(&json!({"query":"{ __typename }"}));
    let response = node.send(request).await;
    assert_eq!(response.status(), 200);
    assert!(node.checked(response.json::<Value>().await)["data"]["__typename"].is_string());
    let records = node.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["outcome"], "success");
    assert_eq!(records[0]["role"], Value::Null);
}

#[tokio::test]
async fn only_enabled_requests_emit_redacted_records() {
    for enabled in [false, true] {
        let mut node = Node::start(BINARY, enabled).await;
        let request = node.post("/graphql").json(&json!({
            "query":"query secretQuery { secretAlias: __typename }",
            "variables":{"opaque":"secret-variable"}
        }));
        let response = node.send(request).await;
        assert_eq!(response.status(), 200);
        assert!(response.headers().contains_key("server-timing"));
        assert!(node.checked(response.text().await).contains("secretAlias"));
        node.expect_metric("mokeql_audit_written_total", usize::from(enabled), 3)
            .await;
        #[cfg(target_os = "linux")]
        assert_eq!(audit_threads(node.child.id()).len(), usize::from(enabled));
        let records = node.records().await;
        assert_eq!(records.len(), usize::from(enabled));
        if enabled {
            let event = &records[0];
            assert_eq!(event["endpoint"], "/graphql");
            assert_eq!(event["operation"], "query");
            assert_eq!(event["role"], "user");
            assert_eq!(event["outcome"], "success");
            assert_eq!(event["status"], 200);
            for field in ["timestamp_ms", "request_id", "latency_us"] {
                assert!(event[field].is_u64());
            }
            assert_eq!(event.as_object().unwrap().len(), 8);
        }
    }
}

fn rpc(method: &str, modern: bool, mut params: Value) -> Value {
    if modern {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}
        });
    }
    json!({"jsonrpc":"2.0","id":"secret-id","method":method,"params":params})
}

impl Node {
    fn miss(&self) -> reqwest::RequestBuilder {
        self.post("/graphql").json(&json!({
            "extensions":{"persistedQuery":{"version":1,"sha256Hash":"a".repeat(64)}}
        }))
    }

    fn mcp(&self, method: &str, modern: bool, params: Value) -> reqwest::RequestBuilder {
        let mut request = self.post("/mcp");
        if modern {
            request = request
                .header("mcp-protocol-version", "2026-07-28")
                .header("mcp-method", method);
            if let Some(name) = params["name"].as_str() {
                request = request.header("mcp-name", name);
            }
        }
        request.json(&rpc(method, modern, params))
    }
}

// The concurrent isolation test and the timed probe must exercise and
// validate the same protocol outcomes, including failures at HTTP 200.
#[derive(Clone, Copy)]
enum Case {
    Graphql,
    Validation,
    Miss,
    List { modern: bool },
    UnknownTool { modern: bool },
    InvalidArguments { modern: bool },
    Denied,
    Malformed,
}

impl Case {
    fn request(self, node: &Node) -> reqwest::RequestBuilder {
        match self {
            Self::Graphql => node
                .post("/graphql")
                .json(&json!({"query":"{ __typename }"})),
            Self::Validation => node
                .post("/graphql")
                .json(&json!({"query":"{ secretField }"})),
            Self::Miss => node.miss(),
            Self::List { modern } => node.mcp("tools/list", modern, json!({})),
            Self::UnknownTool { modern } => node.mcp(
                "tools/call",
                modern,
                json!({"name":"secret-tool","arguments":{}}),
            ),
            Self::InvalidArguments { modern } => node.mcp(
                "tools/call",
                modern,
                json!({"name":"query_notes","arguments":{"fields":["secretArg"]}}),
            ),
            Self::Denied => node.post("/mcp").header("x-mokeql-role", "secret-role"),
            Self::Malformed => node
                .post("/graphql")
                .header("content-type", "application/json")
                .body("{"),
        }
    }

    fn check(self, status: reqwest::StatusCode, bytes: &[u8]) {
        let body = || {
            assert_eq!(status, 200);
            serde_json::from_slice::<Value>(bytes).unwrap()
        };
        match self {
            Self::Graphql => {
                let body = body();
                assert!(body["data"]["__typename"].is_string());
                assert!(body.get("errors").is_none());
            }
            Self::Validation => {
                let body = body();
                assert!(body["errors"].is_array());
                assert!(body["errors"][0]["message"].is_string());
                assert_ne!(body["errors"][0]["message"], "PersistedQueryNotFound");
            }
            Self::Miss => assert_eq!(body()["errors"][0]["message"], "PersistedQueryNotFound"),
            Self::UnknownTool { .. } => assert!(body()["error"].is_object()),
            Self::InvalidArguments { .. } => {
                let body = body();
                assert_eq!(body["result"]["isError"], true, "{body}");
            }
            Self::List { .. } => assert!(body()["result"]["tools"].is_array()),
            Self::Denied => assert_eq!(status, 401),
            Self::Malformed => assert_eq!(status, 400),
        }
    }
}

#[tokio::test]
async fn concurrent_http_200_outcomes_belong_to_their_callers() {
    let mut node = Node::start(BINARY, true).await;
    let mut cases = vec![
        (Case::Validation, "graphql_error", "user"),
        (Case::Miss, "persisted_query_miss", "editor"),
    ];
    for modern in [false, true] {
        cases.extend([
            (Case::List { modern }, "success", "user"),
            (Case::UnknownTool { modern }, "json_rpc_error", "editor"),
            (Case::InvalidArguments { modern }, "tool_error", "user"),
        ]);
    }
    let requests = cases.into_iter().map(|(case, outcome, role)| {
        let request = case.request(&node).header("x-mokeql-role", role);
        async move {
            let response = request.send().await?;
            case.check(response.status(), &response.bytes().await?);
            Ok::<_, reqwest::Error>((outcome, role))
        }
    });
    let mut expected: Vec<_> = futures_util::future::join_all(requests)
        .await
        .into_iter()
        .map(|result| node.checked(result))
        .collect();
    let records = node.records().await;
    let mut actual: Vec<_> = records
        .iter()
        .map(|event| {
            assert_eq!(event["status"], 200);
            (
                event["outcome"].as_str().unwrap(),
                event["role"].as_str().unwrap(),
            )
        })
        .collect();
    expected.sort_unstable();
    actual.sort_unstable();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn early_denials_and_malformed_requests_never_trust_input() {
    let mut node = Node::start(BINARY, true).await;
    let mut cases = Vec::new();
    for (path, bad_body) in [("/graphql", "malformed"), ("/mcp", "json_rpc_error")] {
        let url = format!("http://{}{path}", node.address);
        cases.extend([
            (
                node.client.post(url).bearer_auth("secret-token"),
                400,
                "denied",
                None,
            ),
            (
                node.post(path).header("x-mokeql-role", "secret-role"),
                401,
                "denied",
                None,
            ),
            (
                node.post(path)
                    .header("content-type", "application/json")
                    .body("{secret-body"),
                400,
                bad_body,
                Some("user"),
            ),
        ]);
    }
    cases.extend([
        (
            node.post("/mcp").header("origin", "https://secret.invalid"),
            403,
            "denied",
            None,
        ),
        (
            node.mcp("secret-method", false, json!({"secret-param":true})),
            200,
            "json_rpc_error",
            Some("user"),
        ),
    ]);
    let mut expected = Vec::new();
    for (request, status, outcome, role) in cases {
        assert_eq!(node.send(request).await.status(), status);
        expected.push((status, outcome, role));
    }
    let mut records = node.records().await;
    records.sort_by_key(|event| event["request_id"].as_u64().unwrap());
    assert_eq!(records.len(), 8);
    assert_eq!(records.len(), expected.len());
    for (event, (status, outcome, role)) in records.iter().zip(expected) {
        assert_eq!(event["status"], status);
        assert_eq!(event["outcome"], outcome);
        assert_eq!(event["role"], json!(role));
    }
}

#[tokio::test]
async fn disconnect_and_both_overload_paths_finish_once() {
    let mut node = Node::with_args(
        BINARY,
        true,
        &["--max-in-flight", "1", "--max-connections", "2"],
        None,
    )
    .await;
    // The health connection and a second, unfinished request occupy the two slots.
    let headers = format!(
        "POST /graphql HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer {}\r\nContent-Length: 99\r\nExpect: 100-continue\r\n\r\n",
        node.token
    );
    let stream = node.begin_upload(headers.as_bytes()).await;
    let shed = node.send(node.post("/mcp")).await;
    assert_eq!(shed.status(), 503);
    assert_eq!(shed.headers()["x-mokeql-overload-reason"], "wait_timeout");
    assert_eq!(shed.headers()["retry-after"], "1");
    assert!(node.checked(shed.text().await).contains("error"));
    let request = reqwest::Client::new()
        .post(format!("http://{}/graphql", node.address))
        .body(vec![b'x'; 65_537]);
    let refused = node.send(request).await;
    assert_eq!(refused.status(), 503);
    assert_eq!(
        refused.headers()["x-mokeql-overload-reason"],
        "connection_bound"
    );
    assert_eq!(refused.headers()["retry-after"], "1");
    assert!(node.checked(refused.text().await).contains("errors"));
    let interrupted = node.begin_upload(
        b"POST /mcp HTTP/1.1\r\nHost: test\r\nContent-Length: 999\r\nExpect: 100-continue\r\n\r\n"
    ).await;
    drop(interrupted);
    drop(stream);
    let mut records = node.records().await;
    records.sort_by_key(|event| event["request_id"].as_u64().unwrap());
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["outcome"], "cancelled");
    assert_eq!(records[0]["role"], "user");
    assert_eq!(records[1]["endpoint"], "/mcp");
    assert_eq!(records[2]["endpoint"], "/graphql");
    assert_eq!(records[3]["outcome"], "cancelled");
    for event in &records[1..3] {
        assert_eq!(event["outcome"], "overloaded");
        assert!(event["role"].is_null());
    }
}

impl Node {
    async fn metric(&mut self, name: &str) -> usize {
        let request = self.client.get(format!("http://{}/metrics", self.address));
        let response = self.send(request).await;
        let text = self.checked(response.text().await);
        text.lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(key, _)| *key == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .1
            .parse()
            .unwrap()
    }

    async fn ping(&mut self) {
        let response = self.send(self.mcp("ping", false, json!({}))).await;
        assert_eq!(response.status(), 200);
        assert_eq!(
            self.checked(response.json::<Value>().await)["result"],
            json!({})
        );
    }

    async fn expect_metric(&mut self, name: &str, count: usize, seconds: u64) {
        tokio::time::timeout(Duration::from_secs(seconds), async {
            while self.metric(name).await != count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name} did not reach {count}"));
    }
}

#[tokio::test]
async fn failed_stdout_is_counted_without_diagnostics_or_response_changes() {
    let mut node = Node::start(BINARY, true).await;
    drop(node.child.stdout.take());
    for _ in 0..10 {
        node.ping().await;
    }
    node.expect_metric("mokeql_audit_write_failures_total", 10, 3)
        .await;
    assert_eq!(node.metric("mokeql_audit_dropped_total").await, 0);
    assert!(node.records().await.is_empty());
}

#[tokio::test]
async fn coalesced_callers_keep_separate_records_and_rows_stay_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let app = axum::Router::new().route(
        "/query",
        axum::routing::post(move || async move {
            gate.notified().await;
            axum::Json(json!([{"rows":[{"id":"secret-row"}]}]))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let metadata =
        include_str!("mokeql_names/metadata.json").replace("127.0.0.1:1", &address.to_string());
    let mut node = Node::with_args(BINARY, true, &[], Some(metadata)).await;
    let query = |role| {
        node.post("/graphql")
            .header("x-mokeql-role", role)
            .json(&json!({"query":"{ notes { id } }"}))
            .send()
    };
    let (first, second, ()) = tokio::join!(query("editor"), query("user"), async {
        tokio::time::timeout(Duration::from_secs(4), async {
            while node.metric("mokeql_ndc_flights_joined_total").await == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        release.notify_one();
    });
    for response in [first, second] {
        let response = node.checked(response);
        assert_eq!(
            node.checked(response.json::<Value>().await)["data"]["notes"][0]["id"],
            "secret-row"
        );
    }
    let records = node.records().await;
    assert_eq!(records.len(), 2);
    assert_ne!(records[0]["request_id"], records[1]["request_id"]);
    for role in ["editor", "user"] {
        assert!(
            records
                .iter()
                .any(|e| e["role"] == role && e["outcome"] == "success")
        );
    }
}

#[tokio::test]
async fn a_missing_websocket_upgrade_is_malformed_before_authentication() {
    let mut node = Node::start(BINARY, true).await;
    let request = node.client.get(format!("http://{}/graphql", node.address));
    let response = node.send(request).await;
    assert_eq!(response.status(), 400);
    node.checked(response.bytes().await);
    let records = node.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["outcome"], "malformed");
    assert!(records[0]["role"].is_null());
}

#[tokio::test]
async fn a_response_plugin_can_replace_but_cannot_forge_a_graphql_outcome() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/keep",
            axum::routing::post(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/replace",
            axum::routing::post(|| async {
                axum::Json(json!({"errors":[{"message":"secret-replacement"}]}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    for (hook, outcome) in [("keep", "success"), ("replace", "unclassified")] {
        let mut metadata: Value =
            serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap();
        metadata["subgraphs"][0]["objects"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "kind": "LifecyclePluginHook", "version": "v1",
                "definition": {
                    "name": "postprocess", "pre": "response",
                    "url": {"value":format!("http://{address}/{hook}")},
                    "config": {
                        "mode":{"type":"synchronous"},
                        "request":{"rawRequest":{"query":{},"variables":{}},"rawResponse":{}}
                    }
                }
            }));
        let mut node = Node::with_args(BINARY, true, &[], Some(metadata.to_string())).await;
        let request = node
            .post("/graphql")
            .json(&json!({"query":"{ __typename }"}));
        let response = node.send(request).await;
        assert_eq!(response.status(), 200);
        let body: Value = node.checked(response.json().await);
        if hook == "keep" {
            assert!(body["data"]["__typename"].is_string());
        } else {
            assert_eq!(body["errors"][0]["message"], "secret-replacement");
        }
        let records = node.records().await;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["role"], "user");
        assert_eq!(records[0]["outcome"], outcome);
    }
}

#[tokio::test]
async fn persisted_miss_before_a_pre_parse_plugin_is_an_error() {
    let mut metadata: Value =
        serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap();
    metadata["subgraphs"][0]["objects"].as_array_mut().unwrap().push(json!({
        "kind": "LifecyclePluginHook",
        "version": "v1",
        "definition": {
            "name": "pre-parse",
            "url": { "value": "http://127.0.0.1:1/" },
            "pre": "parse",
            "config": { "request": { "headers": {}, "session": {}, "rawRequest": { "query": {}, "variables": {} } } }
        }
    }));
    let mut node = Node::with_args(BINARY, true, &[], Some(metadata.to_string())).await;
    let miss = node.send(node.miss()).await;
    assert_eq!(miss.status(), 200);
    assert_eq!(
        node.checked(miss.json::<Value>().await)["errors"][0]["message"],
        "PersistedQueryNotFound"
    );
    let records = node.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["outcome"], "persisted_query_miss");
}

async fn fill_pipe(node: &mut Node) -> usize {
    // Pipe capacity varies. A queue drop alone could mean the writer
    // hasn't run yet. Where stdout uses poll, also wait for a timeout
    // while the read end is still open and deliberately unread.
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut sent = 0;
        loop {
            for _ in 0..128 {
                node.ping().await;
                sent += 1;
            }
            if node.metric("mokeql_audit_dropped_total").await > 0 {
                if !cfg!(any(target_os = "linux", target_os = "macos"))
                    || node.metric("mokeql_audit_write_failures_total").await > 0
                {
                    return sent;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    })
    .await
    .expect("stdout did not stall and fill the audit queue")
}

#[tokio::test]
async fn a_full_stdout_pipe_sheds_events_without_stalling_http_or_shutdown() {
    let mut node = Node::start(BINARY, true).await;
    let sent = fill_pipe(&mut node).await;
    let dropped = node.metric("mokeql_audit_dropped_total").await;
    let written = node.metric("mokeql_audit_written_total").await;
    let failed = node.metric("mokeql_audit_write_failures_total").await;
    assert!(dropped > 0);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(failed > 0, "no write timed out on the unread pipe");
    // The controlled sink test pins the exact count. Here the OS can
    // deschedule the writer at any point before or during a write.
    assert!(sent - (written + dropped + failed) <= 256 + 1);
    let records = node.records().await;
    assert!((written..=sent - dropped - failed).contains(&records.len()));
}

fn audit_threads(pid: u32) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|task| {
            std::fs::read_to_string(task.join("comm")).is_ok_and(|name| name.trim() == "audit")
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_same_audit_writer_serves_both_metadata_generations() {
    let mut node = Node::start(BINARY, true).await;
    node.ping().await;
    node.expect_metric("mokeql_audit_written_total", 1, 3).await;
    let pid = node.child.id();
    let writers = audit_threads(pid);
    assert_eq!(writers.len(), 1);
    assert_eq!(node.metric("mokeql_metadata_generation").await, 1);
    assert!(
        Command::new("kill")
            .args(["-HUP", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    node.expect_metric("mokeql_metadata_generation", 2, 15)
        .await;
    node.ping().await;
    node.expect_metric("mokeql_audit_written_total", 2, 3).await;
    assert_eq!(audit_threads(pid), writers);
    let records = node.records().await;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["request_id"], 1);
    assert_eq!(records[1]["request_id"], 2);
}

/// The writer inherits the server's taskset. Move just that thread after
/// readiness, before any covered requests, and verify its actual mask.
fn pin_writer(pid: u32, cpu: &str) {
    let server = std::env::var("AUDIT_SERVER_CPU").unwrap();
    let cpu = cpu.parse::<u32>().unwrap();
    assert_ne!(cpu, server.parse::<u32>().unwrap());
    let writers = audit_threads(pid);
    let [writer] = writers.as_slice() else {
        panic!("expected exactly one audit thread");
    };
    pin_task(writer, cpu);
}

fn pin_task(task: &std::path::Path, cpu: u32) {
    let status = Command::new("taskset")
        .args(["-pc", &cpu.to_string()])
        .arg(task.file_name().unwrap())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let status = std::fs::read_to_string(task.join("status")).unwrap();
    assert!(status.lines().any(|line| {
        line.strip_prefix("Cpus_allowed_list:")
            .is_some_and(|mask| mask.trim() == cpu.to_string())
    }));
}

/// Supplemental on-demand probe. The latency-harness gate rejects intentional
/// protocol errors and owns stdout, so it cannot measure these failures or a
/// full pipe. Keep successful calls here as controls. Use the harness's
/// percentile calculation on Linux, where it is a test dependency.
#[tokio::test]
#[ignore = "paired latency measurement requires two release binaries"]
#[allow(clippy::print_stdout)]
async fn paired_latency() {
    const WARMUP: usize = 1_000;
    const SAMPLES: usize = 3_000;

    let main = std::env::var("AUDIT_BASELINE_BIN").unwrap();
    let candidate = std::env::var("AUDIT_CANDIDATE_BIN").unwrap();
    let mut variants = [
        ("main", &main, false),
        ("control", &main, false),
        ("disabled", &candidate, false),
        ("enabled", &candidate, true),
        ("stalled", &candidate, true),
    ];
    for round in 0..100 {
        // Balance both run position and distance from the reference. A
        // simple rotation keeps the control next to main in cyclic order.
        if round % variants.len() == 0 {
            variants[1..].rotate_left(1);
        }
        variants.rotate_left(1);
        for (mode, binary, enabled) in &variants {
            let command = if let Ok(cpu) = std::env::var("AUDIT_SERVER_CPU") {
                let mut command = Command::new("taskset");
                command.args(["-c", &cpu, binary]);
                command
            } else {
                Command::new(binary)
            };
            let mut node = Node::launch(command, enabled.then_some("on"), &[], None).await;
            if *enabled && let Ok(cpu) = std::env::var("AUDIT_WRITER_CPU") {
                pin_writer(node.child.id(), &cpu);
            }
            let reader = if *mode == "stalled" {
                fill_pipe(&mut node).await;
                None
            } else {
                let mut pipe = node.child.stdout.take().unwrap();
                Some(std::thread::spawn(move || {
                    // Drain stdout away from the timed client when requested.
                    if let Ok(cpu) = std::env::var("AUDIT_READER_CPU") {
                        let task = std::fs::canonicalize("/proc/thread-self").unwrap();
                        pin_task(&task, cpu.parse().unwrap());
                    }
                    std::io::copy(&mut pipe, &mut std::io::sink()).unwrap()
                }))
            };
            let cases = [
                ("graphql", Case::Graphql),
                ("validation", Case::Validation),
                ("miss", Case::Miss),
                ("legacy", Case::List { modern: false }),
                ("modern", Case::List { modern: true }),
                ("rpc_error", Case::UnknownTool { modern: true }),
                ("tool_error", Case::InvalidArguments { modern: false }),
                ("denied", Case::Denied),
                ("malformed", Case::Malformed),
            ];
            for (name, case) in cases {
                let request = case.request(&node).build().unwrap();
                let mut times = Vec::with_capacity(SAMPLES);
                for i in 0..WARMUP + SAMPLES {
                    let request = request.try_clone().unwrap();
                    let start = Instant::now();
                    let result = node.client.execute(request).await;
                    let response = node.checked(result);
                    let actual = response.status();
                    let bytes = node.checked(response.bytes().await);
                    let elapsed = u64::try_from(start.elapsed().as_nanos()).unwrap();
                    case.check(actual, &bytes);
                    if i >= WARMUP {
                        times.push(elapsed);
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    let summary = latency_harness::stats::Summary::from_samples(times).unwrap();
                    println!(
                        "sample {round} {mode} {name} {} {} {} {}",
                        summary.p50, summary.p95, summary.p99, summary.p99_9
                    );
                }
                #[cfg(not(target_os = "linux"))]
                println!("raw {round} {mode} {name} {times:?}");
            }
            if *enabled {
                let drops = node.metric("mokeql_audit_dropped_total").await;
                assert_eq!(drops > 0, *mode == "stalled");
            }
            node.records().await;
            if let Some(reader) = reader {
                reader.join().unwrap();
            }
        }
    }
}
