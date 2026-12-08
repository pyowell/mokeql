//! The decoded-call cache's weigher against the heap bytes an entry adds
//! (#142): the weight must be at least what an entry holds, so that the
//! cache's byte bound is a real bound.
//!
//! A counting allocator measures the heap through real `tools/call` reads:
//! for each call, [`ENTRIES`] copies that differ only in spacing (so each is
//! its own entry), then the cache's pending work done. That counts the key,
//! the decoded call and moka's own share (its node, table slot and deque
//! nodes), with the reads' temporaries freed. One test, so no other test
//! thread allocates while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use http::{HeaderMap, HeaderValue};
use mcp::{Catalog, decoded_call_entries, decoded_call_weight};
use open_dds::permissions::Role;

#[allow(dead_code)]
#[path = "../benches/common/mod.rs"]
mod common;

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: every call is passed on to `System` unchanged; only a counter moves.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout, as `GlobalAlloc::alloc` requires.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE.fetch_add(layout.size().cast_signed(), Ordering::Relaxed);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size().cast_signed(), Ordering::Relaxed);
        // SAFETY: `ptr` came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as `GlobalAlloc::realloc` requires of its caller.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            LIVE.fetch_add(
                new_size.cast_signed() - layout.size().cast_signed(),
                Ordering::Relaxed,
            );
        }
        new
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Entries inserted per call, whose bytes are averaged.
const ENTRIES: usize = 32;

/// `arguments` with `spaces` spaces after the opening brace.
fn spaced(arguments: &[u8], spaces: usize) -> Vec<u8> {
    let (open, rest) = arguments.split_at(1);
    let mut spaced = open.to_vec();
    spaced.extend(std::iter::repeat_n(b' ', spaces));
    spaced.extend_from_slice(rest);
    spaced
}

/// A `tools/call` body of `tool` with these arguments.
fn body(tool: &str, arguments: &[u8]) -> Vec<u8> {
    let mut body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}}}},"name":"{tool}","arguments":"#
    )
    .into_bytes();
    body.extend_from_slice(arguments);
    body.extend_from_slice(b"}}");
    body
}

fn headers(tool: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", tool),
    ] {
        headers.insert(name, HeaderValue::from_str(value).expect("a header value"));
    }
    headers
}

/// Inserts [`ENTRIES`] spacings of the call, from `first_spacing` on, and
/// gives the heap bytes an entry added and the entries' mean weight.
fn insert(
    catalog: &Catalog,
    role: &Role,
    tool: &str,
    arguments: &[u8],
    first_spacing: usize,
) -> (isize, isize) {
    let headers = headers(tool);
    let entries = decoded_call_entries(catalog, role);
    let mut weights: u32 = 0;
    let before = LIVE.load(Ordering::Relaxed);
    for spaces in first_spacing..first_spacing + ENTRIES {
        let arguments = spaced(arguments, spaces);
        let body = body(tool, &arguments);
        let read = catalog.read_tools_call(role, &headers, &body);
        assert!(
            read.decoded(),
            "{tool} {}",
            String::from_utf8_lossy(&arguments)
        );
        drop(read);
        weights += decoded_call_weight(catalog, role, tool, &arguments).expect("the tool");
    }
    // Also does the cache's pending work, whose allocations an entry owns.
    assert_eq!(
        decoded_call_entries(catalog, role),
        entries + ENTRIES as u64,
        "every spacing is its own entry"
    );
    let added = LIVE.load(Ordering::Relaxed) - before;
    let weight = isize::try_from(weights).expect("a weight fits") / ENTRIES.cast_signed();
    (added / ENTRIES.cast_signed(), weight)
}

#[test]
#[allow(clippy::print_stderr)]
fn an_entry_s_weight_is_at_least_its_heap_bytes() {
    let catalog = common::chinook_catalog();
    let role = Role::new(common::ROLE);
    // The cache's first inserts set up what later ones reuse.
    insert(&catalog, &role, common::TOOL, common::ARGUMENTS, 1_000);
    let calls: [(&str, &[u8]); 7] = [
        // The reference call.
        (common::TOOL, common::ARGUMENTS),
        // Every field, from the smallest key.
        ("query_albums", b"{}"),
        ("query_tracks", b"{}"),
        (
            "query_tracks",
            br#"{"album_id":3,"include":{"Genre":{"fields":["Name"]}}}"#,
        ),
        (
            "query_tracks",
            br#"{"fields":["TrackId_opendd","Name"],"order_by":[{"field":"TrackId_opendd","direction":"asc"},{"field":"Name","direction":"desc"}],"limit":50,"offset":10}"#,
        ),
        ("get_albums_by_album_id", br#"{"album_id":1}"#),
        (
            "get_albums_by_album_id",
            br#"{"album_id":1,"fields":["Title"],"include":{"Artist":{}}}"#,
        ),
    ];
    for (tool, arguments) in calls {
        let (bytes, weight) = insert(&catalog, &role, tool, arguments, 0);
        // Printed for the ratios' as-built note (`--nocapture`).
        eprintln!(
            "{tool} {}: {bytes} bytes an entry, weight {weight}",
            String::from_utf8_lossy(arguments)
        );
        assert!(
            weight >= bytes,
            "{tool} {}: weight {weight} < {bytes} bytes an entry",
            String::from_utf8_lossy(arguments)
        );
    }
}
