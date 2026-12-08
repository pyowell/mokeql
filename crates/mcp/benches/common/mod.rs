//! The reference tool call of the decode benches, and the catalog it is
//! decoded with.

use std::path::{Path, PathBuf};

use mcp::{Catalog, McpSettings};
use serde_json::{Value, json};

/// The role the reference call is made as.
pub const ROLE: &str = "admin";

/// The tool of the reference call.
pub const TOOL: &str = "query_albums";

/// The MCP twin of the latency harness's reference query `albums_artist_50`
/// (`query AlbumsArtist50 { Album(limit: 50, order_by: {AlbumId: Asc}) {
/// AlbumId Title Artist { ArtistId Name } } }`): the arguments object of a
/// `tools/call` of `query_albums`.
pub const ARGUMENTS: &[u8] = br#"{"fields":["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}}"#;

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {path:?}: {e}"))
}

/// The catalog of the chinook workload's metadata, as the engine builds it.
pub fn chinook_catalog() -> Catalog {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workload = read_json(&repo.join("crates/latency-harness/workloads/chinook.json"));
    let files: Vec<PathBuf> = workload["stack"]["engine"]["metadata"]
        .as_array()
        .expect("the workload's metadata files")
        .iter()
        .map(|file| repo.join(file.as_str().expect("a path")))
        .collect();
    let mut version = None;
    let mut subgraphs = Vec::new();
    for file in &files {
        let document = read_json(file);
        version.get_or_insert_with(|| document["version"].clone());
        subgraphs.extend(
            document["subgraphs"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
    }
    let metadata = json!({ "version": version.expect("a file"), "subgraphs": subgraphs });
    let metadata =
        open_dds::Metadata::from_json_str(&metadata.to_string()).expect("the metadata parses");
    let (metadata, _) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    let (catalog, _) = Catalog::new(&metadata, &McpSettings::default());
    catalog
}

/// The whole `tools/call` body of the reference call, as the latency harness
/// sends it (`albums_artist_50_mcp` of `workloads/mcp_twins.json`, members in
/// that file's order).
pub const BODY: &[u8] = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"query_albums","arguments":{"fields":["AlbumId","Title"],"order_by":[{"field":"AlbumId","direction":"asc"}],"limit":50,"include":{"Artist":{"fields":["ArtistId","Name"]}}},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#;

/// The request headers of the reference call: the harness's, and the MCP
/// headers it adds.
pub fn headers() -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    for (name, value) in [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", TOOL),
    ] {
        headers.insert(name, http::HeaderValue::from_static(value));
    }
    headers
}
