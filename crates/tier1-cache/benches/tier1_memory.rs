//! Memory of the tier 1 normalized-query cache, with dhat (ADR 0015,
//! "Bounds and eviction").
//!
//! 1. **The weigher's ratio.** For every `crates/engine/tests/**/request.gql`
//!    and the bench inputs (`support::INPUTS`): the heap bytes a normalized
//!    operation keeps per byte of query text, and, for the record, a parsed
//!    document's (the ratio of the ADR's parse cache, which is not built).
//!    Normalizing needs the test's metadata: each test's `metadata.json` is
//!    tried with each connector link of `execute/common_metadata/` until one
//!    resolves and the query normalizes, as the role its
//!    `session_variables.json` names first (else `admin`) and with no
//!    variables. Queries that do not normalize that way count for the parsed
//!    document's row only.
//! 2. **Resident size at the bound.** The cache, filled past its bound with
//!    distinct entries of the bench inputs, and the heap it then holds,
//!    moka's own structures included.
//! 3. **The persisted-query store** (ADR 0019), filled past its bound with
//!    distinct texts of two lengths: the heap it holds, and per entry beyond
//!    its text, which `STORE_ENTRY_OVERHEAD_BYTES` (with the 32-byte digest)
//!    must cover.
//!
//! `cargo bench -p tier1-cache --bench tier1_memory` prints tables.
//! dhat replaces the allocator, so this target times nothing.

#![allow(
    clippy::print_stdout,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

#[path = "support/mod.rs"]
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use authn_core::{Identity, Role, Session};
use graphql_schema::GDS;
use lang_graphql::http::RawRequest;
use support::{INPUTS, Pipeline, engine_tests, parse, pipeline, read_json, try_schema};
use tier1_cache::persisted::{Digest, STORE_BOUND_BYTES, STORE_ENTRY_OVERHEAD_BYTES, Store};
use tier1_cache::{
    NORMALIZED_BOUND_BYTES, NORMALIZED_BYTES_PER_TEXT_BYTE, NormalizedKey, Tier1Caches,
};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

/// Heap bytes still held by what `f` returns, while it is held.
fn kept<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = dhat::HeapStats::get().curr_bytes;
    let value = f();
    let after = dhat::HeapStats::get().curr_bytes;
    (value, (after as u64).saturating_sub(before as u64))
}

fn request_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("the directory reads")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            request_files(&path, out);
        } else if path.file_name().is_some_and(|name| name == "request.gql") {
            out.push(path);
        }
    }
}

/// The first role of a test's `session_variables.json`, else `admin`.
fn role_of(case_dir: &Path) -> String {
    let path = case_dir.join("session_variables.json");
    if !path.exists() {
        return "admin".to_string();
    }
    let value = read_json(&path);
    let first = value.as_array().and_then(|a| a.first()).unwrap_or(&value);
    // the role session variable, under its MokeQL name or the one older
    // fixtures still use
    first
        .as_object()
        .into_iter()
        .flatten()
        .find_map(|(name, v)| name.ends_with("-role").then(|| v.as_str()).flatten())
        .unwrap_or("admin")
        .to_string()
}

fn session(role: &str) -> Session {
    Identity::admin(Role::new("admin"))
        .get_role_authorization(Some(&Role::new(role)))
        .expect("the role is allowed")
        .build_session(BTreeMap::new())
}

struct Sample {
    name: String,
    text_bytes: u64,
    document_bytes: u64,
    operation_bytes: Option<u64>,
}

/// Parses and, where it can, normalizes `request` against one of `schemas`.
fn sample(
    name: String,
    request: &RawRequest,
    schemas: &[(
        Arc<metadata_resolve::Metadata>,
        &'static lang_graphql::schema::Schema<GDS>,
    )],
    role: &str,
) -> Option<Sample> {
    let (document, document_bytes) = kept(|| {
        lang_graphql::parser::Parser::new(&request.query)
            .parse_executable_document()
            .ok()
    });
    let document = document?;
    let session = session(role);
    let operation_bytes = schemas.iter().find_map(|(metadata, schema)| {
        let (operation, bytes) = kept(|| {
            graphql_frontend::normalize_request(
                schema,
                &session,
                document.clone(),
                request,
                &metadata.runtime_flags,
            )
            .ok()
        });
        operation.map(|_| bytes)
    });
    Some(Sample {
        name,
        text_bytes: request.query.len() as u64,
        document_bytes,
        operation_bytes,
    })
}

fn ratios(samples: &[Sample]) {
    let summarize = |label: &str, pairs: Vec<(u64, u64)>| {
        let text: u64 = pairs.iter().map(|p| p.0).sum();
        let heap: u64 = pairs.iter().map(|p| p.1).sum();
        let mut per: Vec<f64> = pairs.iter().map(|p| p.1 as f64 / p.0 as f64).collect();
        per.sort_by(f64::total_cmp);
        let at = |q: f64| per[((per.len() - 1) as f64 * q).round() as usize];
        println!(
            "| {label} | {} | {text} | {heap} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} |",
            pairs.len(),
            heap as f64 / text as f64,
            at(0.0),
            at(0.5),
            at(0.9),
            at(1.0),
        );
    };
    println!("Heap bytes kept per byte of query text (dhat):");
    println!(
        "| value | queries | text bytes | heap bytes | aggregate | min | median | p90 | max |"
    );
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    summarize(
        "parsed document",
        samples
            .iter()
            .map(|s| (s.text_bytes, s.document_bytes))
            .collect(),
    );
    summarize(
        "normalized operation",
        samples
            .iter()
            .filter_map(|s| s.operation_bytes.map(|o| (s.text_bytes, o)))
            .collect(),
    );
    println!();
    println!("Bench inputs:");
    println!("| input | text bytes | document bytes | operation bytes |");
    println!("| --- | ---: | ---: | ---: |");
    for s in samples.iter().filter(|s| !s.name.contains('/')) {
        println!(
            "| {} | {} | {} | {} |",
            s.name,
            s.text_bytes,
            s.document_bytes,
            s.operation_bytes.map_or("-".to_string(), |b| b.to_string())
        );
    }
    println!();
}

fn corpus() -> Vec<Sample> {
    let tests = engine_tests();
    let commons: Vec<PathBuf> = {
        let mut c: Vec<_> = fs::read_dir(tests.join("execute/common_metadata"))
            .expect("common_metadata")
            .map(|e| e.expect("an entry").path())
            .collect();
        c.sort();
        c
    };
    let mut files = Vec::new();
    request_files(&tests, &mut files);
    let mut samples = Vec::new();
    for file in files {
        let case_dir = file.parent().expect("a directory");
        let request = RawRequest {
            operation_name: None,
            query: fs::read_to_string(&file).expect("request.gql"),
            variables: None,
        };
        let schemas: Vec<_> = if case_dir.join("metadata.json").exists() {
            commons
                .iter()
                .filter_map(|common| try_schema(case_dir, common))
                .map(|(metadata, schema)| {
                    let schema: &'static _ = Box::leak(Box::new(schema));
                    (metadata, schema)
                })
                .collect()
        } else {
            Vec::new()
        };
        let name = file
            .strip_prefix(&tests)
            .unwrap_or(&file)
            .display()
            .to_string();
        if let Some(sample) = sample(name, &request, &schemas, &role_of(case_dir)) {
            samples.push(sample);
        }
    }
    for input in INPUTS {
        let pipeline = pipeline(input.name);
        let schemas = [(pipeline.metadata.clone(), pipeline.schema)];
        if let Some(sample) = sample(input.name.to_string(), &pipeline.request, &schemas, "admin") {
            samples.push(sample);
        }
    }
    samples
}

/// Fills the cache past its bound and reports the heap it holds.
fn at_the_bounds() {
    let pipelines: Vec<&'static Pipeline> = INPUTS.iter().map(|i| pipeline(i.name)).collect();
    println!("Resident size at the bound (dhat):");
    println!("| cache | bound (MiB) | entries | weighed bytes | heap bytes | heap / bound |");
    println!("| --- | ---: | ---: | ---: | ---: | ---: |");

    // Normalized: the variables variants, with a numbered value.
    let variants: Vec<&'static Pipeline> = pipelines
        .iter()
        .copied()
        .filter(|p| p.request.variables.is_some())
        .collect();
    let (caches, heap) = kept(|| {
        let caches = Tier1Caches::new(variants[0].schema);
        let mut n = 0usize;
        while n < 400_000 {
            for pipeline in &variants {
                let mut request = pipeline.request.clone();
                // change one numeric value
                if let Some(vars) = request.variables.as_mut() {
                    for value in vars.values_mut() {
                        if value.is_number() {
                            *value = serde_json::json!(n);
                            break;
                        }
                    }
                }
                let document = parse(&request.query);
                // Each input has a schema of its own; the cache does not
                // look at the schema, and only the heap is measured here.
                let operation = graphql_frontend::normalize_request(
                    pipeline.schema,
                    &pipeline.session,
                    document,
                    &request,
                    &pipeline.metadata.runtime_flags,
                )
                .expect("the variant normalizes");
                let key =
                    NormalizedKey::new("admin", None, &request.query, request.variables.as_ref())
                        .expect("a key");
                caches.insert_operation(key, Arc::new(operation));
                n += 1;
            }
            if n.is_multiple_of(600) {
                caches.run_pending_tasks();
                if caches.normalized_size().weighed_bytes * 10 >= NORMALIZED_BOUND_BYTES * 9
                    && n as u64 > caches.normalized_size().entries * 12 / 10
                {
                    break;
                }
            }
        }
        caches.run_pending_tasks();
        caches
    });
    let size = caches.normalized_size();
    let bound = NORMALIZED_BOUND_BYTES;
    println!(
        "| normalized query | {} | {} | {} | {heap} | {:.2} |",
        bound / (1024 * 1024),
        size.entries,
        size.weighed_bytes,
        heap as f64 / bound as f64
    );
}

/// Fills the persisted-query store past its bound with texts of `len` bytes
/// and reports the heap it holds.
fn store_at_the_bound(len: usize) {
    let filler = "#".repeat(len);
    let mut texts = 0u64;
    let (store, heap) = kept(|| {
        let store = Store::new();
        let mut n = 0u64;
        loop {
            let mut text = format!("query Q{n} {{ a }}\n{filler}");
            text.truncate(len.max(16));
            store.register(Digest::of(&text), Arc::from(text));
            n += 1;
            if n.is_multiple_of(256) {
                store.run_pending_tasks();
                let size = store.size();
                if size.weighed_bytes * 10 >= STORE_BOUND_BYTES * 9 && n > size.entries * 12 / 10 {
                    break;
                }
            }
        }
        store.run_pending_tasks();
        texts = n;
        store
    });
    let size = store.size();
    let text_bytes = size.entries * len.max(16) as u64;
    println!(
        "| persisted store, {len} B texts ({texts} sent) | {} | {} | {} | {heap} | {:.2} | {:.0} |",
        STORE_BOUND_BYTES / (1024 * 1024),
        size.entries,
        size.weighed_bytes,
        heap as f64 / STORE_BOUND_BYTES as f64,
        heap.saturating_sub(text_bytes) as f64 / size.entries.max(1) as f64,
    );
}

/// The store at its bound, with short and long texts.
fn the_store() {
    println!();
    println!(
        "Persisted-query store at the bound (dhat; overhead in use: {STORE_ENTRY_OVERHEAD_BYTES} + 32 bytes per entry):"
    );
    println!(
        "| store | bound (MiB) | entries | weighed bytes | heap bytes | heap / bound | heap per entry beyond its text |"
    );
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: |");
    for len in [128, 4096] {
        store_at_the_bound(len);
    }
}

fn main() {
    let _profiler = dhat::Profiler::builder().testing().build();
    println!(
        "Ratio in use: {NORMALIZED_BYTES_PER_TEXT_BYTE} heap bytes of a normalized operation per text byte\n"
    );
    let samples = corpus();
    ratios(&samples);
    at_the_bounds();
    the_store();
}
