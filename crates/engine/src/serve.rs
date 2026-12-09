//! Serving the engine's routes over TCP ([ADR 0020], section 4): MokeQL's
//! own code, in place of `axum::serve`, which exposes none of the connection
//! settings. Each accepted connection is served as `axum::serve` served it:
//! hyper-util's connection builder, HTTP/1.1 with keep-alive and HTTP/2 with
//! prior knowledge on the same port, upgrades on (the GraphQL WebSocket),
//! the peer's address as `ConnectInfo`, and the same graceful shutdown.
//!
//! **The connection bound** (spec 02 H6). At most `max` connections are
//! open at once ([`admission::connections`]). A connection accepted past
//! the bound is not held waiting: its first request is answered with the
//! same `503` as admission control's (`Retry-After: 1`, the reason
//! `connection_bound`, the route's body), and the connection is closed. An
//! exempt path (`/health`, `/metrics`, the metadata routes) is served
//! instead, then the connection is closed, so a node can be read while it
//! refuses. A connection past the bound that sends no request in
//! [`REFUSED_CONNECTION_TIMEOUT`] is dropped.
//!
//! **The other settings** of section 4: HTTP/2 streams per connection and
//! the HTTP/2 keep-alive ping are set here. The keep-alive idle timeout
//! (120 s) and the header-read timeout (5 s) on connections under the bound
//! are not: hyper's header-read timeout also runs while a keep-alive
//! connection is idle, so 5 s of it would close every session that sends
//! less often, and hyper has no idle timeout of its own. Both need a timer
//! around the connection's reads, left for the memory work (H3).
//!
//! [ADR 0020]: ../../docs/adr/0020-session-and-cache-model-for-high-concurrency.md

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use admission::connections::{ConnectionBound, Slot};
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::response::Response;
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tower::ServiceExt as _;
use tower::util::Oneshot;

/// The connection bound per node when none is set: ADR 0020's proposal,
/// above spec 02's floor of 50,000 sessions (H2a).
pub const DEFAULT_MAX_CONNECTIONS: NonZeroUsize = NonZeroUsize::new(65_536).unwrap();
/// HTTP/2 streams open at once on one connection: bounds its share of
/// admission control's L.
pub const HTTP2_MAX_CONCURRENT_STREAMS: u32 = 100;
/// How often an HTTP/2 connection is pinged, to find dead peers behind a
/// balancer...
pub const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
/// ...and how long a ping may go unanswered before it is closed.
pub const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a connection past the bound is kept: section 4's
/// header-read timeout, for its one request and answer.
pub const REFUSED_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
/// How much of the first request's body a connection past the bound reads
/// before it is answered and closed: closing a socket with unread bytes
/// resets it, which can lose the answer.
pub const REFUSED_BODY_READ: usize = 64 * 1024;

/// Parses the connection bound setting: a whole number of at least 1.
pub fn parse_max_connections(text: &str) -> Result<NonZeroUsize, String> {
    let n: usize = text
        .trim()
        .parse()
        .map_err(|_| format!("`{text}` is not a whole number of connections"))?;
    NonZeroUsize::new(n).ok_or_else(|| {
        "0 is not allowed: it does not mean unlimited. Set the most connections the node may \
         hold open at once, at least 1 (default 65536); raise it to allow more"
            .to_owned()
    })
}

/// The node's connection bound, which `/metrics` reports.
static NODE: OnceLock<Arc<ConnectionBound>> = OnceLock::new();

/// The node's connection bound, made with `max` the first time; `/metrics`
/// reports it from then on.
pub fn node_connection_bound(max: NonZeroUsize) -> Arc<ConnectionBound> {
    Arc::clone(NODE.get_or_init(|| ConnectionBound::new(max)))
}

/// Appends the node's connection metrics to `/metrics`' text, once the
/// server has made its bound.
pub(crate) fn write_prometheus(out: &mut String) {
    if let Some(bound) = NODE.get() {
        admission::connections::render(bound, out);
    }
}

/// Serves `app` on `listener` until `shutdown` completes, then lets every
/// open connection finish (as `axum::serve(..).with_graceful_shutdown`).
pub async fn serve(
    listener: TcpListener,
    app: Router,
    bound: Arc<ConnectionBound>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let builder = builder();
    let mut refusing = builder.clone();
    refusing.http1().keep_alive(false);

    // Dropping `signal_rx` tells the accept loop and every connection to
    // shut down; the loop then waits until each has dropped its `close_rx`.
    let (signal_tx, signal_rx) = watch::channel(());
    let signal_tx = Arc::new(signal_tx);
    tokio::spawn(async move {
        shutdown.await;
        drop(signal_rx);
    });
    let (close_tx, close_rx) = watch::channel(());

    loop {
        let (stream, remote) = tokio::select! {
            accepted = accept(&listener) => match accepted {
                Some(accepted) => accepted,
                None => continue,
            },
            () = signal_tx.closed() => break,
        };
        let (signal_tx, close_rx) = (Arc::clone(&signal_tx), close_rx.clone());
        let app = app.clone();
        if let Some(slot) = bound.try_open() {
            let builder = builder.clone();
            tokio::spawn(async move {
                served(&builder, stream, app, remote, slot, &signal_tx).await;
                drop(close_rx);
            });
        } else {
            let builder = refusing.clone();
            tokio::spawn(async move {
                refused(&builder, stream, app, remote).await;
                drop(close_rx);
            });
        }
    }
    drop(close_rx);
    drop(listener);
    close_tx.closed().await;
    Ok(())
}

/// The connection settings of every connection.
fn builder() -> Builder<TokioExecutor> {
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http2()
        .timer(TokioTimer::new())
        .max_concurrent_streams(HTTP2_MAX_CONCURRENT_STREAMS)
        .keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
        .keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT);
    builder
}

/// The next connection, as `axum::serve` accepts them: a connection error
/// is skipped; any other error (too many open files) is logged and the
/// loop sleeps a second, in case connections close meanwhile.
async fn accept(listener: &TcpListener) -> Option<(TcpStream, SocketAddr)> {
    match listener.accept().await {
        Ok(accepted) => Some(accepted),
        Err(error) => {
            if !matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
            ) {
                tracing_util::add_event_on_active_span(format!("accept error: {error}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            None
        }
    }
}

/// The routes of one connection, with the peer's address as `ConnectInfo`:
/// what `axum::serve` builds with `into_make_service_with_connect_info`,
/// each request a clone of the router called once.
#[derive(Clone)]
struct Routes {
    app: Router,
    remote: SocketAddr,
}

impl Routes {
    fn route(&self, mut request: Request<Body>) -> Oneshot<Router, Request<Body>> {
        request.extensions_mut().insert(ConnectInfo(self.remote));
        self.app.clone().oneshot(request)
    }
}

impl hyper::service::Service<Request<Incoming>> for Routes {
    type Response = Response;
    type Error = Infallible;
    type Future = Oneshot<Router, Request<Body>>;

    fn call(&self, request: Request<Incoming>) -> Self::Future {
        self.route(request.map(Body::new))
    }
}

/// The routes of a connection past the bound. Its first request is read
/// (its body up to [`REFUSED_BODY_READ`], so that closing the connection
/// does not reset the answer), marked [`admission::ConnectionRefused`] and
/// routed: the admission layer answers it with the bound's `503`, inside
/// the same CORS and compression layers as every other answer, and an
/// exempt path is served. `first` is told it came.
#[derive(Clone)]
struct Refusing {
    routes: Routes,
    first: Arc<Notify>,
}

impl hyper::service::Service<Request<Incoming>> for Refusing {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn call(&self, request: Request<Incoming>) -> Self::Future {
        self.first.notify_one();
        let routes = self.routes.clone();
        Box::pin(async move {
            let (mut parts, body) = request.into_parts();
            let _ = Limited::new(body, REFUSED_BODY_READ).collect().await;
            parts.extensions.insert(admission::ConnectionRefused);
            routes
                .route(Request::from_parts(parts, Body::empty()))
                .await
        })
    }
}

/// A connection's socket with its slot: the slot is given back when the
/// socket is dropped. For a WebSocket that is when the WebSocket closes, not
/// at its `101`, when hyper hands the socket on.
struct Held {
    io: TokioIo<TcpStream>,
    _slot: Slot,
}

impl hyper::rt::Read for Held {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        hyper::rt::Read::poll_read(Pin::new(&mut self.get_mut().io), cx, buf)
    }
}

impl hyper::rt::Write for Held {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        hyper::rt::Write::poll_write(Pin::new(&mut self.get_mut().io), cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        hyper::rt::Write::poll_flush(Pin::new(&mut self.get_mut().io), cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        hyper::rt::Write::poll_shutdown(Pin::new(&mut self.get_mut().io), cx)
    }

    fn is_write_vectored(&self) -> bool {
        hyper::rt::Write::is_write_vectored(&self.io)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        hyper::rt::Write::poll_write_vectored(Pin::new(&mut self.get_mut().io), cx, bufs)
    }
}

/// A connection under the bound, served until it closes or the server shuts
/// down. Its socket holds its slot ([`Held`]).
async fn served(
    builder: &Builder<TokioExecutor>,
    stream: TcpStream,
    app: Router,
    remote: SocketAddr,
    slot: Slot,
    signal_tx: &watch::Sender<()>,
) {
    let io = Held {
        io: TokioIo::new(stream),
        _slot: slot,
    };
    let connection = builder.serve_connection_with_upgrades(io, Routes { app, remote });
    tokio::pin!(connection);
    let signal = signal_tx.closed();
    tokio::pin!(signal);
    let mut shutting_down = false;
    loop {
        tokio::select! {
            // An error here is a peer that left without a request.
            _ = connection.as_mut() => break,
            () = &mut signal, if !shutting_down => {
                shutting_down = true;
                connection.as_mut().graceful_shutdown();
            }
        }
    }
}

/// A connection past the bound: its first request answered, then closed.
/// HTTP/1.1 closes after the answer (keep-alive off in `builder`); HTTP/2 is
/// shut down gracefully once its first request has come.
async fn refused(
    builder: &Builder<TokioExecutor>,
    stream: TcpStream,
    app: Router,
    remote: SocketAddr,
) {
    let first = Arc::new(Notify::new());
    let service = Refusing {
        routes: Routes { app, remote },
        first: Arc::clone(&first),
    };
    let connection = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let deadline = tokio::time::sleep(REFUSED_CONNECTION_TIMEOUT);
    tokio::pin!(deadline);
    let mut answered = false;
    loop {
        tokio::select! {
            _ = connection.as_mut() => break,
            () = first.notified(), if !answered => {
                answered = true;
                connection.as_mut().graceful_shutdown();
            }
            () = &mut deadline => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::{get, post};
    use http_body_util::{BodyExt as _, Empty};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// Routes standing in for the engine's, behind its admission layer,
    /// which answers the requests past the bound.
    fn routes() -> Router {
        Router::new()
            .route("/graphql", post(|| async { "graphql" }))
            .route("/mcp", post(|| async { "mcp" }))
            .route("/health", get(|| async { "ok" }))
            .route(
                "/ws",
                get(|ws: WebSocketUpgrade| async move {
                    ws.on_upgrade(|mut socket| async move {
                        while socket.recv().await.is_some_and(|m| m.is_ok()) {}
                    })
                }),
            )
            .layer(crate::admission_layer())
    }

    /// A server of [`routes`] with a bound of `max`, and the bound to watch.
    async fn server(max: usize) -> (SocketAddr, Arc<ConnectionBound>) {
        server_of(max, routes()).await
    }

    async fn server_of(max: usize, app: Router) -> (SocketAddr, Arc<ConnectionBound>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let bound = ConnectionBound::new(NonZeroUsize::new(max).unwrap());
        tokio::spawn(serve(
            listener,
            app,
            Arc::clone(&bound),
            std::future::pending(),
        ));
        (address, bound)
    }

    /// Sends one HTTP/1.1 request and reads its answer's head and body,
    /// which carries its length.
    async fn exchange(stream: &mut TcpStream, method: &str, path: &str) -> String {
        let request =
            format!("{method} {path} HTTP/1.1\r\nhost: test\r\ncontent-length: 0\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
                .await
                .expect("an answer within 5 s")
                .unwrap();
            answer.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&answer).into_owned();
            if read == 0 {
                return text;
            }
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .and_then(|n| n.parse::<usize>().ok());
                if length.is_some_and(|n| body.len() >= n) {
                    return text;
                }
            }
        }
    }

    /// Whether the server closes `stream` within 5 s.
    async fn closed(stream: &mut TcpStream) -> bool {
        let mut buffer = [0; 64];
        matches!(
            tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    async fn connect(address: SocketAddr) -> TcpStream {
        TcpStream::connect(address).await.unwrap()
    }

    /// Waits until `bound` has `open` connections.
    async fn until_open(bound: &ConnectionBound, open: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while bound.open() != open {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} open, not {open}", bound.open()));
    }

    #[tokio::test]
    async fn connections_up_to_the_bound_are_served_and_kept_open() {
        let (address, bound) = server(2).await;
        let mut one = connect(address).await;
        let mut two = connect(address).await;
        for stream in [&mut one, &mut two] {
            for _ in 0..2 {
                let answer = exchange(stream, "POST", "/graphql").await;
                assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
                assert!(answer.ends_with("graphql"), "{answer}");
            }
        }
        assert_eq!((bound.open(), bound.refused()), (2, 0));
    }

    #[tokio::test]
    async fn past_the_bound_the_first_request_gets_the_503_and_the_connection_closes() {
        let (address, bound) = server(1).await;
        let mut held = connect(address).await;
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );

        let mut extra = connect(address).await;
        let answer = exchange(&mut extra, "POST", "/graphql").await;
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
        assert!(answer.contains("\r\nretry-after: 1\r\n"), "{answer}");
        assert!(
            answer.contains(&format!(
                "\r\n{}: connection_bound\r\n",
                mokeql_brand::OVERLOAD_REASON_HEADER
            )),
            "{answer}"
        );
        let body = answer.split_once("\r\n\r\n").unwrap().1;
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            body["errors"][0]["message"],
            admission::OVERLOADED_MESSAGE,
            "{body}"
        );
        assert!(closed(&mut extra).await, "the refused connection is closed");

        // `/mcp` gets its JSON-RPC error.
        let mut mcp = connect(address).await;
        let answer = exchange(&mut mcp, "POST", "/mcp").await;
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
        let body = answer.split_once("\r\n\r\n").unwrap().1;
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["error"]["code"], mcp::OVERLOADED, "{body}");

        // The held connection is untouched.
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        assert_eq!((bound.open(), bound.refused()), (1, 2));
    }

    #[tokio::test]
    async fn closing_a_connection_frees_a_slot() {
        let (address, bound) = server(1).await;
        let mut first = connect(address).await;
        assert!(
            exchange(&mut first, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        drop(first);
        until_open(&bound, 0).await;
        let mut next = connect(address).await;
        let answer = exchange(&mut next, "POST", "/graphql").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!((bound.open(), bound.refused()), (1, 0));
    }

    #[tokio::test]
    async fn an_exempt_path_past_the_bound_is_served_then_closed() {
        let (address, bound) = server(1).await;
        let mut held = connect(address).await;
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let mut health = connect(address).await;
        let answer = exchange(&mut health, "GET", "/health").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(closed(&mut health).await);
        assert_eq!((bound.open(), bound.refused()), (1, 1));
    }

    #[tokio::test]
    async fn a_refused_http2_connection_gets_the_503_then_goes_away() {
        let (address, _bound) = server(1).await;
        let mut held = connect(address).await;
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );

        let io = TokioIo::new(connect(address).await);
        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), io)
                .await
                .unwrap();
        let connection = tokio::spawn(connection);
        let request = Request::post(format!("http://{address}/graphql"))
            .body(Empty::<axum::body::Bytes>::new())
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(
            response.headers()[mokeql_brand::OVERLOAD_REASON_HEADER],
            "connection_bound"
        );
        let _ = response.into_body().collect().await;
        // Ended, with or without an error: the server sent GOAWAY and closed.
        let _ended = tokio::time::timeout(Duration::from_secs(5), connection)
            .await
            .expect("the server ends the HTTP/2 connection");
    }

    /// A WebSocket holds its connection's slot after its `101`, until it
    /// closes.
    #[tokio::test]
    async fn a_websocket_holds_its_slot_until_it_closes() {
        let (address, bound) = server(1).await;
        let mut socket = connect(address).await;
        socket
            .write_all(
                b"GET /ws HTTP/1.1\r\nhost: test\r\nconnection: upgrade\r\nupgrade: websocket\r\n\
                  sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            )
            .await
            .unwrap();
        let mut head = Vec::new();
        let mut buffer = [0; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0, "closed before the 101");
            head.extend_from_slice(&buffer[..read]);
        }
        assert!(
            head.starts_with(b"HTTP/1.1 101"),
            "{}",
            String::from_utf8_lossy(&head)
        );
        // hyper has handed the socket on; the slot stays taken.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(bound.open(), 1);
        let mut extra = connect(address).await;
        assert!(
            exchange(&mut extra, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 503")
        );
        drop(socket);
        until_open(&bound, 0).await;
    }

    /// The bound's `503` passes the CORS layer, as admission's does.
    #[tokio::test]
    async fn the_503_past_the_bound_carries_the_cors_headers() {
        let app = routes().layer(tower_http::cors::CorsLayer::permissive());
        let (address, _bound) = server_of(1, app).await;
        let mut held = connect(address).await;
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let mut extra = connect(address).await;
        extra
            .write_all(
                b"POST /graphql HTTP/1.1\r\nhost: test\r\norigin: http://example.test\r\n\
                  content-length: 0\r\n\r\n",
            )
            .await
            .unwrap();
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(5), extra.read_to_string(&mut answer))
            .await
            .expect("answered and closed within 5 s")
            .unwrap();
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
        assert!(
            answer.contains("access-control-allow-origin: *"),
            "{answer}"
        );
    }

    /// A refused request with a body is answered, not reset.
    #[tokio::test]
    async fn a_refused_request_with_a_body_gets_its_503() {
        let (address, _bound) = server(1).await;
        let mut held = connect(address).await;
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let mut extra = connect(address).await;
        let body = "x".repeat(32 * 1024);
        let request = format!(
            "POST /graphql HTTP/1.1\r\nhost: test\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        extra.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(5), extra.read_to_string(&mut answer))
            .await
            .expect("answered and closed within 5 s")
            .unwrap();
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    }

    #[test]
    fn zero_is_rejected_and_a_bound_of_one_or_more_is_read() {
        assert_eq!(parse_max_connections("65536"), Ok(DEFAULT_MAX_CONNECTIONS));
        assert_eq!(parse_max_connections("1").map(NonZeroUsize::get), Ok(1));
        let zero = parse_max_connections("0").unwrap_err();
        assert!(zero.contains("does not mean unlimited"), "{zero}");
        assert!(parse_max_connections("-1").is_err());
        assert!(parse_max_connections("many").is_err());
    }
}
