//! What parking an idle HTTP/1.1 connection costs its next request (#167):
//! a measurement, not a check, so it is ignored by default. Run it with
//! `cargo test --release -p engine --test parking_cost -- --ignored --nocapture`.
//!
//! [`CONNECTIONS`] connections each send requests to the engine's serve
//! loop in two phases:
//!
//! - **busy**: [`BUSY_ROUNDS`] rounds, one request per connection in turn,
//!   so a connection's requests are milliseconds apart and it is never
//!   parked;
//! - **after idle**: [`IDLE_ROUNDS`] rounds, each after [`IDLE_GAP`] with no
//!   request, long enough for every connection to be parked, so each request
//!   is the first after a park and starts a new hyper connection.
//!
//! Each phase prints its requests' latency (p50, p99) and the heap
//! allocations made per request (count and bytes; parking's own work during
//! the gaps is counted with them). Built against a serve loop that does not
//! park (main's before #167), the second phase is the same request on a
//! connection that was never parked: the difference is parking's cost.
//! The clients are blocking `std` sockets writing and reading fixed buffers,
//! which allocate nothing, so the allocations are the server's.

#![allow(
    clippy::print_stderr,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a measurement that prints its figures; counts far below 2^52"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::post;

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static ALLOCATED: AtomicU64 = AtomicU64::new(0);

fn count(size: usize) {
    ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    ALLOCATED.fetch_add(size as u64, Ordering::Relaxed);
}

// SAFETY: every call is passed on to `System` unchanged; only counters move.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller's layout, as `GlobalAlloc::alloc` requires.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: as `GlobalAlloc::realloc` requires of its caller.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Connections measured at once.
const CONNECTIONS: usize = 100;
/// Rounds of the busy phase.
const BUSY_ROUNDS: usize = 50;
/// Rounds of the phase after idle.
const IDLE_ROUNDS: usize = 20;
/// No request for this long: every connection is parked (the engine parks
/// one 1 to 2 s after its last request).
const IDLE_GAP: Duration = Duration::from_secs(3);

const REQUEST: &[u8] = b"POST /graphql HTTP/1.1\r\nhost: test\r\ncontent-length: 0\r\n\r\n";

async fn graphql() -> &'static str {
    r#"{"data":{"albums":[{"id":1,"title":"For Those About To Rock We Salute You"}]}}"#
}

/// The engine's serve loop on a free port, with a bound above the
/// connections.
async fn server() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/graphql", post(graphql));
    let bound = engine::node_connection_bound(NonZeroUsize::new(4 * CONNECTIONS).unwrap());
    tokio::spawn(engine::serve(listener, app, bound, std::future::pending()));
    address
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream.set_nodelay(true).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

/// `content-length` of a response head, which hyper writes in lower case.
fn content_length(head: &[u8]) -> usize {
    const NAME: &[u8] = b"content-length: ";
    let at = head
        .windows(NAME.len())
        .position(|w| w == NAME)
        .expect("a content-length")
        + NAME.len();
    head[at..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0, |n, b| n * 10 + usize::from(b - b'0'))
}

/// One request, its answer read whole into `buffer`; its latency.
fn exchange(stream: &mut TcpStream, buffer: &mut [u8]) -> Duration {
    let start = Instant::now();
    stream.write_all(REQUEST).unwrap();
    let mut filled = 0;
    loop {
        let read = stream.read(&mut buffer[filled..]).unwrap();
        assert!(read > 0, "closed before the answer");
        filled += read;
        if let Some(end) = buffer[..filled].windows(4).position(|w| w == b"\r\n\r\n") {
            let head = &buffer[..end];
            assert!(head.starts_with(b"HTTP/1.1 200"), "not a 200");
            if filled >= end + 4 + content_length(head) {
                return start.elapsed();
            }
        }
    }
}

/// What one phase measured.
struct Phase {
    latencies: Vec<Duration>,
    allocations: u64,
    allocated: u64,
}

impl Phase {
    fn print(&mut self, label: &str) {
        self.latencies.sort_unstable();
        let n = self.latencies.len();
        let at = |q: usize| self.latencies[(n * q / 100).min(n - 1)].as_secs_f64() * 1e6;
        eprintln!(
            "parking cost: {label}: {n} requests, p50 {:.1} us, p99 {:.1} us, \
             {:.1} allocations and {:.0} B allocated per request",
            at(50),
            at(99),
            self.allocations as f64 / n as f64,
            self.allocated as f64 / n as f64,
        );
    }
}

/// `rounds` rounds of one request on every connection, each round after
/// `gap`.
fn phase(streams: &mut [TcpStream], rounds: usize, gap: Duration) -> Phase {
    let mut buffer = vec![0_u8; 4096];
    let mut latencies = Vec::with_capacity(rounds * streams.len());
    let (allocations, allocated) = (
        ALLOCATIONS.load(Ordering::Relaxed),
        ALLOCATED.load(Ordering::Relaxed),
    );
    for _ in 0..rounds {
        if !gap.is_zero() {
            std::thread::sleep(gap);
        }
        for stream in streams.iter_mut() {
            latencies.push(exchange(stream, &mut buffer));
        }
    }
    Phase {
        latencies,
        allocations: ALLOCATIONS.load(Ordering::Relaxed) - allocations,
        allocated: ALLOCATED.load(Ordering::Relaxed) - allocated,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement of about a minute: \
            cargo test --release -p engine --test parking_cost -- --ignored --nocapture"]
async fn the_first_request_after_a_park_against_one_on_a_busy_connection() {
    let address = server().await;
    let (mut busy, mut idle) = tokio::task::spawn_blocking(move || {
        let mut streams: Vec<TcpStream> = (0..CONNECTIONS).map(|_| connect(address)).collect();
        // Warm-up: every connection answered once, the runtime's queues made.
        phase(&mut streams, 2, Duration::ZERO);
        let busy = phase(&mut streams, BUSY_ROUNDS, Duration::ZERO);
        let idle = phase(&mut streams, IDLE_ROUNDS, IDLE_GAP);
        (busy, idle)
    })
    .await
    .unwrap();
    busy.print("busy");
    idle.print(&format!("after {} s idle", IDLE_GAP.as_secs()));
}
