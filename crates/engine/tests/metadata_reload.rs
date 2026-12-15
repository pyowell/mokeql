//! Exercise the running HTTP binary. Only the operator's files and signals
//! change between requests.
#![cfg(unix)]

#[path = "release/approval.rs"]
mod approval;

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{Request, Response, StatusCode};
use axum::{Json, Router, extract::ConnectInfo, routing::post};
use futures_util::{SinkExt as _, StreamExt as _};
use http_body_util::BodyExt as _;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, protocol::frame::coding::CloseCode,
};
use tokio_tungstenite::{WebSocketStream, client_async};

#[cfg(target_os = "linux")]
mod in_process;

const WAIT: Duration = Duration::from_secs(15);
const VERSION: &str = "2026-07-28";

// The two models use the same collection. The connector's peer port makes
// reuse of the engine's HTTP pool observable through a normal response.
#[derive(Default)]
struct Gate {
    hold: AtomicBool,
    entered: Notify,
    release: Notify,
    writing: Notify,
    commit: Notify,
    written: AtomicBool,
    target: std::sync::OnceLock<String>,
}

async fn connector(graph: &mut Value) -> Arc<Gate> {
    let gate = Arc::<Gate>::default();
    let control = Arc::clone(&gate);
    let write = Arc::clone(&gate);
    let app = Router::new()
        .route(
            "/query",
            post(
                move |ConnectInfo(peer): ConnectInfo<SocketAddr>,
                      uri: axum::http::Uri,
                      Json(query): Json<Value>| {
                    let control = Arc::clone(&control);
                    async move {
                        if let Some(target) = control.target.get() {
                            assert_eq!(uri.to_string(), *target);
                        }
                        let written = control.written.load(Ordering::Acquire);
                        if control.hold.swap(false, Ordering::Relaxed) {
                            control.entered.notify_one();
                            control.release.notified().await;
                        }
                        let mut row = json!({});
                        for alias in query["query"]["fields"].as_object().unwrap().keys() {
                            row[alias] = if written {
                                json!("updated")
                            } else {
                                json!(peer.port().to_string())
                            };
                        }
                        Json(json!([{"rows":[row]}]))
                    }
                },
            ),
        )
        .route(
            "/mutation",
            post(move || {
                let write = Arc::clone(&write);
                async move {
                    write.writing.notify_one();
                    write.commit.notified().await;
                    write.written.store(true, Ordering::Release);
                    Json(json!({"operation_results":[{"type":"procedure","result":"ok"}]}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("infrastructure failure binding test connector");
    let addr = listener.local_addr().unwrap();
    graph["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
        json!(format!("http://{addr}"));
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    gate
}

fn graph() -> Value {
    serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap()
}

fn configure(graph: &mut Value, definition: &Value) {
    graph["supergraph"] = json!({"objects":[{
        "kind":"McpConfig", "version":"v1", "definition":definition
    }]});
}

struct Engine {
    child: Arc<Mutex<Child>>,
    pid: Pid,
    files: tempfile::TempDir,
    address: SocketAddr,
}

fn check_signal(exit: ExitStatus) {
    if let Some(signal) = exit.signal() {
        panic!("infrastructure failure: server process ended on signal {signal}");
    }
}

impl Drop for Engine {
    #[allow(clippy::print_stderr)]
    fn drop(&mut self) {
        // A process death can surface first as an HTTP transport error.
        // Diagnose it before sending our own cleanup signal.
        let mut child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exit = if let Ok(Some(exit)) = child.try_wait() {
            exit
        } else {
            let killed = child.kill().is_ok();
            let Ok(exit) = child.wait() else { return };
            if killed && exit.signal() == Some(Signal::KILL.as_raw()) {
                return;
            }
            exit
        };
        drop(child);
        if !std::thread::panicking() {
            check_signal(exit);
        } else if let Some(signal) = exit.signal() {
            eprintln!("infrastructure failure: server process ended on signal {signal}");
        }
    }
}

fn noauth(role: &str) -> Value {
    json!({"version":"v3","definition":{"mode":{
        "noAuth":{"role":role,"sessionVariables":{}}
    }}})
}

#[tokio::test]
async fn a_signal_discovered_only_at_teardown_fails_as_infrastructure() {
    let engine = Engine::start(&graph(), "editor").await;
    engine.signal(Signal::KILL);
    let status = engine.child.lock().unwrap().wait().unwrap();
    assert_eq!(status.signal(), Some(Signal::KILL.as_raw()));
    let panic = std::panic::catch_unwind(|| drop(engine)).expect_err("unreported signal");
    let message = panic.downcast_ref::<String>().unwrap();
    assert_eq!(
        *message,
        format!(
            "infrastructure failure: server process ended on signal {}",
            Signal::KILL.as_raw()
        )
    );
}

impl Engine {
    async fn start(metadata: &Value, role: &str) -> Self {
        Self::with_auth(metadata, &noauth(role)).await
    }

    async fn with_auth(metadata: &Value, auth: &Value) -> Self {
        Self::launch(Command::new(env!("CARGO_BIN_EXE_mokeql")), metadata, auth)
            .await
            .0
    }

    async fn launch(command: Command, metadata: &Value, auth: &Value) -> (Self, Duration) {
        Self::launch_with_log(command, metadata, auth, None, &[]).await
    }

    async fn launch_with_log(
        mut command: Command,
        metadata: &Value,
        auth: &Value,
        stderr: Option<Stdio>,
        env: &[(&str, &str)],
    ) -> (Self, Duration) {
        let files = tempfile::tempdir().expect("infrastructure failure creating engine directory");
        let dir = files.path();
        fs::write(dir.join("metadata.json"), metadata.to_string())
            .expect("infrastructure failure updating fixture files");
        fs::write(dir.join("auth.json"), auth.to_string())
            .expect("infrastructure failure updating fixture files");
        let address = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("infrastructure failure reserving a listener port")
            .local_addr()
            .unwrap();
        let start = Instant::now();
        let child = command
            .env_clear()
            .envs(env.iter().copied())
            .current_dir(dir)
            .args(["--host", "127.0.0.1", "--port", &address.port().to_string()])
            .args([
                "--authn-config-path",
                "auth.json",
                "--metadata-path",
                "metadata.json",
            ])
            .stdout(Stdio::null())
            .stderr(stderr.unwrap_or_else(|| {
                fs::File::create(dir.join("log"))
                    .expect("infrastructure failure creating diagnostic log")
                    .into()
            }))
            .spawn()
            .expect("infrastructure failure launching engine");
        let engine = Self {
            pid: Pid::from_child(&child),
            child: Arc::new(Mutex::new(child)),
            files,
            address,
        };
        loop {
            engine.running();
            if TcpStream::connect(address).await.is_ok() {
                return (engine, start.elapsed());
            }
            assert!(start.elapsed() < WAIT, "listener did not start");
            sleep(Duration::from_millis(5)).await;
        }
    }

    fn status(&self) -> Option<ExitStatus> {
        let exit = self.child.lock().unwrap().try_wait().unwrap()?;
        check_signal(exit);
        Some(exit)
    }

    fn running(&self) {
        if let Some(exit) = self.status() {
            panic!("engine exited with {exit}, {}", self.log());
        }
    }

    fn log(&self) -> String {
        match fs::read_to_string(self.files.path().join("log")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => panic!("infrastructure failure reading diagnostic log: {e}"),
        }
    }

    fn signal(&self, signal: Signal) {
        kill_process(self.pid, signal).unwrap();
    }

    async fn stopped(&mut self) {
        let start = Instant::now();
        loop {
            if let Some(exit) = self.status() {
                assert!(exit.success(), "engine exited with {exit}, {}", self.log());
                return;
            }
            assert!(start.elapsed() < WAIT, "shutdown timed out");
            sleep(Duration::from_millis(5)).await;
        }
    }

    // The writer can open only once a worker has opened the old inode.
    // Replace the path while that worker is still waiting for EOF.
    #[cfg(target_os = "linux")]
    async fn hold_read(&mut self) -> fs::File {
        use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
        let path = self.files.path().join("metadata.json");
        fs::remove_file(&path).expect("infrastructure failure updating fixture files");
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR)
            .expect("infrastructure failure updating fixture files");
        self.signal(Signal::HUP);
        let start = Instant::now();
        loop {
            match open(&path, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
                Ok(fd) => return fd.into(),
                Err(rustix::io::Errno::NXIO) => {
                    self.running();
                    assert!(start.elapsed() < WAIT, "no reader");
                    sleep(Duration::from_millis(2)).await;
                }
                Err(e) => panic!("opening pipe: {e}"),
            }
        }
    }

    fn replace(&self, bytes: impl AsRef<[u8]>) {
        let dir = self.files.path();
        let next = dir.join("candidate");
        fs::write(&next, bytes).expect("infrastructure failure updating fixture files");
        fs::rename(next, dir.join("metadata.json"))
            .expect("infrastructure failure updating fixture files");
    }

    async fn reload(&self, graph: &Value, generation: u64) {
        self.replace(graph.to_string());
        self.publish(generation).await;
    }

    async fn publish(&self, generation: u64) {
        self.signal(Signal::HUP);
        self.wait_for(&format!("published metadata generation {generation} "), 1)
            .await;
    }

    async fn wait_for(&self, expected: &str, count: usize) {
        let start = Instant::now();
        while self.log().matches(expected).count() < count {
            self.running();
            assert!(
                start.elapsed() < WAIT,
                "expected {expected}, {}",
                self.log()
            );
            sleep(Duration::from_millis(2)).await;
        }
    }

    async fn metrics(&self) -> String {
        reqwest::get(format!("http://{}/metrics", self.address))
            .await
            .inspect_err(|_| self.running())
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    async fn metric(&self, name: &str) -> u64 {
        self.metrics()
            .await
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(' ')?;
                (key == name).then(|| value.parse().unwrap())
            })
            .unwrap_or_else(|| panic!("missing {name}"))
    }

    // A single unreplaceable HTTP/1.1 socket. A reconnect cannot mask a
    // generation held by a parked connection or listener downtime.
    async fn connect(&self) -> Http {
        let stream = check_transport(&self.child, TcpStream::connect(self.address).await);
        let (send, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        Http {
            stream: send,
            child: Arc::clone(&self.child),
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "metadata_reload/traffic.rs"]
mod traffic;

#[tokio::test]
async fn result_cache_role_labels_follow_startup_options_across_sighup() {
    let mut graph = graph();
    let _gate = connector(&mut graph).await;
    graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind":"CachePolicy", "version":"v1",
            "definition":{"target":{"model":"Notes"},"ttl":"30s","mode":"always"}
        }));
    for (env, flag, labels) in [
        (None, None, false),
        (Some("on"), None, true),
        (Some("on"), Some("off"), false),
        (Some("off"), Some("on"), true),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mokeql"));
        if let Some(value) = flag {
            command.args(["--metrics-role-labels", value]);
        }
        let vars = env.map(|value| ("MOKEQL_METRICS_ROLE_LABELS", value));
        let (engine, _) =
            Engine::launch_with_log(command, &graph, &noauth("editor"), None, vars.as_slice())
                .await;
        let mut socket = engine.connect().await;
        for generation in 1..=2 {
            if generation == 2 {
                engine.reload(&graph, generation).await;
            }
            for status in ["miss", "hit", "hit"] {
                let reply = answer(&mut socket, call("query_notes")).await;
                assert_eq!(
                    reply["result"]["_meta"]["cache"]["status"], status,
                    "{reply}"
                );
            }
            let metrics = engine.metrics().await;
            let samples = if labels {
                &[(",role=\"editor\"", 2, 1), (",role=\"user\"", 0, 0)][..]
            } else {
                assert!(!metrics.contains("role="), "{metrics}");
                &[("", 2, 1)][..]
            };
            for (role, hits, misses) in samples {
                for (event, count) in [("hit", hits), ("miss", misses)] {
                    let expected = format!(
                        r#"mokeql_result_cache_total{{model="default.Notes"{role},event="{event}"}} {count}"#
                    );
                    assert!(
                        metrics.lines().any(|line| line == expected),
                        "{expected} missing from {metrics}"
                    );
                }
                let eviction = format!(
                    r#"mokeql_result_cache_evictions_total{{model="default.Notes"{role},cause="size"}} 0"#
                );
                assert!(metrics.lines().any(|line| line == eviction), "{metrics}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "on-demand mixed traffic, memory and idle-worker measurements"]
async fn mixed_http_reload() {
    traffic::mixed().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "spec 02 presets, needs the release stock engine"]
async fn reload_under_load_500_models_10_roles() {
    use synthetic_supergraph::Permissions;
    let mut measurements = Vec::new();
    for permissions in [Permissions::Light, Permissions::Heavy] {
        measurements.push(traffic::preset(permissions).await);
    }
    for (permissions, observed, limit) in measurements {
        assert!(
            observed.iter().all(|&t| t <= limit),
            "{permissions} HUP through observed publication {observed:?}, limit {limit} us"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "on-demand 20 round main, candidate and same-binary comparison"]
async fn compare_request_paths() {
    traffic::compare().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_burst_during_one_build_produces_one_successor_and_shutdown_cancels_publication() {
    let initial = graph();
    let mut engine = Engine::start(&initial, "editor").await;
    let mut socket = engine.connect().await;
    let before = tools(&mut socket).await;
    let writer = engine.hold_read().await;
    let mut latest = initial.clone();
    configure(&mut latest, &json!({"compactThreshold":1}));
    engine.replace(latest.to_string());
    for _ in 0..16 {
        engine.signal(Signal::HUP);
        assert_eq!(tools(&mut socket).await, before);
    }
    serde_json::to_writer(writer, &initial).unwrap();
    engine.wait_for("published metadata generation 3 ", 1).await;
    assert_eq!(tools(&mut socket).await.1[0]["name"], "list_models");
    for generation in 4..=12 {
        engine.reload(&initial, generation).await;
        assert_eq!(tools(&mut socket).await, before);
        assert_eq!(
            engine.metric("mokeql_metadata_generation").await,
            generation
        );
    }
    let writer = engine.hold_read().await;
    engine.signal(Signal::TERM);
    timeout(WAIT, async {
        while !socket.stream.is_closed() {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    serde_json::to_writer(writer, &latest).unwrap();
    engine.stopped().await;
    assert_eq!(
        engine
            .log()
            .matches("published metadata generation")
            .count(),
        11
    );
}

#[tokio::test]
async fn a_cached_token_is_checked_under_the_new_metadata_flags() {
    let mut graph = graph();
    let key = "reload-fixture";
    let auth = json!({"version":"v4","definition":{"mode":{"jwt":{
        "claimsConfig":{"namespace":{"claimsFormat":"Json","location":"/claims"}},
        "tokenLocation":{"type":"BearerAuthorization"},
        "key":{"fixed":{"algorithm":"HS256","key":{"value":key}}}
    }}}});
    let engine = Engine::with_auth(&graph, &auth).await;
    let mut socket = engine.connect().await;
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({
            "exp":4_102_444_800_u64, "aud":"different",
            "claims":{"x-mokeql-default-role":"editor","x-mokeql-allowed-roles":["editor"]}
        }),
        &jsonwebtoken::EncodingKey::from_secret(key.as_bytes()),
    )
    .unwrap();
    let request = || {
        let mut request = graphql("{ __typename }");
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        request
    };
    let success = answer(&mut socket, request()).await;
    assert!(success["data"]["__typename"].is_string(), "{success}");
    assert_eq!(answer(&mut socket, request()).await, success);
    fs::remove_file(engine.files.path().join("auth.json"))
        .expect("infrastructure failure updating fixture files");
    let lenient = graph.clone();
    graph["flags"] = json!({
        "require_jwt_audience_validation_if_aud_claim_present":true,
        "disallow_invalid_headers_in_auth_config":true
    });
    let strict = Engine::with_auth(&graph, &auth).await;
    let control = strict.connect().await.request(request()).await;
    assert_eq!(control.status(), StatusCode::BAD_REQUEST);
    engine.reload(&graph, 2).await;
    // Wait for the old cache to retire. A configured primary JWT mode
    // must already have a prepared cache before the first new token.
    timeout(WAIT, async {
        while engine.metric(authn_jwt::metrics::ENTRIES).await != 0 {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        engine.metric(authn_jwt::metrics::MAX_BYTES).await,
        strict.metric(authn_jwt::metrics::MAX_BYTES).await
    );
    let denied = socket.request(request()).await;
    assert_eq!(denied.status(), control.status());
    assert_eq!(denied.body(), control.body());

    // Retired WebSockets can keep a policy live over many publications.
    // Returning to the exact same policy must not multiply its cache.
    engine.reload(&lenient, 3).await;
    let mut live = upgrade(&engine).await;
    let ack = exchange(
        &mut live,
        json!({"type":"connection_init",
        "payload":{"headers":{"authorization":format!("Bearer {token}")}}}),
    )
    .await;
    assert_eq!(ack["type"], "connection_ack", "{ack}");
    engine.reload(&graph, 4).await;
    assert_eq!(socket.request(request()).await.body(), control.body());
    engine.reload(&lenient, 5).await;
    assert_eq!(answer(&mut socket, request()).await, success);
    let capacity = strict.metric(authn_jwt::metrics::MAX_BYTES).await;
    timeout(Duration::from_secs(2), async {
        while engine.metric(authn_jwt::metrics::MAX_BYTES).await != capacity {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("duplicate caches for one live policy");
    assert_eq!(
        exchange(&mut live, json!({"type":"ping"})).await["type"],
        "pong"
    );
}

// Keep the old policy alive with a WebSocket. A policy that comes back
// after another policy fetched keys must not reinstate the old JWKS.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn returning_to_a_policy_refreshes_its_remote_key_set() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::sync::atomic::AtomicUsize;
    let fetches = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&fetches);
    let keys = in_process::serve(Router::new().route(
        "/keys",
        axum::routing::get(move || async move {
            seen.fetch_add(1, Ordering::SeqCst);
            Json(json!({"keys":[]}))
        }),
    ))
    .await;
    let mut graph = graph();
    let auth = json!({"version":"v4","definition":{
        "mode":noauth("editor")["definition"]["mode"],
        "alternativeModes":[{"identifier":"remote","config":{"jwt":{
            "claimsConfig":{"namespace":{"claimsFormat":"Json","location":"/claims"}},
            "tokenLocation":{"type":"BearerAuthorization"},
            "key":{"jwkFromUrl":format!("http://{keys}/keys")}
        }}}]
    }});
    let engine = Engine::with_auth(&graph, &auth).await;
    let mut live = upgrade(&engine).await;
    init(&mut live).await;
    let mut socket = engine.connect().await;
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"absent"}"#);
    for n in 1..=3 {
        if n > 1 {
            graph["flags"] = json!({"allow_switching_role_in_jwt_auth": n == 2});
            engine.reload(&graph, n).await;
        }
        let mut request = graphql("{ __typename }");
        request
            .headers_mut()
            .insert("x-mokeql-auth-mode", "remote".parse().unwrap());
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {header}.e30.AA").parse().unwrap(),
        );
        // An unknown kid is an internal key lookup error in ordinary JWT mode.
        assert_eq!(
            socket.request(request).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(fetches.load(Ordering::SeqCst), usize::try_from(n).unwrap());
    }
    assert_eq!(
        exchange(&mut live, json!({"type":"ping"})).await["type"],
        "pong"
    );
}

#[tokio::test]
async fn a_new_strictness_flag_validates_the_frozen_auth_config() {
    let mut graph = graph();
    let auth = json!({"version":"v3","definition":{"mode":{"webhook":{
        "method":"GET","url":{"value":"http://127.0.0.1:1"},
        "customHeadersConfig":{"headers":{"forward":["invalid header"]}}
    }}}});
    let engine = Engine::with_auth(&graph, &auth).await;
    graph["flags"] = json!({"disallow_invalid_headers_in_auth_config":true});
    engine.replace(graph.to_string());
    engine.signal(Signal::HUP);
    engine.wait_for("metadata reload failed", 1).await;
    assert_eq!(
        engine.metric("mokeql_metadata_generation").await,
        1,
        "{}",
        engine.log()
    );
    assert_eq!(
        engine.metric("mokeql_metadata_reload_failures_total").await,
        1
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_stalled_diagnostic_reader_cannot_block_reload_or_retry() {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use std::io::Write as _;

    let (_reader, mut writer) =
        std::io::pipe().expect("infrastructure failure creating diagnostic pipe");
    let flags = fcntl_getfl(&writer).unwrap();
    fcntl_setfl(&writer, flags | OFlags::NONBLOCK).unwrap();
    loop {
        match writer.write(&[0; 4096]) {
            Ok(_) => (),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) => panic!("cannot fill diagnostic pipe: {err}"),
        }
    }
    fcntl_setfl(&writer, flags).unwrap();
    let graph = graph();
    let (engine, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &graph,
        &noauth("editor"),
        Some(writer.into()),
        &[],
    )
    .await;
    check_retry_without_logs(&engine, &graph).await;
}

#[tokio::test]
async fn a_closed_diagnostic_pipe_does_not_stop_serving_or_retry() {
    let graph = graph();
    let (engine, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &graph,
        &noauth("editor"),
        Some(Stdio::piped()),
        &[],
    )
    .await;
    drop(engine.child.lock().unwrap().stderr.take().unwrap());
    check_retry_without_logs(&engine, &graph).await;
}

#[tokio::test]
async fn strict_headers_do_not_repeat_legacy_provider_warnings() {
    let mut graph = graph();
    let mut auth = noauth("editor");
    auth["version"] = json!("v2");
    let engine = Engine::with_auth(&graph, &auth).await;
    let offset = engine.log().len();
    graph["flags"] = json!({"disallow_invalid_headers_in_auth_config":true});
    engine.reload(&graph, 2).await;
    assert!(!engine.log()[offset..].contains("deprecated"));
}

async fn check_retry_without_logs(engine: &Engine, graph: &Value) {
    timeout(WAIT, async {
        let mut socket = engine.connect().await;
        let before = tools(&mut socket).await;
        for (bytes, metric, expected) in [
            ("{".to_owned(), "mokeql_metadata_reload_failures_total", 1),
            (graph.to_string(), "mokeql_metadata_generation", 2),
        ] {
            engine.replace(bytes);
            engine.signal(Signal::HUP);
            while engine.metric(metric).await != expected {
                sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(tools(&mut socket).await, before);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_unused_connector_is_validated_exactly_as_at_startup() {
    let mut graph = graph();
    let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
    let mut spare = objects[0].clone();
    spare["definition"]["name"] = json!("spare");
    spare["definition"]["url"]["singleUrl"]["value"] = json!("unconfigured");
    objects.push(spare);
    let engine = Engine::start(&graph, "editor").await;
    configure(&mut graph, &json!({"compactThreshold":1}));
    engine.reload(&graph, 2).await;
    assert_eq!(
        tools(&mut engine.connect().await).await.1[0]["name"],
        "list_models"
    );
}

#[tokio::test]
async fn reload_warns_about_obsolete_session_variables_without_printing_names() {
    let mut graph = graph();
    let engine = Engine::start(&graph, "editor").await;
    let name = format!("{}private-marker", mokeql_brand::UPSTREAM_NAME_PREFIX);
    graph["subgraphs"][0]["objects"][5]["definition"]["permissions"][0]["input"] =
        json!({"fieldPresets":[{"field":"id","value":{"sessionVariable":name}}]});
    engine.reload(&graph, 2).await;
    let log = engine.log();
    assert!(
        log.contains("obsolete session variable"),
        "no warning on reload"
    );
    assert!(!log.contains("private-marker"));
}

#[tokio::test]
async fn changed_flags_do_not_reprint_sensitive_provider_warnings() {
    let mut graph = graph();
    let auth = json!({"version":"v3","definition":{"mode":{"webhook":{
        "method":"GET","url":{"value":"http://127.0.0.1:1"},
        "customHeadersConfig":{"headers":{"forward":[],"additional":{"x-mokeql-test":"PrivateMarker\n"}}}
    }}}});
    let engine = Engine::with_auth(&graph, &auth).await;
    // Startup's diagnostic adapter is unchanged. Inspect only the reload.
    let offset = engine.log().len();
    graph["flags"] = json!({"allow_switching_role_in_jwt_auth":true});
    engine.reload(&graph, 2).await;
    assert!(!engine.log()[offset..].contains("PrivateMarker"));
}

#[tokio::test]
async fn rejected_candidates_are_sanitized_and_retried() {
    let mut graph = graph();
    let engine = Engine::start(&graph, "editor").await;
    let mut socket = engine.connect().await;
    let initial = tools(&mut socket).await;
    let mut invalid = graph.clone();
    invalid["subgraphs"][0]["objects"][3]["definition"]["objectType"] = json!("PrivateMarker");
    let mut bad_config = graph.clone();
    configure(&mut bad_config, &json!({"roles":{"PrivateMarker":{}}}));
    for (i, bytes) in [
        Some(invalid.to_string()),
        Some(bad_config.to_string()),
        Some("{PrivateMarker".to_owned()),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(bytes) = bytes {
            engine.replace(bytes);
        } else {
            fs::remove_file(engine.files.path().join("metadata.json"))
                .expect("infrastructure failure updating fixture files");
        }
        engine.signal(Signal::HUP);
        engine.wait_for("metadata reload failed", i + 1).await;
        assert!(
            !engine.log().contains("PrivateMarker"),
            "diagnostic exposed input"
        );
        assert_eq!(tools(&mut socket).await, initial);
        assert_eq!(
            engine.metric("mokeql_metadata_reload_failures_total").await,
            (i + 1) as u64
        );
        assert_eq!(engine.metric("mokeql_metadata_generation").await, 1);
    }
    configure(&mut graph, &json!({"compactThreshold":1}));
    engine.reload(&graph, 2).await;
    assert_eq!(tools(&mut socket).await.1[0]["name"], "list_models");
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 2);
    assert_eq!(
        engine.metric("mokeql_metadata_reload_failures_total").await,
        4
    );
}

fn rpc(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": VERSION,
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params})
}

fn mcp(method: &str, params: Value) -> Request<Body> {
    let mut req = Request::post("/mcp")
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", VERSION)
        .header("mcp-method", method);
    if let Some(name) = params["name"].as_str() {
        req = req.header("mcp-name", name);
    }
    req.body(Body::from(rpc(method, params).to_string()))
        .unwrap()
}

fn post_json(path: &str, body: &Value) -> Request<Body> {
    Request::post(path)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn graphql(query: &str) -> Request<Body> {
    post_json("/graphql", &json!({"query":query}))
}

fn call(tool: &str) -> Request<Body> {
    mcp(
        "tools/call",
        json!({"name":tool, "arguments":{"fields":["id"],"limit":5}}),
    )
}

// Keep the child available to classify transport errors, even when a
// request runs in a spawned task with its own connection.
struct Client<T> {
    stream: T,
    child: Arc<Mutex<Child>>,
}

fn check_transport<R, E: std::fmt::Debug>(child: &Mutex<Child>, result: Result<R, E>) -> R {
    result.unwrap_or_else(|error| {
        // EOF can reach the client just before a signal exit is waitable.
        // Wait for classification only on failure. Never retry the request.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(100) {
            let status = child.lock().unwrap().try_wait().unwrap();
            if let Some(exit) = status {
                check_signal(exit);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("transport failure: {error:?}");
    })
}

type Http = Client<http1::SendRequest<Body>>;

impl Http {
    async fn timed(&mut self, request: Request<Body>) -> (Response<Bytes>, Duration) {
        let start = Instant::now();
        let result = self.stream.send_request(request).await;
        let (parts, body) = check_transport(&self.child, result).into_parts();
        let bytes = check_transport(&self.child, body.collect().await).to_bytes();
        let elapsed = start.elapsed();
        (Response::from_parts(parts, bytes), elapsed)
    }

    async fn request(&mut self, request: Request<Body>) -> Response<Bytes> {
        self.timed(request).await.0
    }
}

async fn answer(socket: &mut Http, req: Request<Body>) -> Value {
    let response = socket.request(req).await;
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(response.body()).unwrap()
}

fn get(path: &str) -> Request<Body> {
    Request::get(path)
        .header("host", "localhost")
        .body(Body::empty())
        .unwrap()
}

fn schema() -> Request<Body> {
    get("/v1/jsonapi/__schema")
}

fn revoke(graph: &mut Value) {
    graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .retain(|item| {
            item["kind"] != "ModelPermissions" || item["definition"]["modelName"] != "Articles"
        });
}

const ARTICLES: &str = "{ articles { id } }";
const NOTES: &str = "{ notes { id } }";

#[tokio::test]
async fn a_write_finishing_on_a_retired_generation_invalidates_new_read_flights() {
    timeout(WAIT, async {
        let mut graph = graph();
        let gate = connector(&mut graph).await;
        let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
        objects[0]["definition"]["schema"]["schema"]["procedures"] = json!([{
            "name":"change", "arguments":{},
            "result_type":{"type":"nullable","underlying_type":{"type":"named","name":"String"}}
        }]);
        objects.push(json!({"kind":"Command","version":"v1","definition":{
            "name":"change","arguments":[],"outputType":"String",
            "source":{"dataConnectorName":"db","dataConnectorCommand":{"procedure":"change"}},
            "graphql":{"rootFieldName":"change","rootFieldKind":"Mutation"}
        }}));
        objects.push(
            json!({"kind":"CommandPermissions","version":"v1","definition":{
                "commandName":"change","permissions":[{"role":"editor","allowExecution":true}]
            }}),
        );
        let engine = Engine::start(&graph, "editor").await;
        let mut writer = engine.connect().await;
        let mutation =
            tokio::spawn(async move { answer(&mut writer, graphql("mutation { change }")).await });
        gate.writing.notified().await;
        configure(&mut graph, &json!({"compactThreshold":1}));
        engine.reload(&graph, 2).await;
        gate.hold.store(true, Ordering::Relaxed);
        let mut reader = engine.connect().await;
        let stale = tokio::spawn(async move { answer(&mut reader, graphql(NOTES)).await });
        gate.entered.notified().await;
        gate.commit.notify_one();
        let changed = mutation.await.unwrap();
        assert_eq!(changed["data"]["change"], "ok", "{changed}");
        let mut client = engine.connect().await;
        let fresh = tokio::select! {
            reply = answer(&mut client, graphql(NOTES)) => reply,
            () = async {
                while engine.metric("mokeql_ndc_flights_joined_total").await == 0 {
                    sleep(Duration::from_millis(5)).await;
                }
            } => panic!("read after the write joined a pre-write flight"),
        };
        assert_eq!(fresh["data"]["notes"][0]["id"], "updated");
        gate.release.notify_one();
        assert_ne!(stale.await.unwrap()["data"]["notes"][0]["id"], "updated");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn read_flights_keep_the_wire_target_and_node_counters_across_generations() {
    timeout(WAIT, async {
        let mut graph = graph();
        let gate = connector(&mut graph).await;
        gate.target.set("/query?tenant=1".to_owned()).unwrap();
        let url = &mut graph["subgraphs"][0]["objects"][0]["definition"]["url"];
        let base = url["singleUrl"]["value"].as_str().unwrap().to_owned();
        // An operator-supplied fragment may resemble a generation marker.
        url["singleUrl"]["value"] = json!(format!("{base}?tenant=1#mokeql-0:2:"));
        let engine = Engine::start(&graph, "editor").await;
        let mut first = engine.connect().await;
        gate.hold.store(true, Ordering::Relaxed);
        let old = tokio::spawn(async move { answer(&mut first, graphql(NOTES)).await });
        gate.entered.notified().await;
        assert_eq!(engine.metric("mokeql_ndc_flights_led_total").await, 1);
        graph["subgraphs"][0]["objects"][0]["definition"]["url"] = json!({
            "readWriteUrls":{"read":{"value":format!("{base}?tenant=1")},"write":{"value":base}}
        });
        engine.reload(&graph, 2).await;
        let next = answer(&mut engine.connect().await, graphql(NOTES)).await;
        assert!(next["data"]["notes"][0]["id"].is_string(), "{next}");
        assert_eq!(engine.metric("mokeql_ndc_flights_led_total").await, 2);
        assert_eq!(engine.metric("mokeql_ndc_flights_joined_total").await, 0);
        gate.release.notify_one();
        assert_ne!(old.await.unwrap(), next);
    })
    .await
    .unwrap();
}

type Socket = Client<WebSocketStream<TcpStream>>;

fn upgrade(engine: &Engine) -> impl Future<Output = Socket> + Send + 'static {
    let handshake = timed_upgrade(engine);
    async move { handshake.await.0 }
}

fn timed_upgrade(engine: &Engine) -> impl Future<Output = (Socket, Duration)> + Send + 'static {
    let address = engine.address;
    let child = Arc::clone(&engine.child);
    async move {
        let mut request = format!("ws://{address}/graphql")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "sec-websocket-protocol",
            "graphql-transport-ws".parse().unwrap(),
        );
        let stream = check_transport(&child, TcpStream::connect(address).await);
        stream
            .set_nodelay(true)
            .expect("infrastructure failure configuring client socket");
        let start = Instant::now();
        let result = client_async(request, stream).await;
        let elapsed = start.elapsed();
        let (stream, _) = check_transport(&child, result);
        (Socket { stream, child }, elapsed)
    }
}

impl Socket {
    async fn message(&mut self) -> Message {
        let next = self.stream.next().await;
        check_transport(
            &self.child,
            check_transport(&self.child, next.ok_or("unexpected end of WebSocket")),
        )
    }
}

async fn exchange(socket: &mut Socket, request: Value) -> Value {
    let sent = socket.stream.send(Message::text(request.to_string())).await;
    check_transport(&socket.child, sent);
    loop {
        let message = socket.message().await;
        let value: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        if !matches!(value["type"].as_str(), Some("complete" | "ping")) {
            return value;
        }
    }
}

async fn init(socket: &mut Socket) {
    let ack = exchange(socket, json!({"type":"connection_init"})).await;
    assert_eq!(ack["type"], "connection_ack", "{ack}");
}

async fn close_code(socket: &mut Socket) -> CloseCode {
    loop {
        if let Message::Close(Some(frame)) = socket.message().await {
            return frame.code;
        }
    }
}

async fn queued_upgrade() -> (
    Engine,
    Arc<Gate>,
    tokio::task::JoinHandle<Value>,
    tokio::task::JoinHandle<Socket>,
) {
    let mut graph = graph();
    let gate = connector(&mut graph).await;
    let mut command = Command::new(env!("CARGO_BIN_EXE_mokeql"));
    command.args([
        "--max-in-flight",
        "1",
        "--max-queued",
        "1",
        "--max-queue-wait-ms",
        "15000",
    ]);
    let (engine, _) = Engine::launch(command, &graph, &noauth("editor")).await;
    let mut held = engine.connect().await;
    gate.hold.store(true, Ordering::Relaxed);
    let holder = tokio::spawn(async move { answer(&mut held, graphql(ARTICLES)).await });
    gate.entered.notified().await;
    let handshake = tokio::spawn(upgrade(&engine));
    while engine.metric("mokeql_admission_waiting").await != 1 {
        tokio::task::yield_now().await;
    }
    revoke(&mut graph);
    engine.reload(&graph, 2).await;
    (engine, gate, holder, handshake)
}

#[tokio::test]
async fn shutdown_reaches_an_upgrade_still_waiting_for_admission() {
    timeout(WAIT, async {
        let (mut engine, gate, holder, handshake) = queued_upgrade().await;
        let mut idle = engine.connect().await;
        let health = idle.request(get("/health")).await;
        assert_eq!(health.status(), StatusCode::OK);
        engine.signal(Signal::TERM);
        loop {
            let closing = idle.request(get("/health")).await;
            if closing.status() == StatusCode::SERVICE_UNAVAILABLE {
                break;
            }
            assert_eq!(closing.status(), StatusCode::OK);
            sleep(Duration::from_millis(2)).await;
        }
        gate.release.notify_one();
        assert!(holder.await.unwrap()["data"]["articles"].is_array());
        let mut old = handshake.await.unwrap();
        assert_eq!(close_code(&mut old).await, CloseCode::Restart);
        engine.stopped().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn websocket_connection_init_rejects_a_client_principal() {
    let engine = Engine::start(&graph(), "editor").await;
    init(&mut upgrade(&engine).await).await;
    let mut socket = upgrade(&engine).await;
    let request = json!({"type":"connection_init","payload":{
        "headers":{"x-mokeql-principal":"spoof"}
    }});
    let sent = socket.stream.send(Message::text(request.to_string())).await;
    check_transport(&socket.child, sent);
    let message = timeout(WAIT, socket.message()).await.unwrap();
    let Message::Close(Some(frame)) = message else {
        panic!("expected a forbidden close, got {message:?}");
    };
    assert_eq!(frame.code, CloseCode::from(4403));
}

#[tokio::test]
async fn websocket_handshakes_pin_permissions_and_shutdown_reaches_both_generations() {
    timeout(WAIT, async {
        let (mut engine, gate, holder, handshake) = queued_upgrade().await;
        // A new request still sees the single occupied permit and full queue.
        let mut check = engine.connect().await;
        let shed = check.request(graphql(NOTES)).await;
        assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
        gate.release.notify_one();
        assert!(holder.await.unwrap()["data"]["articles"].is_array());
        // The selected upgrade registers only after publication, yet still
        // has its original permissions and participates in shutdown.
        let mut old = handshake.await.unwrap();
        init(&mut old).await;
        let query = json!({"type":"subscribe","id":"one","payload":{"query":ARTICLES}});
        let allowed = exchange(&mut old, query.clone()).await;
        assert!(
            allowed["payload"]["data"]["articles"][0]["id"].is_string(),
            "{allowed}"
        );
        let mut new = upgrade(&engine).await;
        init(&mut new).await;
        let denied = exchange(&mut new, query).await;
        assert_eq!(denied["type"], "error", "{denied}");
        engine.signal(Signal::TERM);
        assert_eq!(close_code(&mut old).await, CloseCode::Restart);
        assert_eq!(close_code(&mut new).await, CloseCode::Restart);
        engine.stopped().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "real 60 second WebSocket drain window"]
async fn websocket_drain_sends_a_normal_close_only_to_the_retired_generation() {
    let mut graph = graph();
    let engine = Engine::start(&graph, "editor").await;
    let mut old = upgrade(&engine).await;
    init(&mut old).await;
    revoke(&mut graph);
    let start = Instant::now();
    engine.reload(&graph, 2).await;
    let mut new = upgrade(&engine).await;
    init(&mut new).await;
    let code = timeout(Duration::from_secs(65), close_code(&mut old))
        .await
        .unwrap();
    assert_eq!(code, CloseCode::Normal);
    assert!(start.elapsed() >= Duration::from_secs(60));
    let pong = timeout(WAIT, exchange(&mut new, json!({"type":"ping"})))
        .await
        .unwrap();
    assert_eq!(pong["type"], "pong", "{pong}");
}

#[tokio::test]
async fn revocation_and_schema_changes_apply_to_warm_requests_but_not_in_flight_work() {
    timeout(WAIT, async {
        let mut graph = graph();
        let gate = connector(&mut graph).await;
        let engine = Engine::start(&graph, "editor").await;
        let mut socket = engine.connect().await;
        let mut held = engine.connect().await;
        let extension = json!({"persistedQuery":{"version":1,
            "sha256Hash": tier1_cache::persisted::Digest::of(ARTICLES).to_hex()}});
        let by_id = || post_json("/graphql", &json!({"extensions":extension}));
        let explain = || post_json("/v1/explain", &json!({"query":ARTICLES}));
        let path = "/v1/rest/default/Articles";
        let initial = answer(&mut socket, graphql(ARTICLES)).await;
        let rows = &initial["data"]["articles"];
        assert!(rows[0]["id"].is_string(), "{initial}");
        let register = post_json("/graphql", &json!({"query":ARTICLES, "extensions":extension}));
        assert_eq!(answer(&mut socket, register).await, initial);
        assert_eq!(answer(&mut socket, by_id()).await, initial);
        let allowed = answer(&mut socket, call("query_articles")).await;
        assert_eq!(allowed["result"]["structuredContent"]["rows"], *rows, "{allowed}");
        assert!(answer(&mut socket, explain()).await["explain"].is_object());
        assert!(answer(&mut socket, schema()).await["paths"][path].is_object());
        let articles = answer(&mut socket, get(path)).await;
        assert!(articles["data"][0].is_object(), "{articles}");

        gate.hold.store(true, Ordering::Relaxed);
        let old_request = by_id();
        let old = tokio::spawn(async move { answer(&mut held, old_request).await });
        gate.entered.notified().await;
        revoke(&mut graph);
        engine.reload(&graph, 2).await;
        let new = answer(&mut socket, by_id()).await;
        assert_eq!(new["errors"][0]["message"], "PersistedQueryNotFound", "{new}");
        assert!(answer(&mut socket, graphql(ARTICLES)).await["errors"].is_array());
        assert_eq!(answer(&mut socket, call("query_articles")).await["error"]["code"], -32602);
        assert!(answer(&mut socket, explain()).await["errors"].is_array());
        let paths = answer(&mut socket, schema()).await;
        assert!(paths["paths"][path].is_null(), "{paths}");
        assert!(paths["paths"]["/v1/rest/default/Notes"].is_object());
        let denied = socket.request(get(path)).await;
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        assert!(answer(&mut engine.connect().await, graphql(ARTICLES)).await["errors"].is_array());
        // The same NDC bytes on the new generation cannot join the old flight.
        let next = answer(&mut socket, graphql(NOTES)).await;
        let port = &next["data"]["notes"][0]["id"];
        assert!(port.is_string() && *port != rows[0]["id"], "{next}");
        gate.release.notify_one();
        assert_eq!(old.await.unwrap(), initial);

        graph["subgraphs"][0]["objects"][3]["definition"]["graphql"]["selectMany"]["queryRootField"] = json!("renamed");
        engine.reload(&graph, 3).await;
        assert!(answer(&mut socket, graphql(NOTES)).await["errors"].is_array());
        let renamed = answer(&mut socket, graphql("{ renamed { id } }")).await;
        let reused = &renamed["data"]["renamed"][0]["id"];
        assert!(*reused == rows[0]["id"] || reused == port, "{renamed}");
        let warm = answer(&mut socket, call("query_notes")).await;
        assert!(warm["result"]["structuredContent"]["rows"].is_array(), "{warm}");
        configure(&mut graph, &json!({"limits":{"defaultRowLimit":1,"maxRowLimit":2}}));
        engine.reload(&graph, 4).await;
        let denied = answer(&mut socket, call("query_notes")).await;
        assert_eq!(denied["result"]["isError"], true, "{denied}");
        assert!(denied.to_string().contains("maximum of 2"));
    }).await.expect("a request failed to finish across the swap");
}

async fn tools(socket: &mut Http) -> (String, Value) {
    let response = socket.request(mcp("tools/list", json!({}))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let reply: Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(reply["result"]["ttlMs"], 60_000, "{reply}");
    (etag, reply["result"]["tools"].clone())
}

#[tokio::test]
async fn mcp_config_alone_changes_discovery_on_the_same_socket() {
    timeout(WAIT, async {
        let mut graph = graph();
        let engine = Engine::start(&graph, "editor").await;
        let mut socket = engine.connect().await;
        let (before, list) = tools(&mut socket).await;
        assert_eq!(list.as_array().unwrap().len(), 2);
        fs::remove_file(engine.files.path().join("auth.json"))
            .expect("infrastructure failure updating fixture files");
        configure(
            &mut graph,
            &json!({"exposure":{"exclude":["default:Articles"]}}),
        );
        engine.reload(&graph, 2).await;
        let (after, list) = tools(&mut socket).await;
        assert_ne!(before, after);
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["name"], "query_notes");
        assert_eq!(tools(&mut engine.connect().await).await, (after, list));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rejected_write_grant_keeps_the_last_valid_catalog() {
    let mut graph = graph();
    let engine = Engine::start(&graph, "editor").await;
    let mut socket = engine.connect().await;
    configure(
        &mut graph,
        &json!({"compactThreshold":0, "roles":{"editor":{"writeProcedures":[]}}}),
    );
    engine.reload(&graph, 2).await;
    let before = tools(&mut socket).await;
    assert_eq!(before.1[0]["name"], "list_models");

    configure(
        &mut graph,
        &json!({"roles":{"editor":{"writeProcedures":[{
            "command":"default:PrivateMarker", "touches":["default:Notes"]
        }]}}}),
    );
    engine.replace(graph.to_string());
    engine.signal(Signal::HUP);
    engine.wait_for("metadata reload failed", 1).await;
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 2);
    assert_eq!(tools(&mut socket).await, before);
    let log = engine.log();
    assert!(!log.contains("PrivateMarker"));
    assert!(log.contains("writeProcedures") && log.contains("unknown command"));
    configure(
        &mut graph,
        &json!({"roles":{"editor":{"writeProcedures":null}}}),
    );
    engine.replace(graph.to_string());
    engine.signal(Signal::HUP);
    engine.wait_for("metadata reload failed", 2).await;
    assert!(engine.log().contains("McpConfig syntax"));
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 2);
    assert_eq!(tools(&mut socket).await, before);
}

#[path = "entitlements/fixture.rs"]
#[allow(dead_code)]
mod entitlement_fixture;

#[tokio::test]
async fn entitlement_reload_rebuilds_the_file_with_equal_flags_and_keeps_the_last_good_generation()
{
    let initial = graph();
    let mut configured = initial.clone();
    configured["supergraph"] = json!({"objects":[{
        "kind":"EntitlementProvider", "version":"v1", "definition":{
            "name":"memberships", "key":"principal.userId",
            "source":{"file":{"path":"access.json"}},
            "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}]
        }
    }]});
    let auth = entitlement_fixture::jwt_config(true);
    let (engine, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &initial,
        &auth,
        None,
        &[("UNSTABLE_FEATURES", "entitlement-sources")],
    )
    .await;
    let file = engine.files.path().join("access.json");
    let mut socket = engine.connect().await;
    let request = || {
        let mut request = graphql("{ __typename }");
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", entitlement_fixture::token(1))
                .parse()
                .unwrap(),
        );
        request
    };
    assert_eq!(socket.request(request()).await.status(), 200);
    let list = || {
        let mut discovery = mcp("tools/list", json!({}));
        discovery.headers_mut().insert(
            "authorization",
            request().headers()["authorization"].clone(),
        );
        discovery
    };
    let before = socket.request(list()).await;
    assert_eq!(before.status(), 200);
    fs::write(&file, "{}").unwrap();
    engine.reload(&configured, 2).await;
    assert_eq!(socket.request(request()).await.status(), 403);
    assert_eq!(socket.request(list()).await.status(), 403);
    fs::write(&file, r#"{"user-7":[{"region":"east"}]}"#).unwrap();
    engine.publish(3).await;
    assert_eq!(socket.request(request()).await.status(), 200);
    assert_eq!(socket.request(list()).await.body(), before.body());
    let mut ws = upgrade(&engine).await;
    let ack = exchange(
        &mut ws,
        json!({"type":"connection_init","payload":{
            "headers":{"authorization":format!("Bearer {}",entitlement_fixture::token(1))}
        }}),
    )
    .await;
    assert_eq!(ack["type"], "connection_ack");
    fs::write(&file, r#"{"private-subject":[{"region":null}]}"#).unwrap();
    engine.signal(Signal::HUP);
    engine.wait_for("metadata reload failed", 1).await;
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 3);
    assert_eq!(socket.request(request()).await.status(), 200);
    assert_eq!(socket.request(list()).await.body(), before.body());
    let query = json!({"type":"subscribe","id":"keep","payload":{"query":"{ __typename }"}});
    assert_eq!(exchange(&mut ws, query).await["type"], "next");
    fs::write(&file, "{}").unwrap();
    assert_eq!(socket.request(request()).await.status(), 200);
    engine.publish(4).await;
    assert_eq!(
        timeout(WAIT, close_code(&mut ws)).await.unwrap(),
        CloseCode::Normal
    );
    assert_eq!(socket.request(request()).await.status(), 403);
    assert_eq!(socket.request(list()).await.status(), 403);
    fs::write(&file, r#"{"private-subject":[{"region":null}]}"#).unwrap();
    engine.signal(Signal::HUP);
    engine.wait_for("metadata reload failed", 2).await;
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 4);
    assert_eq!(socket.request(request()).await.status(), 403);
    assert!(!engine.log().contains("private-subject"));
    engine.reload(&initial, 5).await;
    assert_eq!(socket.request(request()).await.status(), 200);
    assert_eq!(socket.request(list()).await.body(), before.body());
}

#[tokio::test]
async fn entitlement_api_reload_rejects_unsafe_changes_without_disclosing_input() {
    let mut input = graph();
    let (engine, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &input,
        &entitlement_fixture::jwt_config(true),
        None,
        &[
            ("OTHER_TEST_TOKEN", "synthetic-other"),
            ("MOKEQL_TEST_TOKEN", "synthetic-api"),
        ],
    )
    .await;
    input["supergraph"] = json!({"objects":[{"kind":"EntitlementProvider","version":"v1","definition":{
        "name":"regions","key":"principal.userId","source":{"api":{
            "url":"https://provider.invalid/",
            "bearerToken":{"valueFromEnv":"OTHER_TEST_TOKEN"}
        }},
        "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}]
    }}]});
    let api = "/supergraph/objects/0/definition/source/api";
    engine.replace(input.to_string());
    engine.signal(Signal::HUP);
    engine
        .wait_for("valueFromEnv must start with MOKEQL_", 1)
        .await;
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 1);

    let source = input.pointer_mut(api).unwrap();
    source["bearerToken"]["valueFromEnv"] = json!("MOKEQL_TEST_TOKEN");
    source["url"] = json!("https://10.0.0.1/");
    for (i, setting) in [json!(false), json!("true")].into_iter().enumerate() {
        input.pointer_mut(api).unwrap()["allowPrivateAddresses"] = setting;
        engine.replace(input.to_string());
        engine.signal(Signal::HUP);
        engine.wait_for("metadata reload failed", i + 2).await;
        assert_eq!(engine.metric("mokeql_metadata_generation").await, 1);
    }
    input.pointer_mut(api).unwrap()["allowPrivateAddresses"] = json!(true);
    engine.reload(&input, 2).await;
    for private in [
        "OTHER_TEST_TOKEN",
        "MOKEQL_TEST_TOKEN",
        "synthetic-other",
        "synthetic-api",
        "provider.invalid",
        "10.0.0.1",
    ] {
        assert!(!engine.log().contains(private));
    }
}

#[tokio::test]
async fn entitlement_metadata_enables_the_cache_without_a_flag() {
    let mut input = graph();
    let engine = Engine::with_auth(&input, &entitlement_fixture::jwt_config(true)).await;
    // Two provider-free generations may still have live sockets when
    // the first provider is published. Both must leave the grace period.
    let mut oldest = upgrade(&engine).await;
    let init = json!({"type":"connection_init","payload":{
        "headers":{"authorization":format!("Bearer {}",entitlement_fixture::token(1))}
    }});
    assert_eq!(
        exchange(&mut oldest, init.clone()).await["type"],
        "connection_ack"
    );
    engine.reload(&input, 2).await;
    let mut previous = upgrade(&engine).await;
    assert_eq!(
        exchange(&mut previous, init).await["type"],
        "connection_ack"
    );
    fs::write(engine.files.path().join("access.json"), "{}").unwrap();
    input["supergraph"] = json!({"objects":[{"kind":"EntitlementProvider","version":"v1","definition":{
        "name":"regions","key":"principal.userId","source":{"file":{"path":"access.json"}},
        "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}]
    }}]});
    engine.reload(&input, 3).await;
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 3);
    assert_eq!(
        engine.metric("mokeql_metadata_reload_failures_total").await,
        0
    );
    assert_eq!(engine.metric("mokeql_entitlement_entries").await, 0);
    for ws in [&mut previous, &mut oldest] {
        assert_eq!(
            timeout(WAIT, close_code(ws)).await.unwrap(),
            CloseCode::Normal
        );
    }
}

async fn subscription_fixture() -> (Engine, Value, Arc<Gate>) {
    let mut input = graph();
    let gate = connector(&mut input).await;
    let config: Value = serde_json::from_str(include_str!(
        "execute/subscriptions/introspection/metadata.json"
    ))
    .unwrap();
    input["supergraph"] = config["supergraph"].clone();
    for object in input["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if object["kind"] == "Model" && object["definition"]["name"] == "Notes" {
            object["definition"]["graphql"]["selectMany"]["subscription"] =
                json!({"rootField":"watchNotes","pollingIntervalMs":20});
        } else if object["kind"] == "ModelPermissions"
            && object["definition"]["modelName"] == "Notes"
        {
            object["definition"]["permissions"][0]["select"]["allowSubscriptions"] = json!(true);
        }
    }
    let engine = Engine::with_auth(&input, &entitlement_fixture::jwt_config(true)).await;
    fs::write(
        engine.files.path().join("access.json"),
        r#"{"user-7":[{"region":"east"}]}"#,
    )
    .unwrap();
    input["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind":"EntitlementProvider","version":"v1","definition":{
                "name":"regions","key":"principal.userId","source":{"file":{"path":"access.json"}},
                "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}]
            }
        }));
    (engine, input, gate)
}

fn configure_access_audit(input: &mut Value) -> (tempfile::NamedTempFile, tempfile::NamedTempFile) {
    let log = tempfile::NamedTempFile::new().unwrap();
    let checkpoint = tempfile::NamedTempFile::new().unwrap();
    let provider = input["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|object| object["kind"] == "EntitlementProvider")
        .unwrap();
    provider["definition"]["accessAudit"] =
        json!({"journal":log.path(),"checkpoint":checkpoint.path()});
    (log, checkpoint)
}

#[tokio::test]
async fn access_audit_commits_one_record_per_subscription_poll() {
    timeout(WAIT, async {
        let (engine, mut input, gate) = subscription_fixture().await;
        let (log, checkpoint) = configure_access_audit(&mut input);
        engine.reload(&input, 2).await;
        let mut ws = upgrade(&engine).await;
        let ack = exchange(
            &mut ws,
            json!({"type":"connection_init","payload":{
                "headers":{"authorization":format!("Bearer {}",entitlement_fixture::token(1))}
            }}),
        )
        .await;
        assert_eq!(ack["type"], "connection_ack");
        gate.hold.store(true, Ordering::Relaxed);
        ws.stream
            .send(Message::text(
                json!({"type":"subscribe","id":"one","payload":{
                    "query":"subscription { watchNotes { id } }"
                }})
                .to_string(),
            ))
            .await
            .unwrap();
        for poll in 1..=3 {
            // Freeze each fetch after its recheck, before even an unchanged row returns.
            gate.entered.notified().await;
            let records: Vec<Value> = fs::read_to_string(log.path())
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            assert_eq!(records.len(), 2 + poll);
            assert_eq!(
                checkpoint.as_file().metadata().unwrap().len(),
                records.len() as u64 * 32
            );
            assert_eq!(records[0]["models"], json!([]));
            assert_eq!(records[0]["outcome"], "fill");
            for record in &records[1..] {
                assert_eq!(record["models"], json!(["default:Notes"]));
                assert_eq!(record["outcome"], "hit");
            }
            gate.hold.store(true, Ordering::Relaxed);
            gate.release.notify_one();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn subscription_polls_reuse_the_grants_until_the_generation_retires() {
    timeout(WAIT, async {
        let (engine, input, _connector) = subscription_fixture().await;
        engine.reload(&input, 2).await;
        let mut ws = upgrade(&engine).await;
        let ack = exchange(
            &mut ws,
            json!({"type":"connection_init","payload":{
                "headers":{"authorization":format!("Bearer {}",entitlement_fixture::token(1))}
            }}),
        )
        .await;
        assert_eq!(ack["type"], "connection_ack");
        let first = exchange(
            &mut ws,
            json!({"type":"subscribe","id":"one","payload":{
                "query":"subscription { watchNotes { id } }"
            }}),
        )
        .await;
        assert_eq!(first["type"], "next", "{first}");
        while engine.metric("mokeql_entitlement_hits_total").await < 4 {
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(engine.metric("mokeql_entitlement_fills_total").await, 1);
        engine.publish(3).await;
        let code = close_code(&mut ws).await;
        // A poll observing retirement may send Forbidden before the drain.
        assert!(code == CloseCode::Normal || code == CloseCode::from(4403));
        assert_eq!(engine.metric("mokeql_entitlement_entries").await, 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn access_audit_tracks_publication_and_failed_reload_keeps_the_writer() {
    let engine = Engine::with_auth(&graph(), &entitlement_fixture::jwt_config(true)).await;
    let mut socket = engine.connect().await;
    let discovery = || {
        let mut request = mcp("tools/list", json!({}));
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", entitlement_fixture::token(1))
                .parse()
                .unwrap(),
        );
        request
    };
    let mut input = graph();
    input["supergraph"] = json!({"objects":[{
        "kind":"EntitlementProvider","version":"v1","definition":{
            "name":"membership","key":"principal.userId","source":{"file":{"path":"access.json"}},
            "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}]
        }
    }]});
    let file = engine.files.path().join("access.json");
    fs::write(&file, r#"{"user-7":[{"region":"east"}]}"#).unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    let checkpoint = tempfile::NamedTempFile::new().unwrap();
    engine.reload(&input, 2).await;
    let before = socket.request(discovery()).await;
    assert_eq!(before.status(), 200);
    let off = input.clone();
    input["supergraph"]["objects"][0]["definition"]["accessAudit"] =
        json!({"journal":log.path(),"checkpoint":checkpoint.path()});
    engine.reload(&input, 3).await;
    assert_eq!(socket.request(discovery()).await.body(), before.body());
    let mut invalid = input.clone();
    invalid["supergraph"]["objects"][0]["definition"]["accessAudit"]["checkpoint"] =
        json!(log.path());
    engine.replace(invalid.to_string());
    engine.signal(Signal::HUP);
    engine.wait_for("metadata reload failed", 1).await;
    assert_eq!(socket.request(discovery()).await.body(), before.body());
    fs::write(&file, r#"{"user-7":[{"region":"west"}]}"#).unwrap();
    engine.replace(input.to_string());
    engine.signal(Signal::HUP);
    engine.wait_for("published metadata generation 4 ", 1).await;
    assert_eq!(socket.request(discovery()).await.body(), before.body());
    engine.reload(&off, 5).await;
    assert_eq!(socket.request(discovery()).await.body(), before.body());
    let records: Vec<Value> = fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["metadata_version"], 3);
    assert_eq!(records[1]["metadata_version"], 3);
    assert_eq!(records[2]["metadata_version"], 4);
    assert_eq!(records[0]["digest"], records[1]["digest"]);
    assert_ne!(records[0]["digest"], records[2]["digest"]);
    assert!(!json!(records).to_string().contains("west"));
}

#[tokio::test]
async fn access_audit_tags_websocket_operations_after_initialization() {
    let mut input = graph();
    let _connector = connector(&mut input).await;
    let engine = Engine::with_auth(&input, &entitlement_fixture::jwt_config(true)).await;
    fs::write(
        engine.files.path().join("access.json"),
        r#"{"user-7":[{"region":"east"}]}"#,
    )
    .unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    let checkpoint = tempfile::NamedTempFile::new().unwrap();
    input["supergraph"] = json!({"objects":[{
        "kind":"EntitlementProvider","version":"v1","definition":{
            "name":"membership","key":"principal.userId","source":{"file":{"path":"access.json"}},
            "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}],
            "accessAudit":{"journal":log.path(),"checkpoint":checkpoint.path()}
        }
    }]});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let rewrite = Router::new().route(
        "/",
        post(|| async {
            (
                StatusCode::from_u16(299).unwrap(),
                Json(json!({"query":"{ notes { id } }"})),
            )
        }),
    );
    tokio::spawn(async move { axum::serve(listener, rewrite).await.unwrap() });
    input["subgraphs"][0]["objects"].as_array_mut().unwrap().push(json!({
        "kind":"LifecyclePluginHook","version":"v1","definition":{
            "name":"rewrite","pre":"parse","url":{"value":format!("http://{address}/")},
            "config":{"request":{"headers":{},"session":{},"rawRequest":{"query":{},"variables":{}}}}
        }
    }));
    engine.reload(&input, 2).await;
    let mut ws = upgrade(&engine).await;
    let ack = exchange(
        &mut ws,
        json!({"type":"connection_init","payload":{"headers":{
            "authorization":format!("Bearer {}",entitlement_fixture::token(1))
        }}}),
    )
    .await;
    assert_eq!(ack["type"], "connection_ack");
    let answer = exchange(
        &mut ws,
        json!({"type":"subscribe","id":"one","payload":{"query":"{ __typename }"}}),
    )
    .await;
    assert_eq!(answer["type"], "next", "{answer}");
    let records: Vec<Value> = fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records[0]["models"], json!([]));
    assert_eq!(records[1]["models"], json!(["default:Notes"]));
}

#[tokio::test]
async fn access_audit_reports_only_redacted_transitions_across_reload() {
    use std::os::unix::fs::PermissionsExt as _;
    let (engine, mut input, _gate) = subscription_fixture().await;
    let (log, _checkpoint) = configure_access_audit(&mut input);
    fs::write(log.path(), b"{\"timestamp_ms\":").unwrap();
    engine.reload(&input, 2).await;
    engine
        .wait_for("discarding uncommitted access audit tail", 1)
        .await;
    let mut socket = engine.connect().await;
    let query = || {
        let mut request = post_json("/graphql", &json!({"query":"{ __typename }"}));
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", entitlement_fixture::token(1))
                .parse()
                .unwrap(),
        );
        request
    };
    fs::set_permissions(log.path(), fs::Permissions::from_mode(0o640)).unwrap();
    for _ in 0..2 {
        assert_eq!(socket.request(query()).await.status(), 403);
    }
    engine.wait_for("WARN access audit: unhealthy", 1).await;
    assert_eq!(
        engine
            .metric("mokeql_access_audit_state{state=\"unhealthy\"}")
            .await,
        1
    );
    fs::set_permissions(log.path(), fs::Permissions::from_mode(0o600)).unwrap();
    engine.reload(&input, 3).await;
    assert_eq!(socket.request(query()).await.status(), 200);
    engine.wait_for("WARN access audit: healthy", 1).await;
    assert_eq!(
        engine
            .metric("mokeql_access_audit_state{state=\"healthy\"}")
            .await,
        1
    );
    let diagnostics = engine.log();
    assert_eq!(
        diagnostics
            .lines()
            .filter(|line| line.starts_with("WARN access audit:"))
            .collect::<Vec<_>>(),
        [
            "WARN access audit: discarding uncommitted access audit tail",
            "WARN access audit: unhealthy, denying requests",
            "WARN access audit: healthy, verified append recovered",
        ]
    );
}

fn approve(dir: &std::path::Path, pin: &std::path::Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_mokeql"))
        .env_clear()
        .current_dir(dir)
        .args(["release", "diff", "metadata.json", "metadata.json"])
        .output()
        .expect("infrastructure failure launching reviewer");
    assert_eq!(
        output
            .status
            .code()
            .expect("infrastructure failure: reviewer terminated by signal"),
        0
    );
    let report = String::from_utf8(output.stdout).unwrap();
    let digest = approval::digest(&report);
    fs::write(pin, digest).unwrap();
    digest.to_owned()
}

#[tokio::test]
async fn release_approval_covers_file_only_changes_and_provider_removal() {
    let review = tempfile::tempdir().unwrap();
    let pin = review.path().join("approved");
    let initial = graph();
    fs::write(review.path().join("metadata.json"), initial.to_string()).unwrap();
    approve(review.path(), &pin);
    let (engine, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &initial,
        &entitlement_fixture::jwt_config(true),
        None,
        &[("MOKEQL_APPROVED_RELEASE_FILE", pin.to_str().unwrap())],
    )
    .await;
    let dir = engine.files.path();
    let file = dir.join("access.json");
    let mut configured = initial.clone();
    configured["supergraph"] = json!({"objects":[{
        "kind":"EntitlementProvider", "version":"v1", "definition":{
            "name":"memberships", "key":"principal.userId",
            "source":{"file":{"path":"access.json"}},
            "mapping":[{"field":"region","type":"String","sessionVariable":"x-mokeql-region"}]
        }
    }]});
    fs::write(&file, "{}").unwrap();
    engine.replace(configured.to_string());
    let digest = approve(dir, &pin);
    engine.publish(2).await;
    let mut socket = engine.connect().await;
    let request = || {
        let mut request = graphql("{ __typename }");
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", entitlement_fixture::token(1))
                .parse()
                .unwrap(),
        );
        request
    };
    assert_eq!(socket.request(request()).await.status(), 403);
    fs::write(&file, r#"{"user-7":[{"region":"private-grant"}]}"#).unwrap();
    for failures in 1..=3 {
        match failures {
            1 => (),
            2 => engine.replace(initial.to_string()),
            _ => fs::remove_file(&pin).unwrap(),
        }
        engine.signal(Signal::HUP);
        engine.wait_for("metadata reload failed", failures).await;
        assert_eq!(engine.metric("mokeql_metadata_generation").await, 2);
        assert_eq!(
            engine.metric("mokeql_metadata_reload_failures_total").await,
            failures as u64
        );
        assert_eq!(socket.request(request()).await.status(), 403);
    }
    engine.replace(configured.to_string());
    approve(dir, &pin);
    engine.publish(3).await;
    assert_eq!(socket.request(request()).await.status(), 200);
    let log = engine.log();
    assert_eq!(
        log.matches("failed during release approval").count(),
        3,
        "{log}"
    );
    assert!(
        log.lines()
            .any(|line| line.starts_with("published metadata generation 3 ")
                && line.ends_with("release approval matched")),
        "{log}"
    );
    let metrics = engine.metrics().await;
    for private in ["private-grant", "user-7", &digest, pin.to_str().unwrap()] {
        assert!(!log.contains(private));
        assert!(!metrics.contains(private));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn release_approval_checks_the_open_buffer_even_when_the_path_now_matches() {
    let review = tempfile::tempdir().unwrap();
    let pin = review.path().join("approved");
    let initial = graph();
    fs::write(review.path().join("metadata.json"), initial.to_string()).unwrap();
    approve(review.path(), &pin);
    let (mut engine, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &initial,
        &noauth("editor"),
        None,
        &[("MOKEQL_APPROVED_RELEASE_FILE", pin.to_str().unwrap())],
    )
    .await;
    let mut socket = engine.connect().await;
    let before = tools(&mut socket).await;
    let writer = engine.hold_read().await;
    engine.replace(initial.to_string());
    let mut unreviewed = initial;
    configure(&mut unreviewed, &json!({"compactThreshold":1}));
    serde_json::to_writer(writer, &unreviewed).unwrap();
    engine.wait_for("failed during release approval", 1).await;
    assert_eq!(engine.metric("mokeql_metadata_generation").await, 1);
    assert_eq!(tools(&mut socket).await, before);
    engine.publish(2).await;
}

#[tokio::test]
async fn unavailable_private_preview_leaves_public_discovery_and_metrics_alone() {
    let metadata = graph();
    let auth = noauth("user");
    let ordinary = Engine::with_auth(&metadata, &auth).await;
    let (private, _) = Engine::launch_with_log(
        Command::new(env!("CARGO_BIN_EXE_mokeql")),
        &metadata,
        &auth,
        None,
        &[("MOKEQL_PREVIEW_CONFIG", "missing-private-settings")],
    )
    .await;
    private
        .wait_for("private preview listener unavailable", 1)
        .await;
    assert!(!private.log().contains("missing-private-settings"));
    assert!(!ordinary.log().contains("preview"));
    let mut a = ordinary.connect().await;
    let mut b = private.connect().await;
    let left = a.request(mcp("tools/list", json!({}))).await;
    let right = b.request(mcp("tools/list", json!({}))).await;
    assert_eq!(left.status(), StatusCode::OK);
    assert_eq!(left.body(), right.body());
    for server in [&ordinary, &private] {
        assert!(!server.metrics().await.contains("mokeql_preview"));
    }
}
