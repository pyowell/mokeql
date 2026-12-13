//! One bounded writer per serving node. The only variable text in the
//! channel is the resolved role, stored inline in the request's report.
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;
use tracing_util::audit::{Failure, Operation, Report};

const CAPACITY: usize = 256;
const IDLE_POLL: Duration = Duration::from_millis(1);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static WRITE_FAILURES: AtomicU64 = AtomicU64::new(0);
static DRAIN_TIMEOUTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn write_prometheus(out: &mut String) {
    use std::fmt::Write as _;
    for (name, counter) in [
        ("written", &WRITTEN),
        ("dropped", &DROPPED),
        ("write_failures", &WRITE_FAILURES),
        ("drain_timeouts", &DRAIN_TIMEOUTS),
    ] {
        writeln!(out, "# TYPE mokeql_audit_{name}_total counter").unwrap();
        writeln!(
            out,
            "mokeql_audit_{name}_total {}",
            counter.load(Ordering::Relaxed)
        )
        .unwrap();
    }
}

pub(super) type Log = Arc<Queue>;

pub(super) struct Queue {
    sender: SyncSender<Event>,
    pending: Arc<AtomicU64>,
}

// The writer claims one queued event at a time. On timeout shutdown claims
// all remaining events in a single swap, even if the sink never returns.
const EXPIRED: u64 = u64::MAX;

#[derive(Clone, Copy, serde::Serialize)]
enum Endpoint {
    #[serde(rename = "/graphql")]
    Graphql,
    #[serde(rename = "/mcp")]
    Mcp,
}

pub(super) struct Event {
    report: Report,
    endpoint: Endpoint,
    request_id: u64,
    status: Option<u16>,
    overloaded: bool,
    timestamp_ms: u64,
    latency_us: u64,
}

const _: () = assert!(size_of::<Event>() <= 104 && !std::mem::needs_drop::<Event>());

impl Event {
    fn line(&self, buffer: &mut Vec<u8>) -> io::Result<()> {
        #[derive(serde::Serialize)]
        struct Line<'a> {
            timestamp_ms: u64,
            request_id: u64,
            endpoint: Endpoint,
            operation: &'static str,
            role: Option<&'a str>,
            outcome: &'static str,
            status: Option<u16>,
            latency_us: u64,
        }
        let operation = match self.report.operation {
            Some(Operation::Query) => "query",
            Some(Operation::Mutation) => "mutation",
            Some(Operation::Subscription) => "subscription",
            None if matches!(self.report.failure, Some(Failure::Tool)) => "tools/call",
            None if matches!(self.endpoint, Endpoint::Mcp) && self.report.authorized => "rpc",
            None => "unknown",
        };
        let outcome = match (self.status, self.report.failure) {
            (None, _) | (_, Some(Failure::Disconnected)) => "cancelled",
            (_, Some(Failure::InvalidUpgrade)) => "malformed",
            (Some(401 | 403), _) => "denied",
            (Some(400), _) if !self.report.authorized => "denied",
            (Some(503), _) if self.overloaded => "overloaded",
            (Some(500..), _) => "server_error",
            (_, Some(Failure::Graphql)) => "graphql_error",
            (_, Some(Failure::PersistedQueryMiss)) => "persisted_query_miss",
            (_, Some(Failure::JsonRpc)) => "json_rpc_error",
            (_, Some(Failure::Tool)) => "tool_error",
            (Some(400 | 413 | 415 | 422), _) => "malformed",
            (Some(400..), _) => "rejected",
            (Some(200), None) if self.unclassified_graphql() => "unclassified",
            _ => "success",
        };
        buffer.clear();
        serde_json::to_writer(
            &mut *buffer,
            &Line {
                timestamp_ms: self.timestamp_ms,
                request_id: self.request_id,
                endpoint: self.endpoint,
                operation,
                role: self.report.role(),
                outcome,
                status: self.status,
                latency_us: self.latency_us,
            },
        )?;
        buffer.push(b'\n');
        Ok(())
    }

    fn unclassified_graphql(&self) -> bool {
        matches!(self.endpoint, Endpoint::Graphql)
            && self.report.authorized
            && self.report.unclassified()
    }
}

/// Only live requests own a guard. Moving it to the body gives cancellation
/// and completion a single enqueue site.
pub(super) struct Guard {
    log: Log,
    started: Instant,
    event: Event,
}

impl Guard {
    pub(super) fn start(log: Option<&Log>, path: &str) -> Option<Box<Self>> {
        let log = log?;
        let endpoint = match path {
            "/graphql" => Endpoint::Graphql,
            "/mcp" => Endpoint::Mcp,
            _ => return None,
        };
        Some(Box::new(Self {
            log: Arc::clone(log),
            started: Instant::now(),
            event: Event {
                report: Report::default(),
                endpoint,
                request_id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                status: None,
                overloaded: false,
                timestamp_ms: 0,
                latency_us: 0,
            },
        }))
    }

    pub(super) fn scope<T>(&mut self, poll: impl FnOnce() -> T) -> T {
        self.event.report.scope(poll)
    }

    pub(super) fn response(&mut self, status: u16, overloaded: bool) {
        self.event.status = Some(status);
        self.event.overloaded = overloaded;
    }

    pub(super) fn cancel(&mut self) {
        self.event.status = None;
    }

    pub(super) fn early_reply(&self) -> bool {
        self.event.status == Some(200) && self.event.unclassified_graphql()
    }

    /// Plugin middleware can answer an unknown persisted id before the
    /// typed handler. Its rejection is a single, constant body. Compare
    /// only that frame before compression, without collecting or decoding.
    pub(super) fn observe_early_reply(&self, extensions: &mut axum::http::Extensions) {
        use axum::body::Body;
        use http_body_util::BodyExt as _;
        use tracing_util::audit::{self, BeforeCompression};
        fn observe(body: Body) -> Body {
            let miss = tier1_cache::persisted::Rejection::NotFound
                .body()
                .as_bytes();
            if hyper::body::Body::size_hint(&body).exact() != Some(miss.len() as u64) {
                return body;
            }
            Body::new(body.map_frame(move |frame| {
                if frame.data_ref().is_some_and(|data| data.as_ref() == miss) {
                    audit::failure(Failure::PersistedQueryMiss);
                }
                frame
            }))
        }
        if matches!(self.event.endpoint, Endpoint::Graphql) {
            extensions.insert(BeforeCompression(observe as fn(Body) -> Body));
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let event = &mut self.event;
        event.timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);
        event.latency_us = self
            .started
            .elapsed()
            .as_micros()
            .try_into()
            .unwrap_or(u64::MAX);
        let event = Event {
            report: std::mem::take(&mut event.report),
            ..*event
        };
        let pending = &self.log.pending;
        if pending
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .is_err()
            || (self.log.sender.try_send(event).is_err() && claim(pending))
        {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct Writer {
    finished: oneshot::Receiver<()>,
    pending: Arc<AtomicU64>,
}

// A second producer (the trace exporter) writes its own diagnostics to
// stdout at shutdown. A pipe can fit one more short audit line even after
// it stops reporting POLLOUT. Leave that headroom for the other producer.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Output(std::fs::File);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        use std::ffi::{c_int, c_short};
        use std::os::fd::AsRawFd as _;
        #[repr(C)]
        struct PollFd {
            fd: c_int,
            events: c_short,
            revents: c_short,
        }
        #[cfg(target_os = "linux")]
        type Count = std::ffi::c_ulong;
        #[cfg(target_os = "macos")]
        type Count = u32;
        unsafe extern "C" {
            fn poll(fds: *mut PollFd, count: Count, timeout: c_int) -> c_int;
        }
        const POLLOUT: c_short = 4;
        let mut fd = PollFd {
            fd: self.0.as_raw_fd(),
            events: POLLOUT,
            revents: 0,
        };
        // SAFETY: one initialized pollfd, with the platform's nfds_t and
        // a live descriptor, exclusively borrowed until poll returns.
        match unsafe { poll(&raw mut fd, 1, 500) } {
            -1 => Err(io::Error::last_os_error()),
            0 => Err(io::ErrorKind::TimedOut.into()),
            _ => self.0.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn claim(pending: &AtomicU64) -> bool {
    pending
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n != EXPIRED).then(|| n - 1)
        })
        .is_ok()
}

impl Writer {
    // A stalled pipe must not hold Rust's shared stdout lock during runtime
    // shutdown. Write each complete line through an independent handle.
    pub(super) fn stdout() -> io::Result<(Log, Self)> {
        #[cfg(unix)]
        let output = {
            use std::os::fd::AsFd as _;
            std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let output = Output(output);
        #[cfg(windows)]
        let output = {
            use std::os::windows::io::AsHandle as _;
            std::fs::File::from(io::stdout().as_handle().try_clone_to_owned()?)
        };
        #[cfg(not(any(unix, windows)))]
        let output = io::stdout();
        Self::start(output)
    }

    pub(super) fn start(mut sink: impl Write + Send + 'static) -> io::Result<(Log, Self)> {
        let (sender, events) = sync_channel::<Event>(CAPACITY);
        let (finished, done) = oneshot::channel();
        let pending = Arc::new(AtomicU64::new(0));
        let log = Arc::new(Queue {
            sender,
            pending: Arc::clone(&pending),
        });
        let backlog = Arc::clone(&pending);
        std::thread::Builder::new()
            .name("audit".into())
            .spawn(move || {
                let mut buffer = Vec::with_capacity(512);
                // Blocking on recv registers a waiter that the next request
                // must wake in try_send. Sleep independently only when empty.
                // A disconnected receiver still yields every buffered event.
                loop {
                    let event = match events.try_recv() {
                        Ok(event) => event,
                        Err(TryRecvError::Empty) => {
                            std::thread::sleep(IDLE_POLL);
                            continue;
                        }
                        Err(TryRecvError::Disconnected) => break,
                    };
                    if !claim(&backlog) {
                        return;
                    }
                    let result = event
                        .line(&mut buffer)
                        .and_then(|()| sink.write_all(&buffer));
                    // Never report a sink's free-form error (or retry a partial line).
                    let counter = if result.is_ok() {
                        &WRITTEN
                    } else {
                        &WRITE_FAILURES
                    };
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                let _ = finished.send(());
            })?;
        Ok((
            log,
            Self {
                finished: done,
                pending,
            },
        ))
    }

    pub(super) async fn drain(self) {
        if tokio::time::timeout(Duration::from_millis(250), self.finished)
            .await
            .is_err()
        {
            let abandoned = self.pending.swap(EXPIRED, Ordering::Relaxed);
            DROPPED.fetch_add(abandoned, Ordering::Relaxed);
            DRAIN_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    async fn protected_mcp(scope: &str) -> (axum::Router, String) {
        use axum::{Json, Router, routing::get};
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
        use serde_json::{Value, json};

        // Public Ed25519 test vector 1 from RFC 8032 §7.1, as in mcp_oauth.
        let key = URL_SAFE_NO_PAD
            .decode(concat!(
                "MFMCAQEwBQYDK2VwBCIEIJ1hsZ3v_VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9g",
                "oSMDIQDXWpgBgrEKt9VL_tPJZAc6DuFy89qmIyWvAhpo9wdRGg",
            ))
            .unwrap();
        let keys = Router::new().route(
            "/keys",
            get(|| async {
                Json(json!({"keys":[{
                    "kty":"OKP","alg":"EdDSA","crv":"Ed25519","kid":"first",
                    "x":"11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"
                }]}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, keys).await.unwrap() });

        let issuer = "https://issuer.example.org";
        let resource = "https://api.example.org/mcp";
        let mut config: Value =
            serde_json::from_str(include_str!("../../tests/mokeql_names/auth_config.json"))
                .unwrap();
        config["definition"]["mcpOAuth"] = json!({"resource":resource});
        config["definition"]["mode"]["jwt"]["issuer"] = json!(issuer);
        config["definition"]["mode"]["jwt"]["key"] =
            json!({"jwkFromUrl":"https://issuer.example.org/keys"});
        let (metadata, mut auth) = crate::resolve_metadata(
            include_str!("../../tests/mokeql_names/metadata.json"),
            &config.to_string(),
            &metadata_resolve::configuration::Configuration::default(),
        )
        .unwrap();
        // Substitute only the loopback transport after HTTPS validation.
        config["definition"]["mode"]["jwt"]["key"]["jwkFromUrl"] =
            json!(format!("http://{address}/keys"));
        auth.auth_config = serde_json::from_value(config).unwrap();
        let state = crate::build_state(
            engine_types::ExposeInternalErrors::Censor,
            auth,
            metadata,
            "x-mokeql-auth-mode".to_owned(),
            1024 * 1024,
        )
        .unwrap();
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some("first".into());
        let token = encode(
            &header,
            &json!({
                "iss":issuer, "aud":resource, "scope":scope, "sub":"secret-sub",
                "exp":jsonwebtoken::get_current_timestamp()+3600,
                "claims":{"x-mokeql-default-role":"user","x-mokeql-allowed-roles":["user","editor"]}
            }),
            &EncodingKey::from_ed_der(&key),
        )
        .unwrap();
        (crate::get_mcp_route(state, &[], 1024 * 1024), token)
    }

    #[tokio::test]
    async fn oauth_scope_denial_reports_the_resolved_role_without_claims() {
        use axum::{body::Body, http::Request};
        use serde_json::Value;
        use tower::ServiceExt as _;

        let (app, token) = protected_mcp("secret-scope").await;
        let request = Request::post("/mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("x-mokeql-role", "editor")
            .body(Body::empty())
            .unwrap();
        let (lines, received) = channel();
        let (log, writer) = Writer::start(TestSink { stall: None, lines }).unwrap();
        let response = crate::serve::Tracked {
            future: app.oneshot(request),
            audit: Guard::start(Some(&log), "/mcp"),
            in_flight: None,
            http2: false,
        }
        .await
        .unwrap();
        assert_eq!(response.status(), 403);
        assert!(
            response.headers()["www-authenticate"]
                .to_str()
                .unwrap()
                .contains("insufficient_scope")
        );
        http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap();
        drop(log);
        writer.drain().await;
        let line = String::from_utf8(received.try_recv().unwrap()).unwrap();
        assert!(!line.contains("secret") && !line.contains(&token));
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["status"], 403);
        assert_eq!(event["role"], "editor");
        assert_eq!(event["outcome"], "denied");
        assert!(received.try_recv().is_err());
    }

    fn capture_queue() -> (Log, Receiver<Event>) {
        let (sender, events) = sync_channel(1);
        let log = Arc::new(Queue {
            sender,
            pending: Arc::default(),
        });
        (log, events)
    }

    #[tokio::test]
    async fn queued_http_event_keeps_only_the_authorized_role_as_text() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt as _;

        let (app, token) = protected_mcp("mokeql:read secret-scope").await;
        let request = Request::post("/mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("cookie", "secret-cookie")
            .header("x-mokeql-role", "editor")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":"secret-id","method":"tools/call","params":{"name":"secret-tool","arguments":{"x":"secret-argument"}}}"#,
            ))
            .unwrap();
        let (log, events) = capture_queue();
        let response = crate::serve::Tracked {
            future: app.oneshot(request),
            audit: Guard::start(Some(&log), "/mcp"),
            in_flight: None,
            http2: false,
        }
        .await
        .unwrap();
        assert_eq!(response.status(), 200);
        let body = axum::body::to_bytes(Body::new(response.into_body()), 4096)
            .await
            .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["id"], "secret-id");
        assert!(reply["error"].is_object());

        // Intercept the actual HTTP event before a writer can serialize it.
        let event = events.try_recv().unwrap();
        assert!(matches!(event.endpoint, Endpoint::Mcp));
        assert_eq!(event.status, Some(200));
        assert!(event.report.authorized);
        assert_eq!(event.report.role(), Some("editor"));
        assert!(event.report.operation.is_none());
        assert!(matches!(event.report.failure, Some(Failure::JsonRpc)));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn queued_events_are_inline_and_never_truncate_a_role_into_another_identity() {
        let (log, events) = capture_queue();
        for role in [
            None,
            Some("secret\nrole"),
            Some("secret".repeat(11).as_str()),
            Some("editor"),
        ] {
            let mut guard = Guard::start(Some(&log), "/mcp").unwrap();
            guard.scope(|| tracing_util::audit::resolved_session(role));
            drop(guard);
            let queued = events.try_recv().unwrap();
            assert_eq!(queued.report.role(), role.filter(|name| *name == "editor"));
            assert!(events.try_recv().is_err());
        }
    }

    struct TestSink {
        stall: Option<(oneshot::Sender<()>, Receiver<()>)>,
        lines: std::sync::mpsc::Sender<Vec<u8>>,
    }

    impl Write for TestSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some((entered, release)) = self.stall.take() {
                entered.send(()).unwrap();
                release.recv().unwrap();
            }
            self.lines.send(buf.to_vec()).unwrap();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn disconnecting_the_last_sender_drains_a_full_burst_once() {
        let (lines, received) = channel();
        let (log, writer) = Writer::start(TestSink { stall: None, lines }).unwrap();
        for _ in 0..CAPACITY {
            drop(Guard::start(Some(&log), "/mcp"));
        }
        drop(log);
        writer.drain().await;
        let mut ids = std::collections::HashSet::new();
        for line in received.try_iter() {
            let event: serde_json::Value = serde_json::from_slice(&line).unwrap();
            assert!(ids.insert(event["request_id"].as_u64().unwrap()));
        }
        assert_eq!(ids.len(), CAPACITY);
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[tokio::test]
    async fn a_stalled_sink_cannot_extend_shutdown_or_replay_the_queue_later() {
        let (entered, stalled) = oneshot::channel();
        let (release, wait) = channel();
        let (lines, received) = channel();
        let (log, writer) = Writer::start(TestSink {
            stall: Some((entered, wait)),
            lines,
        })
        .unwrap();
        let send = || drop(Guard::start(Some(&log), "/graphql"));
        send();
        tokio::time::timeout(Duration::from_secs(2), stalled)
            .await
            .unwrap()
            .unwrap();
        let before = DROPPED.load(Ordering::Relaxed);
        for _ in 0..CAPACITY + 3 {
            send();
        }
        assert_eq!(DROPPED.load(Ordering::Relaxed) - before, 3);
        drop(log);
        tokio::time::timeout(Duration::from_secs(2), writer.drain())
            .await
            .unwrap();
        // Account for the abandoned queue even if the OS write never returns.
        assert_eq!(
            DROPPED.load(Ordering::Relaxed) - before,
            3 + CAPACITY as u64
        );
        release.send(()).unwrap();
        assert!(received.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(
            DROPPED.load(Ordering::Relaxed) - before,
            3 + CAPACITY as u64
        );
    }
}
