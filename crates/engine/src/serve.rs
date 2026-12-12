//! Serving the engine's routes over TCP ([ADR 0020], section 4): MokeQL's
//! own code, in place of `axum::serve`, which exposes none of the connection
//! settings. Each accepted connection is served as `axum::serve` served it:
//! HTTP/1.1 with keep-alive and HTTP/2 with prior knowledge on the same
//! port (told apart by the first bytes, as hyper-util's connection builder
//! tells them), upgrades on (the GraphQL WebSocket), the peer's address as
//! `ConnectInfo`, and the same graceful shutdown.
//!
//! **The connection bound** (spec 02 H6). At most `max` connections are
//! open at once ([`admission::connections`]). A connection accepted past
//! the bound is not held waiting: its first request is answered with the
//! same `503` as admission control's (`Retry-After: 1`, the reason
//! `connection_bound`, the route's body), and the connection is closed. An
//! exempt path (`/metrics`, the metadata routes) is served instead, then the
//! connection is closed, so a node can be read while it refuses. `/health`
//! answers the `503` (with no body) on that connection, and on any other
//! while the node is full (#175, `routes/health.rs`). A connection past the
//! bound that sends no request in [`REFUSED_CONNECTION_TIMEOUT`] is dropped.
//!
//! **Memory per idle session** (spec 02 H3, ADR 0020 section 8). hyper
//! keeps an HTTP/1.1 connection's state (its 8 KiB read buffer, its 8 KiB
//! write buffer, its cached headers) for as long as the connection is open,
//! and its smallest read buffer is 8 KiB. So an HTTP/1.1 connection with no
//! request for [`PARK_AFTER`] is **parked**: hyper's connection is ended
//! without closing the socket, its state dropped, and the socket waits for
//! its next bytes with nothing but the task, the socket and its slot. When
//! bytes come, a new hyper connection serves them, with any bytes the old
//! one had read and not used. Parking happens only between requests: no
//! request in flight, its answer written out, none started for a whole
//! [`PARK_AFTER`]. An HTTP/2 connection keeps its state (HPACK tables,
//! streams, h2's buffers), which cannot be rebuilt; its responses send the
//! headers whose value changes with every response or every second
//! ([`NEVER_INDEXED`], `date` among them, which this file adds in place of
//! hyper) as never indexed, so its HPACK encoder table does not fill with
//! them as the connection serves more requests.
//!
//! **Timeouts** (ADR 0020 section 4). An idle connection is closed after
//! [`KEEP_ALIVE_IDLE`] with no request: HTTP/1.1 from when it was last
//! active, HTTP/2 (GOAWAY) when no stream has been open for that long. A
//! connection must send its first bytes within [`HEADER_READ_TIMEOUT`], and
//! an HTTP/1.1 request its whole head within [`HEADER_READ_TIMEOUT`] of
//! hyper starting to wait for it (so a first request has at most twice
//! that). hyper's header-read timer runs only while a hyper connection is
//! waiting for a head, which a parked connection is not, so it no longer
//! closes idle keep-alive sessions. HTTP/2 allows
//! [`HTTP2_MAX_CONCURRENT_STREAMS`] streams per connection and pings every
//! [`HTTP2_KEEP_ALIVE_INTERVAL`].
//!
//! [ADR 0020]: ../../docs/adr/0020-session-and-cache-model-for-high-concurrency.md

pub(crate) mod audit;

use std::cell::RefCell;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use admission::connections::{ConnectionBound, Slot};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::header::{DATE, HeaderName};
use axum::http::{HeaderMap, HeaderValue, Request};
use axum::response::Response;
use http_body_util::{BodyExt as _, Limited};
use hyper::body::{Body as HttpBody, Frame, Incoming, SizeHint};
use hyper::server::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use tokio::io::AsyncReadExt as _;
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
/// The keep-alive idle timeout: a connection with no request for this long
/// is closed. ADR 0020 section 4 proposed 120 s, reasoning from a session
/// that sends every 10 s; at light load a session sends far less often (one
/// request every 148 s on average at the load test's 10 % step), and the
/// longest gap the load test makes is one whole run, about 330 s (#167's
/// as-built note). This is longer than that, with margin, so a session that
/// is merely quiet keeps its connection. A parked HTTP/1.1 connection
/// holds about 1.7 KiB meanwhile.
pub const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(600);
/// ADR 0020 section 4's header-read timeout: how long a connection may take
/// to send its first bytes, and an HTTP/1.1 request its head.
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an HTTP/1.1 connection goes without a request before it is
/// parked (its hyper state dropped). It is checked once per this period,
/// so a connection is parked 1 to 2 periods after its last request, well
/// within [`HEADER_READ_TIMEOUT`], which hyper runs while it waits.
pub const PARK_AFTER: Duration = Duration::from_secs(1);
/// Response headers whose value is new in every response, or every second
/// (`date`). HTTP/2 sends them never indexed: indexed, each would take a
/// place in the connection's HPACK encoder table, seldom or never to be used
/// again, and the table would grow with the requests a connection serves up
/// to its 4 KiB bound.
pub static NEVER_INDEXED: [HeaderName; 3] = [
    HeaderName::from_static("server-timing"),
    HeaderName::from_static("traceresponse"),
    DATE,
];

/// How often an idle HTTP/2 connection is checked, in parts of
/// [`KEEP_ALIVE_IDLE`]: it is closed after this many checks in a row with no
/// stream, so 100 % to 125 % of the timeout after its last one.
const HTTP2_IDLE_CHECKS: u32 = 4;

/// The HTTP/2 connection preface, whose first bytes tell HTTP/2 from
/// HTTP/1.1.
const HTTP2_PREFACE: &[u8; PREFACE_LEN] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const PREFACE_LEN: usize = 24;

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

/// The node's connection bound, which `/metrics` reports and `/health`
/// reads ([`node_bound`]).
static NODE: OnceLock<Arc<ConnectionBound>> = OnceLock::new();

/// The node's connection bound, made with `max` the first time; `/metrics`
/// reports it and `/health` reads it from then on.
pub fn node_connection_bound(max: NonZeroUsize) -> Arc<ConnectionBound> {
    Arc::clone(NODE.get_or_init(|| ConnectionBound::new(max)))
}

/// The node's connection bound once the server has made it: what `/health`
/// and `/metrics` read.
pub(crate) fn node_bound() -> Option<&'static ConnectionBound> {
    NODE.get().map(|bound| &**bound)
}

/// Appends the node's connection metrics to `/metrics`' text, once the
/// server has made its bound.
pub(crate) fn write_prometheus(out: &mut String) {
    if let Some(bound) = node_bound() {
        admission::connections::render(bound, out);
    }
}

/// The timeouts of the connections under the bound. Tests shorten them.
#[derive(Debug, Clone, Copy)]
struct Timeouts {
    park_after: Duration,
    keep_alive_idle: Duration,
    header_read: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            park_after: PARK_AFTER,
            keep_alive_idle: KEEP_ALIVE_IDLE,
            header_read: HEADER_READ_TIMEOUT,
        }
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
    let connections = Arc::new(Connections::new(Timeouts::default()));
    serve_on(listener, app, bound, connections, shutdown).await
}

async fn serve_on(
    listener: TcpListener,
    app: Router,
    bound: Arc<ConnectionBound>,
    connections: Arc<Connections>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let (log, writer) = match std::env::var("MOKEQL_AUDIT_LOG").as_deref() {
        Ok("on") => Some(audit::Writer::stdout()?),
        Ok("off") | Err(std::env::VarError::NotPresent) => None,
        _ => {
            crate::print_warnings(vec![
                "Unrecognized MOKEQL_AUDIT_LOG setting. Expected on or off. HTTP auditing is disabled.",
            ]);
            None
        }
    }
    .unzip();
    let node = Arc::new(Node { app, log });
    let mut refusing = refusing_builder();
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
        let node = Arc::clone(&node);
        if let Some(slot) = bound.try_open() {
            let connections = Arc::clone(&connections);
            tokio::spawn(async move {
                connections
                    .serve(stream, node, remote, slot, &signal_tx)
                    .await;
                drop(close_rx);
            });
        } else {
            let builder = refusing.clone();
            tokio::spawn(async move {
                refused(&builder, stream, node, remote).await;
                drop(close_rx);
            });
        }
    }
    drop(close_rx);
    drop(listener);
    close_tx.closed().await;
    drop(node);
    if let Some(writer) = writer {
        writer.drain().await;
    }
    Ok(())
}

/// The connection settings of a connection past the bound, which hyper-util
/// serves whole: it is answered once and closed.
fn refusing_builder() -> Builder<TokioExecutor> {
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

/// Keep the writer outside reloadable state. Each connection still holds
/// only a shared pointer to the node's routes.
struct Node {
    app: Router,
    log: Option<audit::Log>,
}

/// The routes of one connection, with the peer's address as `ConnectInfo`:
/// what `axum::serve` builds with `into_make_service_with_connect_info`,
/// each request a clone of the router called once.
#[derive(Clone)]
struct Routes {
    node: Arc<Node>,
    remote: SocketAddr,
}

impl Routes {
    fn route(&self, mut request: Request<Body>) -> Oneshot<Router, Request<Body>> {
        request.extensions_mut().insert(ConnectInfo(self.remote));
        self.node.app.clone().oneshot(request)
    }
}

/// What a connection under the bound has done, as its connection task
/// reads it to tell when it is idle. Its requests may run on other tasks
/// (HTTP/2 streams), so these are atomics.
#[derive(Debug, Default)]
struct Activity {
    /// Requests started on the connection.
    started: AtomicU64,
    /// Requests whose answer has not been written out: from the service
    /// call until hyper drops the response body.
    in_flight: AtomicUsize,
    /// The socket's last write or flush did not finish: hyper still holds
    /// bytes to send.
    write_pending: AtomicBool,
    /// The connection is being parked: its socket must not be shut down
    /// when hyper's connection ends.
    parking: AtomicBool,
}

impl Activity {
    fn start(self: &Arc<Self>) -> InFlight {
        self.started.fetch_add(1, Ordering::Relaxed);
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlight(Arc::clone(self))
    }

    fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    /// No request in flight and every byte written out.
    fn idle(&self) -> bool {
        self.in_flight.load(Ordering::Relaxed) == 0 && !self.write_pending.load(Ordering::Relaxed)
    }
}

/// One request in flight, until its response body is dropped.
#[derive(Debug)]
struct InFlight(Arc<Activity>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The service of a connection under the bound: [`Routes`], with each
/// request counted in [`Activity`] until its response body is dropped.
#[derive(Clone)]
struct Served {
    routes: Routes,
    activity: Arc<Activity>,
    /// HTTP/2: responses send [`NEVER_INDEXED`] never indexed.
    http2: bool,
}

impl hyper::service::Service<Request<Incoming>> for Served {
    type Response = Response<TrackedBody>;
    type Error = Infallible;
    type Future = Tracked<Oneshot<Router, Request<Body>>>;

    fn call(&self, request: Request<Incoming>) -> Self::Future {
        let in_flight = self.activity.start();
        let audit = audit::Guard::start(self.routes.node.log.as_ref(), request.uri().path());
        let request = if let Some(guard) = &audit {
            // Observe transport errors before an extractor or plugin turns
            // an interrupted upload into an ordinary HTTP error response.
            let mut request = request;
            guard.observe_early_reply(request.extensions_mut());
            request.map(|body| {
                Body::new(body.map_err(|error| {
                    tracing_util::audit::failure(tracing_util::audit::Failure::Disconnected);
                    error
                }))
            })
        } else {
            request.map(Body::new)
        };
        Tracked {
            audit,
            future: self.routes.route(request),
            in_flight: Some(in_flight),
            http2: self.http2,
        }
    }
}

/// A route's response, its body carrying the request's [`InFlight`].
struct Tracked<F> {
    future: F,
    audit: Option<Box<audit::Guard>>,
    in_flight: Option<InFlight>,
    http2: bool,
}

impl<F> Future for Tracked<F>
where
    F: Future<Output = Result<Response, Infallible>> + Unpin,
{
    type Output = Result<Response<TrackedBody>, Infallible>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let mut poll = || Pin::new(&mut this.future).poll(cx);
        let result = match &mut this.audit {
            Some(guard) => guard.scope(poll),
            None => poll(),
        };
        let mut response = match ready!(result) {
            Ok(response) => response,
            Err(never) => match never {},
        };
        if this.http2 {
            let headers = response.headers_mut();
            // hyper's own `date` (turned off for HTTP/2 in [`Connections`])
            // would be added after this, indexed.
            if !headers.contains_key(DATE) {
                headers.insert(DATE, date_now());
            }
            never_indexed(headers);
        }
        let in_flight = this.in_flight.take();
        if let Some(guard) = &mut this.audit {
            guard.response(
                response.status().as_u16(),
                response
                    .headers()
                    .contains_key(mokeql_brand::OVERLOAD_REASON_HEADER),
            );
        }
        Poll::Ready(Ok(response.map(|body| TrackedBody {
            body,
            audit: this.audit.take(),
            _in_flight: in_flight,
        })))
    }
}

/// Marks [`NEVER_INDEXED`] in `headers` as never indexed (`sensitive`, which
/// only HPACK reads).
fn never_indexed(headers: &mut HeaderMap) {
    for name in &NEVER_INDEXED {
        if let Some(value) = headers.get_mut(name) {
            value.set_sensitive(true);
        }
    }
}

/// The `date` header's value now, made once a second on each thread, as
/// hyper makes its own.
fn date_now() -> HeaderValue {
    thread_local! {
        static NOW: RefCell<(u64, HeaderValue)> =
            const { RefCell::new((u64::MAX, HeaderValue::from_static(""))) };
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    NOW.with(|now| {
        let mut now = now.borrow_mut();
        if now.0 != secs {
            let value = HeaderValue::from_maybe_shared(Bytes::from(http_date(secs)))
                .unwrap_or_else(|_| HeaderValue::from_static(""));
            *now = (secs, value);
        }
        now.1.clone()
    })
}

/// `secs` after the Unix epoch as an HTTP date (RFC 9110's IMF-fixdate,
/// "Sun, 06 Nov 1994 08:49:37 GMT"). The civil date is Howard Hinnant's
/// `civil_from_days`, for days on or after 1970.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a weekday and a month index, below 12"
)]
fn http_date(secs: u64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = secs / 86_400;
    let time = secs % 86_400;
    let (hours, minutes, seconds) = (time / 3_600, time / 60 % 60, time % 60);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{}, {day:02} {} {year} {hours:02}:{minutes:02}:{seconds:02} GMT",
        WEEKDAYS[(days % 7) as usize],
        MONTHS[(month - 1) as usize],
    )
}

/// A response body that ends its request's [`InFlight`] when hyper drops
/// it, after its last byte.
struct TrackedBody {
    body: Body,
    audit: Option<Box<audit::Guard>>,
    _in_flight: Option<InFlight>,
}

impl Drop for TrackedBody {
    fn drop(&mut self) {
        if let Some(guard) = &mut self.audit
            && !self.body.is_end_stream()
        {
            guard.cancel();
        }
    }
}

impl HttpBody for TrackedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        let mut poll = || Pin::new(&mut this.body).poll_frame(cx);
        let result = match &mut this.audit {
            Some(guard) if guard.early_reply() => guard.scope(poll),
            _ => poll(),
        };
        match &result {
            Poll::Ready(None) => drop(self.audit.take()),
            Poll::Ready(Some(Err(_))) => {
                if let Some(guard) = &mut self.audit {
                    guard.cancel();
                }
            }
            _ => {}
        }
        result
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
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
    type Response = Response<TrackedBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

    fn call(&self, request: Request<Incoming>) -> Self::Future {
        self.first.notify_one();
        let routes = self.routes.clone();
        let mut audit = audit::Guard::start(routes.node.log.as_ref(), request.uri().path());
        Box::pin(async move {
            let (mut parts, body) = request.into_parts();
            if let Err(error) = Limited::new(body, REFUSED_BODY_READ).collect().await
                && let Some(guard) = &mut audit
                && !error.is::<http_body_util::LengthLimitError>()
            {
                guard.scope(|| {
                    tracing_util::audit::failure(tracing_util::audit::Failure::Disconnected);
                });
            }
            parts.extensions.insert(admission::ConnectionRefused);
            Tracked {
                future: routes.route(Request::from_parts(parts, Body::empty())),
                audit,
                in_flight: None,
                http2: false,
            }
            .await
        })
    }
}

/// A connection's socket with its slot: the slot is given back when the
/// socket is dropped. For a WebSocket that is when the WebSocket closes, not
/// at its `101`, when hyper hands the socket on. `prefix` holds bytes read
/// before hyper's connection (the first bytes, or what a parked one had read
/// and not used), which hyper reads first.
struct Held {
    io: TokioIo<TcpStream>,
    prefix: Bytes,
    activity: Arc<Activity>,
    _slot: Slot,
}

impl Held {
    /// Puts `unread` back before any bytes still in `prefix`.
    fn unread(&mut self, unread: Bytes) {
        if unread.is_empty() {
            return;
        }
        self.prefix = if self.prefix.is_empty() {
            unread
        } else {
            [unread.as_ref(), self.prefix.as_ref()].concat().into()
        };
    }

    fn note_write<T>(&self, polled: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        self.activity
            .write_pending
            .store(polled.is_pending(), Ordering::Relaxed);
        polled
    }
}

impl hyper::rt::Read for Held {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.prefix.is_empty() {
            let n = this.prefix.len().min(buf.remaining());
            buf.put_slice(&this.prefix.split_to(n));
            if this.prefix.is_empty() {
                // Lets go of the buffer the bytes came from.
                this.prefix = Bytes::new();
            }
            return Poll::Ready(Ok(()));
        }
        hyper::rt::Read::poll_read(Pin::new(&mut this.io), cx, buf)
    }
}

impl hyper::rt::Write for Held {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = hyper::rt::Write::poll_write(Pin::new(&mut this.io), cx, buf);
        this.note_write(polled)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = hyper::rt::Write::poll_flush(Pin::new(&mut this.io), cx);
        this.note_write(polled)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.activity.parking.load(Ordering::Relaxed) {
            // Parked, not closed: the socket is served again.
            return Poll::Ready(Ok(()));
        }
        hyper::rt::Write::poll_shutdown(Pin::new(&mut this.io), cx)
    }

    fn is_write_vectored(&self) -> bool {
        hyper::rt::Write::is_write_vectored(&self.io)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = hyper::rt::Write::poll_write_vectored(Pin::new(&mut this.io), cx, bufs);
        this.note_write(polled)
    }
}

/// Which protocol a connection's first bytes name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Http1,
    Http2,
}

/// Reads a connection's first bytes, as hyper-util's connection builder
/// does: HTTP/2 when they are its whole preface, HTTP/1.1 from the first
/// byte that differs. The bytes read go back to hyper. `None` when the peer
/// closed first.
async fn first_bytes(stream: &mut TcpStream) -> io::Result<Option<(Protocol, Bytes)>> {
    let mut buf = [0_u8; PREFACE_LEN];
    let mut filled = 0;
    loop {
        let read = stream.read(&mut buf[filled..]).await?;
        if read == 0 {
            return Ok(None);
        }
        filled += read;
        if buf[..filled] != HTTP2_PREFACE[..filled] {
            return Ok(Some((
                Protocol::Http1,
                Bytes::copy_from_slice(&buf[..filled]),
            )));
        }
        if filled == PREFACE_LEN {
            return Ok(Some((Protocol::Http2, Bytes::copy_from_slice(&buf))));
        }
    }
}

/// How the connections under the bound are served: hyper's builders, with
/// [`Timeouts`].
struct Connections {
    http1: http1::Builder,
    http2: http2::Builder<TokioExecutor>,
    timeouts: Timeouts,
    /// HTTP/1.1 connections parked so far (tests read it).
    parked: AtomicU64,
}

impl Connections {
    fn new(timeouts: Timeouts) -> Self {
        let mut http1 = http1::Builder::new();
        http1
            .timer(TokioTimer::new())
            .header_read_timeout(timeouts.header_read);
        let mut http2 = http2::Builder::new(TokioExecutor::new());
        // `date` is added by `Tracked`, never indexed.
        http2
            .auto_date_header(false)
            .timer(TokioTimer::new())
            .max_concurrent_streams(HTTP2_MAX_CONCURRENT_STREAMS)
            .keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
            .keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT);
        Self {
            http1,
            http2,
            timeouts,
            parked: AtomicU64::new(0),
        }
    }

    /// A connection under the bound, served until it closes, times out or
    /// the server shuts down. Its socket holds its slot ([`Held`]).
    async fn serve(
        &self,
        mut stream: TcpStream,
        node: Arc<Node>,
        remote: SocketAddr,
        slot: Slot,
        signal_tx: &watch::Sender<()>,
    ) {
        let signal = signal_tx.closed();
        tokio::pin!(signal);
        let first = tokio::select! {
            first = tokio::time::timeout(self.timeouts.header_read, first_bytes(&mut stream)) => first,
            () = &mut signal => return,
        };
        // Silent for too long, closed, or failed.
        let Ok(Ok(Some((protocol, prefix)))) = first else {
            return;
        };
        let activity = Arc::new(Activity::default());
        let held = Held {
            io: TokioIo::new(stream),
            prefix,
            activity: Arc::clone(&activity),
            _slot: slot,
        };
        let service = Served {
            routes: Routes { node, remote },
            activity,
            http2: protocol == Protocol::Http2,
        };
        match protocol {
            Protocol::Http1 => self.serve_http1(held, service, signal).await,
            Protocol::Http2 => self.serve_http2(held, service, signal).await,
        }
    }

    /// An HTTP/1.1 connection: served by hyper while it is busy, parked
    /// (hyper's state dropped) when it is idle, closed after
    /// [`Timeouts::keep_alive_idle`] with no request.
    async fn serve_http1<F: Future<Output = ()>>(
        &self,
        mut held: Held,
        mut service: Served,
        mut signal: Pin<&mut F>,
    ) {
        let timeouts = self.timeouts;
        let activity = Arc::clone(&held.activity);
        loop {
            if held.prefix.is_empty() {
                // Parked: no HTTP state until the next request's bytes.
                let idle = timeouts.keep_alive_idle.saturating_sub(timeouts.park_after);
                tokio::select! {
                    readable = held.io.inner().readable() => if readable.is_err() {
                        return;
                    },
                    () = tokio::time::sleep(idle) => return,
                    () = signal.as_mut() => return,
                }
            }
            activity.parking.store(false, Ordering::Relaxed);
            // Boxed, so a parked connection's task does not keep its room.
            let mut connection =
                Box::new(self.http1.serve_connection(held, service).with_upgrades());
            let tick = tokio::time::sleep(timeouts.park_after);
            tokio::pin!(tick);
            let mut started = activity.started();
            // Parked only after a request: until then hyper's connection is
            // not idle (keep-alive is decided by the first answer), and a
            // head that is still coming keeps hyper's header-read timeout.
            let mut served_any = false;
            let (mut shutting_down, mut parking) = (false, false);
            let ended = loop {
                tokio::select! {
                    ended = Pin::new(&mut *connection) => break ended,
                    () = signal.as_mut(), if !shutting_down => {
                        shutting_down = true;
                        Pin::new(&mut *connection).graceful_shutdown();
                    }
                    () = &mut tick, if !shutting_down && !parking => {
                        let now = activity.started();
                        if now == started && served_any && activity.idle() {
                            parking = true;
                            activity.parking.store(true, Ordering::Relaxed);
                            // Idle: hyper closes its side and ends without
                            // shutting the socket down ([`Held`]).
                            Pin::new(&mut *connection).graceful_shutdown();
                        } else {
                            served_any |= now != started;
                            started = now;
                            tick.as_mut().reset(tokio::time::Instant::now() + timeouts.park_after);
                        }
                    }
                }
            };
            // Closed, failed, upgraded (the socket went with the upgrade) or
            // shutting down: the connection is over.
            if !parking || shutting_down || ended.is_err() {
                return;
            }
            let Some(parts) = (*connection).into_parts() else {
                return;
            };
            self.parked.fetch_add(1, Ordering::Relaxed);
            held = parts.io;
            service = parts.service;
            // Bytes of a next request that hyper had read are served at once.
            held.unread(parts.read_buf);
        }
    }

    /// An HTTP/2 connection, served by hyper until it closes; sent GOAWAY
    /// after [`Timeouts::keep_alive_idle`] with no stream open.
    async fn serve_http2<F: Future<Output = ()>>(
        &self,
        held: Held,
        service: Served,
        mut signal: Pin<&mut F>,
    ) {
        let check = self.timeouts.keep_alive_idle / HTTP2_IDLE_CHECKS;
        let activity = Arc::clone(&held.activity);
        let mut connection = Box::pin(self.http2.serve_connection(held, service));
        let tick = tokio::time::sleep(check);
        tokio::pin!(tick);
        let mut started = activity.started();
        let mut idle_checks = 0;
        let mut shutting_down = false;
        loop {
            tokio::select! {
                _ = connection.as_mut() => return,
                () = signal.as_mut(), if !shutting_down => {
                    shutting_down = true;
                    connection.as_mut().graceful_shutdown();
                }
                () = &mut tick, if !shutting_down => {
                    let now = activity.started();
                    if now == started && activity.idle() {
                        idle_checks += 1;
                    } else {
                        idle_checks = 0;
                        started = now;
                    }
                    if idle_checks >= HTTP2_IDLE_CHECKS {
                        shutting_down = true;
                        connection.as_mut().graceful_shutdown();
                    } else {
                        tick.as_mut().reset(tokio::time::Instant::now() + check);
                    }
                }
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
    node: Arc<Node>,
    remote: SocketAddr,
) {
    let first = Arc::new(Notify::new());
    let service = Refusing {
        routes: Routes { node, remote },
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
            .route("/health", get(crate::routes::health::handle_health))
            .route("/metrics", get(|| async { "metrics" }))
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

    /// `/metrics` past the bound is served, so a full node can be read;
    /// `/health` gets the bound's `503`, with no body (#175). Each
    /// connection is closed after its answer.
    #[tokio::test]
    async fn past_the_bound_metrics_is_served_and_health_says_full_then_closed() {
        let (address, bound) = server(1).await;
        let mut held = connect(address).await;
        assert!(
            exchange(&mut held, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let mut metrics = connect(address).await;
        let answer = exchange(&mut metrics, "GET", "/metrics").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.ends_with("metrics"), "{answer}");
        assert!(closed(&mut metrics).await);

        let mut health = connect(address).await;
        let answer = exchange(&mut health, "GET", "/health").await;
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
        assert!(answer.contains("\r\nretry-after: 1\r\n"), "{answer}");
        assert!(
            answer.contains(&format!(
                "\r\n{}: connection_bound\r\n",
                mokeql_brand::OVERLOAD_REASON_HEADER
            )),
            "{answer}"
        );
        assert!(answer.ends_with("\r\n\r\n"), "no body: {answer}");
        assert!(closed(&mut health).await);
        assert_eq!((bound.open(), bound.refused()), (1, 2));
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

    /// Timeouts short enough for a test, in milliseconds.
    fn short(park_after: u64, keep_alive_idle: u64, header_read: u64) -> Timeouts {
        Timeouts {
            park_after: Duration::from_millis(park_after),
            keep_alive_idle: Duration::from_millis(keep_alive_idle),
            header_read: Duration::from_millis(header_read),
        }
    }

    /// A server of [`routes`] with `timeouts`, a bound of 16, and what to
    /// watch: the bound and the connections' parks.
    async fn server_with(
        timeouts: Timeouts,
    ) -> (SocketAddr, Arc<ConnectionBound>, Arc<Connections>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let bound = ConnectionBound::new(NonZeroUsize::new(16).unwrap());
        let connections = Arc::new(Connections::new(timeouts));
        tokio::spawn(serve_on(
            listener,
            routes(),
            Arc::clone(&bound),
            Arc::clone(&connections),
            std::future::pending(),
        ));
        (address, bound, connections)
    }

    /// Waits until `connections` have been parked `parked` times.
    async fn until_parked(connections: &Connections, parked: u64) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while connections.parked.load(Ordering::Relaxed) < parked {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "parked {} times, not {parked}",
                connections.parked.load(Ordering::Relaxed)
            )
        });
    }

    /// An idle HTTP/1.1 connection is parked, and its next request is
    /// served on the same connection, kept alive.
    #[tokio::test]
    async fn an_idle_http1_connection_is_parked_then_served_again() {
        let (address, bound, connections) = server_with(short(50, 10_000, 1_000)).await;
        let mut stream = connect(address).await;
        for parks in 1..=3 {
            let answer = exchange(&mut stream, "POST", "/graphql").await;
            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
            assert!(answer.ends_with("graphql"), "{answer}");
            assert!(
                !answer.to_ascii_lowercase().contains("connection: close"),
                "{answer}"
            );
            until_parked(&connections, parks).await;
        }
        assert_eq!(bound.open(), 1);
    }

    /// A request whose head straddles a park is served: the bytes hyper had
    /// read go to the next hyper connection.
    #[tokio::test]
    async fn a_request_head_across_a_park_is_served() {
        let (address, _bound, connections) = server_with(short(50, 10_000, 2_000)).await;
        let mut stream = connect(address).await;
        assert!(
            exchange(&mut stream, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        stream
            .write_all(b"POST /graphql HTTP/1.1\r\nhost: test\r\n")
            .await
            .unwrap();
        until_parked(&connections, 1).await;
        let answer = exchange_rest(&mut stream, "content-length: 0\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.ends_with("graphql"), "{answer}");
    }

    /// Sends the rest of a request and reads its answer.
    async fn exchange_rest(stream: &mut TcpStream, rest: &str) -> String {
        stream.write_all(rest.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
                .await
                .expect("an answer within 5 s")
                .unwrap();
            answer.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&answer).into_owned();
            if read == 0 || text.ends_with("graphql") {
                return text;
            }
        }
    }

    #[tokio::test]
    async fn an_idle_http1_connection_is_closed_after_the_keep_alive_idle_timeout() {
        let (address, bound, _connections) = server_with(short(50, 300, 1_000)).await;
        let mut stream = connect(address).await;
        assert!(
            exchange(&mut stream, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        assert!(closed(&mut stream).await, "closed when idle");
        until_open(&bound, 0).await;
    }

    /// A connection that sends nothing, or only part of a request head, is
    /// closed after the header-read timeout.
    #[tokio::test]
    async fn a_connection_must_send_its_first_bytes_and_its_head_in_time() {
        let (address, bound, _connections) = server_with(short(50, 10_000, 300)).await;
        let mut silent = connect(address).await;
        let mut trickling = connect(address).await;
        trickling
            .write_all(b"POST /graphql HTTP/1.1\r\n")
            .await
            .unwrap();
        assert!(closed(&mut silent).await, "the silent connection is closed");
        assert!(closed(&mut trickling).await, "the trickling one is closed");
        until_open(&bound, 0).await;
    }

    #[tokio::test]
    async fn an_idle_http2_connection_is_sent_goaway_after_the_keep_alive_idle_timeout() {
        let (address, bound, _connections) = server_with(short(50, 200, 1_000)).await;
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
        assert_eq!(response.status(), 200);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"graphql");
        let _ended = tokio::time::timeout(Duration::from_secs(5), connection)
            .await
            .expect("the server ends the idle HTTP/2 connection");
        until_open(&bound, 0).await;
    }

    /// Shutting down closes a parked connection at once and the server
    /// returns.
    #[tokio::test]
    async fn shutting_down_closes_a_parked_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let bound = ConnectionBound::new(NonZeroUsize::new(16).unwrap());
        let connections = Arc::new(Connections::new(short(50, 10_000, 1_000)));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_on(
            listener,
            routes(),
            Arc::clone(&bound),
            Arc::clone(&connections),
            async move {
                let _ = stopped.await;
            },
        ));
        let mut stream = connect(address).await;
        assert!(
            exchange(&mut stream, "POST", "/graphql")
                .await
                .starts_with("HTTP/1.1 200")
        );
        until_parked(&connections, 1).await;
        stop.send(()).unwrap();
        assert!(closed(&mut stream).await, "the parked connection is closed");
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the server returns")
            .unwrap()
            .unwrap();
    }

    #[test]
    fn only_the_headers_new_in_every_response_are_never_indexed() {
        let mut headers = HeaderMap::new();
        headers.insert("server-timing", "total;dur=1.2".parse().unwrap());
        headers.insert(
            "traceresponse",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
                .parse()
                .unwrap(),
        );
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert(DATE, date_now());
        never_indexed(&mut headers);
        assert!(headers["server-timing"].is_sensitive());
        assert!(headers["traceresponse"].is_sensitive());
        assert!(headers[DATE].is_sensitive());
        assert!(!headers["content-type"].is_sensitive());
    }

    #[test]
    fn http_dates_are_imf_fixdates() {
        for (secs, date) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"),
            (951_782_400, "Tue, 29 Feb 2000 00:00:00 GMT"),
            (1_796_774_400, "Wed, 09 Dec 2026 00:00:00 GMT"),
        ] {
            assert_eq!(http_date(secs), date, "{secs}");
        }
        let now = date_now();
        assert_eq!(now.len(), 29, "{now:?}");
        assert!(now.to_str().unwrap().ends_with(" GMT"), "{now:?}");
    }

    /// HTTP/2 responses carry a `date`, as hyper's did.
    #[tokio::test]
    async fn http2_responses_carry_a_date() {
        let (address, _bound, _connections) = server_with(short(50, 10_000, 1_000)).await;
        let io = TokioIo::new(connect(address).await);
        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), io)
                .await
                .unwrap();
        tokio::spawn(connection);
        let request = Request::post(format!("http://{address}/graphql"))
            .body(Empty::<axum::body::Bytes>::new())
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        assert_eq!(response.status(), 200);
        let date = response.headers()[DATE].to_str().unwrap();
        assert!(date.ends_with(" GMT") && date.len() == 29, "{date}");
    }

    #[tokio::test]
    async fn the_first_bytes_name_the_protocol_and_are_kept() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        for (sent, protocol) in [
            (&b"GET / HTTP/1.1\r\n"[..], Some(Protocol::Http1)),
            (&b"PRI * HTTP/1.1\r\n"[..], Some(Protocol::Http1)),
            (&HTTP2_PREFACE[..], Some(Protocol::Http2)),
            (&b""[..], None),
        ] {
            let mut client = connect(address).await;
            let (mut server, _) = listener.accept().await.unwrap();
            client.write_all(sent).await.unwrap();
            drop(client);
            let first = first_bytes(&mut server).await.unwrap();
            assert_eq!(first.as_ref().map(|(p, _)| *p), protocol, "{sent:?}");
            if let Some((_, bytes)) = first {
                assert!(sent.starts_with(&bytes), "{sent:?} {bytes:?}");
                assert!(!bytes.is_empty());
            }
        }
    }
}
