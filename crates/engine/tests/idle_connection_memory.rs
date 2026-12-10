//! What one idle connected session holds on the engine's heap (spec 02 H3,
//! ADR 0020 section 8; #167), through the engine's own serve loop.
//!
//! A counting allocator keeps the live heap bytes and blocks by size class.
//! [`SESSIONS`] connections each send requests, then stay idle; the heap
//! they add, divided by [`SESSIONS`], is their cost, and its size classes
//! say where it is (hyper's 8 KiB read and write buffers, h2's 16 KiB
//! write buffer, and so on). The clients are blocking `std` sockets, which
//! allocate nothing, so only the server's side is counted. One test, so no
//! other test allocates while it counts.
//!
//! - **HTTP/1.1**: read while the sessions are busy (just answered) and
//!   once they are idle (parked). Idle must be at most [`HTTP1_IDLE_MAX`].
//! - **HTTP/2**: read once idle after one request, and again after
//!   [`MORE_REQUESTS`] more on each connection, sent over several seconds.
//!   It must not grow by more than [`GROWTH_MAX_PCT`] (H3's leak bound) or
//!   [`GROWTH_MAX_BYTES`]: the response headers that are new each time
//!   (`date` among them) must not fill the HPACK table.
//!
//! The figures are heap bytes asked for, not resident memory: RSS adds the
//! allocator's own overhead and the pages it keeps. The load test's H3 pass
//! gives RSS.

#![allow(
    clippy::print_stderr,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a measurement that prints its breakdown; byte counts far below 2^52"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::http::HeaderMap;
use axum::routing::post;

struct Counting;

/// Size classes: blocks of at most 2^(k+4) bytes, the last one unbounded.
const CLASSES: usize = 18;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static BLOCKS: [AtomicIsize; CLASSES] = [const { AtomicIsize::new(0) }; CLASSES];
static BYTES: [AtomicIsize; CLASSES] = [const { AtomicIsize::new(0) }; CLASSES];

fn class(size: usize) -> usize {
    let bits = usize::BITS - size.saturating_sub(1).leading_zeros();
    (bits.saturating_sub(4) as usize).min(CLASSES - 1)
}

fn count(size: usize, sign: isize) {
    let bytes = size.cast_signed() * sign;
    LIVE.fetch_add(bytes, Ordering::Relaxed);
    BLOCKS[class(size)].fetch_add(sign, Ordering::Relaxed);
    BYTES[class(size)].fetch_add(bytes, Ordering::Relaxed);
}

// SAFETY: every call is passed on to `System` unchanged; only counters move.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout, as `GlobalAlloc::alloc` requires.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            count(layout.size(), 1);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(layout.size(), -1);
        // SAFETY: `ptr` came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as `GlobalAlloc::realloc` requires of its caller.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            count(layout.size(), -1);
            count(new_size, 1);
        }
        new
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Connections per protocol: enough that the runtime's own fixed costs
/// are a few bytes each, few enough for the default limit of open files
/// (each is two descriptors here).
const SESSIONS: usize = 200;
/// Requests each HTTP/2 connection sends after its first, before the
/// second reading: [`BATCHES`] batches a little over a second apart, so
/// the `date` header changes between them.
const MORE_REQUESTS: usize = 20;
/// The batches [`MORE_REQUESTS`] are sent in.
const BATCHES: usize = 4;
/// The most heap an idle HTTP/1.1 connection may hold.
const HTTP1_IDLE_MAX: f64 = 4096.0;
/// H3's leak bound: growth of the HTTP/2 figure with more requests.
const GROWTH_MAX_PCT: f64 = 10.0;
/// The most an idle HTTP/2 session may grow in bytes with more requests:
/// far less than one header that is new each time would add to the HPACK
/// table (its name, value and 32 bytes).
const GROWTH_MAX_BYTES: f64 = 128.0;
/// Long enough for every idle HTTP/1.1 connection to be parked: the
/// engine's period, the tick that notices it, and a wide margin for a
/// loaded machine.
const SETTLE_IDLE: Duration = Duration::from_secs(4);
/// Long enough for the answers' tasks and buffers to be dropped.
const SETTLE_BUSY: Duration = Duration::from_millis(300);

/// The live heap and its size classes.
#[derive(Clone, Copy)]
struct Snapshot {
    live: isize,
    blocks: [isize; CLASSES],
    bytes: [isize; CLASSES],
}

fn snapshot() -> Snapshot {
    Snapshot {
        live: LIVE.load(Ordering::Relaxed),
        blocks: std::array::from_fn(|k| BLOCKS[k].load(Ordering::Relaxed)),
        bytes: std::array::from_fn(|k| BYTES[k].load(Ordering::Relaxed)),
    }
}

/// Bytes per session from `base` to `now`.
fn per_session(base: &Snapshot, now: &Snapshot) -> f64 {
    (now.live - base.live) as f64 / SESSIONS as f64
}

/// Prints what each size class added per session, from `base` to `now`.
fn breakdown(label: &str, base: &Snapshot, now: &Snapshot) {
    eprintln!(
        "{label}: {:.0} B per session on the heap",
        per_session(base, now)
    );
    eprintln!("  size class        blocks/session  bytes/session");
    for k in 0..CLASSES {
        let blocks = (now.blocks[k] - base.blocks[k]) as f64 / SESSIONS as f64;
        let bytes = (now.bytes[k] - base.bytes[k]) as f64 / SESSIONS as f64;
        if blocks.abs() < 0.05 && bytes.abs() < 8.0 {
            continue;
        }
        let low = if k == 0 { 1 } else { (1_usize << (k + 3)) + 1 };
        let high = if k == CLASSES - 1 {
            String::new()
        } else {
            (1_usize << (k + 4)).to_string()
        };
        eprintln!("  {:>7} to {:>7}  {blocks:>14.2}  {bytes:>13.0}", low, high);
    }
}

/// Every response carries two headers whose values are new each time, as
/// the engine's do (`server-timing`, `traceresponse`).
async fn graphql() -> (HeaderMap, &'static str) {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let mut headers = HeaderMap::new();
    headers.insert(
        "server-timing",
        format!("total;dur={}.{:03}", n % 97, n % 1000)
            .parse()
            .unwrap(),
    );
    headers.insert(
        "traceresponse",
        format!("00-{n:032x}-{:016x}-01", n.wrapping_mul(0x9e37_79b9))
            .parse()
            .unwrap(),
    );
    (
        headers,
        r#"{"data":{"albums":[{"id":1,"title":"For Those About To Rock We Salute You"}]}}"#,
    )
}

/// The engine's serve loop on a free port, with a bound above the sessions.
async fn server() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/graphql", post(graphql));
    let bound = engine::node_connection_bound(NonZeroUsize::new(4 * SESSIONS).unwrap());
    tokio::spawn(engine::serve(listener, app, bound, std::future::pending()));
    address
}

fn connect(address: SocketAddr) -> std::net::TcpStream {
    let stream = std::net::TcpStream::connect(address).unwrap();
    stream.set_nodelay(true).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

/// One HTTP/1.1 request, its answer read whole.
fn http1_exchange(stream: &mut std::net::TcpStream) {
    stream
        .write_all(b"POST /graphql HTTP/1.1\r\nhost: test\r\ncontent-length: 0\r\n\r\n")
        .unwrap();
    let mut answer = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = stream.read(&mut buffer).unwrap();
        assert!(read > 0, "closed before the answer");
        answer.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&answer);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|n| n.parse().ok())
                .expect("a content-length");
            if body.len() >= length {
                return;
            }
        }
    }
}

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut frame = vec![(len >> 16) as u8, (len >> 8) as u8, len as u8, kind, flags];
    frame.extend_from_slice(&stream.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// HTTP/2 by hand: the preface and an empty SETTINGS frame.
fn http2_open(stream: &mut std::net::TcpStream) {
    stream.write_all(PREFACE).unwrap();
    stream.write_all(&frame(4, 0, 0, &[])).unwrap();
}

/// One HTTP/2 request on stream `id` (`POST /graphql`, no body), and its
/// answer read to its end. The header block uses the static table and
/// literals never added to the server's table, so the server's HPACK
/// decoder table stays empty and only its encoder's is measured.
fn http2_exchange(stream: &mut std::net::TcpStream, id: u32) {
    let mut block = vec![0x83, 0x86]; // :method POST, :scheme http
    block.extend_from_slice(&[0x04, 8]); // :path, literal not indexed
    block.extend_from_slice(b"/graphql");
    block.extend_from_slice(&[0x01, 4]); // :authority, literal not indexed
    block.extend_from_slice(b"test");
    // HEADERS with END_STREAM and END_HEADERS.
    stream.write_all(&frame(1, 0x5, id, &block)).unwrap();
    loop {
        let mut head = [0_u8; 9];
        stream.read_exact(&mut head).unwrap();
        let len = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
        let (kind, flags) = (head[3], head[4]);
        let on = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
        let mut payload = vec![0; len];
        stream.read_exact(&mut payload).unwrap();
        match kind {
            // SETTINGS and PING are acknowledged.
            4 if flags & 1 == 0 => stream.write_all(&frame(4, 1, 0, &[])).unwrap(),
            6 if flags & 1 == 0 => stream.write_all(&frame(6, 1, 0, &payload)).unwrap(),
            7 => panic!("GOAWAY: {payload:?}"),
            3 if on == id => panic!("RST_STREAM on {id}: {payload:?}"),
            // DATA or HEADERS ending the stream.
            0 | 1 if on == id && flags & 1 != 0 => return,
            _ => {}
        }
    }
}

/// Runs `work` on a blocking thread, as the clients block.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_session_holds_little_heap_and_http2_does_not_grow() {
    let address = server().await;

    // Warm-up: one connection of each protocol, so that what is made once
    // (the date cache, timers, the runtime's queues) is in the base.
    blocking(move || {
        let mut one = connect(address);
        http1_exchange(&mut one);
        let mut two = connect(address);
        http2_open(&mut two);
        http2_exchange(&mut two, 1);
    })
    .await;
    tokio::time::sleep(SETTLE_IDLE).await;

    // HTTP/1.1.
    let base = snapshot();
    let streams = blocking(move || {
        (0..SESSIONS)
            .map(|_| {
                let mut stream = connect(address);
                http1_exchange(&mut stream);
                stream
            })
            .collect::<Vec<_>>()
    })
    .await;
    tokio::time::sleep(SETTLE_BUSY).await;
    let busy = snapshot();
    tokio::time::sleep(SETTLE_IDLE).await;
    let idle = snapshot();
    breakdown("HTTP/1.1, just answered", &base, &busy);
    breakdown("HTTP/1.1, idle", &base, &idle);
    let http1_idle = per_session(&base, &idle);
    drop(streams);
    tokio::time::sleep(SETTLE_BUSY).await;

    // HTTP/2.
    let base = snapshot();
    let streams = blocking(move || {
        (0..SESSIONS)
            .map(|_| {
                let mut stream = connect(address);
                http2_open(&mut stream);
                http2_exchange(&mut stream, 1);
                stream
            })
            .collect::<Vec<_>>()
    })
    .await;
    tokio::time::sleep(SETTLE_IDLE).await;
    let first = snapshot();
    let streams = blocking(move || {
        let mut streams = streams;
        let per_batch = MORE_REQUESTS / BATCHES;
        for batch in 0..BATCHES {
            if batch > 0 {
                std::thread::sleep(Duration::from_millis(1100));
            }
            for stream in &mut streams {
                for k in batch * per_batch..(batch + 1) * per_batch {
                    http2_exchange(stream, 3 + 2 * k as u32);
                }
            }
        }
        streams
    })
    .await;
    tokio::time::sleep(SETTLE_IDLE).await;
    let more = snapshot();
    breakdown("HTTP/2, idle after 1 request", &base, &first);
    breakdown(
        &format!("HTTP/2, idle after {} requests", 1 + MORE_REQUESTS),
        &base,
        &more,
    );
    drop(streams);

    let (first, more) = (per_session(&base, &first), per_session(&base, &more));
    let grown = more - first;
    let growth = grown / first * 100.0;
    eprintln!(
        "summary: HTTP/1.1 idle {http1_idle:.0} B; HTTP/2 idle {first:.0} B after 1 request, \
         {more:.0} B after {} ({growth:+.1} %)",
        1 + MORE_REQUESTS
    );
    assert!(
        http1_idle <= HTTP1_IDLE_MAX,
        "an idle HTTP/1.1 session holds {http1_idle:.0} B of heap, more than {HTTP1_IDLE_MAX}"
    );
    assert!(
        growth <= GROWTH_MAX_PCT,
        "an idle HTTP/2 session grew {growth:.1} % with {MORE_REQUESTS} more requests"
    );
    assert!(
        grown <= GROWTH_MAX_BYTES,
        "an idle HTTP/2 session grew {grown:.0} B with {MORE_REQUESTS} more requests, \
         more than {GROWTH_MAX_BYTES}: a header new in every response is being indexed"
    );
}
