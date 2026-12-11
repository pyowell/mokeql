//! Instruction counts of one tool-call decode, for the pull-request gate.
//!
//! The MCP twin of the reference query `albums_artist_50`: `query_albums` with
//! `fields`, `order_by`, `limit: 50` and an `include` of `Artist`.
//!
//! - `decode`: its argument bytes decoded into a `QueryRequest` and its output
//!   shape (ADR 0016, "Instruction-count gate"), uncached.
//! - `read_call`: the whole `decode` span of its `tools/call` body (the MCP
//!   headers, the body read in one pass with the protocol checks, and the
//!   call): `uncached`, with no decoded-call cache; `miss`, the call decoded
//!   and admitted; `hit`, the call from the cache (#142). The cache holds 63
//!   other calls first, so neither looks up an empty map (as `iai_tier1`
//!   does). ADR 0015's keep rule reads `hit` and `miss` against `uncached`.
//! - `legacy_read_call`: the same call from a 2025-11-25 client (dual-era,
//!   #106): no `Mcp-Name` and no `_meta`, so the generic envelope reads the body
//!   and the arguments are its raw `arguments`, then a `hit` of the same cache.
//!
//! The catalog is built in the setup, which is not counted; the decoded call
//! is returned, so freeing it is not counted either.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace on a
//! pull request's head and on its merge base, and fails on an instruction-count
//! regression over 3%. Needs Linux, valgrind and `iai-callgrind-runner`
//! (`.github/boat/setup --bench`).

use std::hint::black_box;

use http::HeaderMap;
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use mcp::{Catalog, DecodedCall, ToolsCallRead, decoded_call_entries};
use open_dds::permissions::Role;

mod common;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn setup() -> (Catalog, Role) {
    (common::chinook_catalog(), Role::new(common::ROLE))
}

#[library_benchmark]
#[bench::albums_artist_50(setup())]
fn decode(input: (Catalog, Role)) -> ((Catalog, Role), DecodedCall) {
    let (catalog, role) = &input;
    let call = catalog
        .decode_call(
            black_box(role),
            black_box(common::TOOL),
            black_box(common::ARGUMENTS),
        )
        .expect("the tool exists")
        .expect("the call decodes");
    (input, call)
}

/// What a `read_call` reads, kept for the whole run, so that what the read
/// borrows outlives it.
struct Read {
    catalog: Catalog,
    role: Role,
    headers: HeaderMap,
    cached: bool,
}

/// The catalog with 63 other calls of the reference tool in its cache (the
/// reference body with another `limit`), and the reference call too when
/// `hit`.
fn setup_read(cached: bool, hit: bool) -> &'static Read {
    let read: &'static Read = Box::leak(Box::new(Read {
        catalog: common::chinook_catalog(),
        role: Role::new(common::ROLE),
        headers: common::headers(),
        cached,
    }));
    let reference = std::str::from_utf8(common::BODY).expect("UTF-8");
    for limit in (1..=64).filter(|limit| *limit != 50) {
        let body = reference.replace(r#""limit":50"#, &format!(r#""limit":{limit}"#));
        let other = read
            .catalog
            .read_tools_call(&read.role, &read.headers, body.as_bytes());
        assert!(other.decoded());
    }
    if hit {
        let reference = read
            .catalog
            .read_tools_call(&read.role, &read.headers, common::BODY);
        assert!(reference.decoded());
    }
    // The cache's pending work done, so that the measured read does not do
    // it: moka batches an insert's bookkeeping and runs it on a later call.
    decoded_call_entries(&read.catalog, &read.role);
    read
}

#[library_benchmark]
#[bench::uncached(setup_read(false, false))]
#[bench::miss(setup_read(true, false))]
#[bench::hit(setup_read(true, true))]
fn read_call(input: &'static Read) -> ToolsCallRead<'static> {
    let read = if input.cached {
        input.catalog.read_tools_call(
            black_box(&input.role),
            black_box(&input.headers),
            black_box(common::BODY),
        )
    } else {
        input.catalog.read_tools_call_uncached(
            black_box(&input.role),
            black_box(&input.headers),
            black_box(common::BODY),
        )
    };
    assert!(read.decoded());
    read
}

/// The reference call as a 2025-11-25 client sends it: the same arguments, no
/// `_meta`.
const LEGACY_BODY: &[u8] = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"query_albums","arguments":{"fields":["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}}}}"#;

/// The catalog with the 63 other calls and the reference call in its cache,
/// each read as a 2025-11-25 client sends it: `MCP-Protocol-Version` only.
fn setup_legacy_read() -> &'static Read {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("mcp-protocol-version", "2025-11-25"),
    ] {
        headers.insert(name, http::HeaderValue::from_static(value));
    }
    let read: &'static Read = Box::leak(Box::new(Read {
        catalog: common::chinook_catalog(),
        role: Role::new(common::ROLE),
        headers,
        cached: true,
    }));
    let reference = std::str::from_utf8(LEGACY_BODY).expect("UTF-8");
    for limit in 1..=64 {
        let body = reference.replace(r#""limit":50"#, &format!(r#""limit":{limit}"#));
        let other = read
            .catalog
            .read_legacy_tools_call(&read.role, &read.headers, body.as_bytes());
        assert!(other.decoded());
    }
    decoded_call_entries(&read.catalog, &read.role);
    read
}

#[library_benchmark]
#[bench::hit(setup_legacy_read())]
fn legacy_read_call(input: &'static Read) -> ToolsCallRead<'static> {
    let read = input.catalog.read_legacy_tools_call(
        black_box(&input.role),
        black_box(&input.headers),
        black_box(LEGACY_BODY),
    );
    assert!(read.decoded());
    read
}

library_benchmark_group!(
    name = mcp_decode;
    benchmarks = decode, read_call, legacy_read_call
);

main!(library_benchmark_groups = mcp_decode);
