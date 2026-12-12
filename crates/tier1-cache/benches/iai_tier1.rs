//! Instruction counts of the tier 1 normalized-query cache (ADR 0015, "How
//! each cache's benefit is measured"), for the pull-request gate and the
//! keep rule.
//!
//! For each query of `engine/benches/execute.rs` and a variant of it that
//! takes its literals as GraphQL variables (`support::INPUTS`):
//!
//! - **the stage uncached**: normalization as a miss runs it
//!   (`graphql_frontend::normalize_request`);
//! - **the hit path**: what a hit runs instead of parsing and normalizing:
//!   building the key, the lookup and the `Arc` clone;
//! - **the miss overhead**: what a miss runs on top of them: building the
//!   key, the failed lookup, schema ownership, the `Arc` and the insert.
//!
//! The keep rule: on the median query, a hit costs at most half the stage,
//! and a miss at most 10 % on top of it.
//!
//! moka records each read and write in a buffer and applies them later, in
//! a housekeeping pass on one of its callers' threads, once 64 have queued
//! or some time has passed. That pass has a bench of its own
//! (`housekeeping`): with one insert pending, as when misses are rare and
//! each pays for a whole pass, and with 32.
//!
//! The ADR's parse cache had benches here too until it failed the keep rule
//! (`docs/adr/0015/as-built/85-parse-and-normalized-query-caches.md`).
//!
//! The cache in a setup is filled with 63 other entries first, and moka's
//! pending work is applied, so a lookup meets a cache in use rather than
//! an empty one. Setups are not counted; what they build is leaked, so that
//! nothing is dropped inside a measured function.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target. Needs Linux,
//! valgrind and `iai-callgrind-runner` (`.github/boat/setup --bench`).

#[path = "support/mod.rs"]
mod support;

use std::hint::black_box;
use std::sync::Arc;

use graphql_schema::GDS;
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use lang_graphql::ast::executable::ExecutableDocument;
use lang_graphql::normalized_ast::Operation;
use support::{Pipeline, parse};
use tier1_cache::{CachedOperation, NormalizedKey, Tier1Caches};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Keep the inputs alive outside the measured function.
fn pipeline(name: &str) -> &'static Pipeline {
    Box::leak(Box::new(support::pipeline(name)))
}

/// Entries in the cache besides the one measured.
const OTHER_ENTRIES: usize = 63;

/// A key of another text of the same size class: a comment in front.
fn other_key(pipeline: &Pipeline, label: &str, n: usize) -> NormalizedKey {
    let text = format!("# {label} {n}\n{}", pipeline.request.query);
    NormalizedKey::new(
        pipeline.session.role.0.as_str(),
        None,
        &text,
        pipeline.request.variables.as_ref(),
    )
    .expect("a key")
}

// Setup runs the stage on the same schema the cache owns. Attach its result
// here so the miss pays for both the schema Arc and the shared operation.
fn owned(caches: &Tier1Caches, operation: Operation<'static, GDS>) -> CachedOperation {
    caches
        .normalize(|_| Ok::<_, std::convert::Infallible>(operation))
        .unwrap()
}

/// A cache for `pipeline`'s schema, filled with other entries and, when
/// `with_it`, with this input's operation.
fn cache(pipeline: &'static Pipeline, with_it: bool) -> &'static Tier1Caches {
    let caches = Box::leak(Box::new(Tier1Caches::new(Arc::clone(&pipeline.schema))));
    let operation = owned(caches, pipeline.normalize(parse(&pipeline.request.query)));
    for n in 0..OTHER_ENTRIES {
        caches.insert_operation(other_key(pipeline, "other", n), Arc::clone(&operation));
    }
    if with_it {
        caches.insert_operation(pipeline.key(), operation);
    }
    caches.run_pending_tasks();
    caches
}

fn parsed(name: &str) -> (&'static Pipeline, ExecutableDocument) {
    let pipeline = pipeline(name);
    (pipeline, parse(&pipeline.request.query))
}

fn hit(name: &str) -> (&'static Tier1Caches, &'static Pipeline) {
    let pipeline = pipeline(name);
    (cache(pipeline, true), pipeline)
}

fn miss(
    name: &str,
) -> (
    &'static Tier1Caches,
    &'static Pipeline,
    Operation<'static, GDS>,
) {
    let pipeline = pipeline(name);
    let caches = cache(pipeline, false);
    let operation = pipeline.normalize(parse(&pipeline.request.query));
    (caches, pipeline, operation)
}

/// A cache with `pending` misses inserted and not yet applied.
fn pending(pending: usize) -> &'static Tier1Caches {
    let pipeline = pipeline("simple_select");
    let caches = cache(pipeline, false);
    let operation = owned(caches, pipeline.normalize(parse(&pipeline.request.query)));
    for n in 0..pending {
        let key = other_key(pipeline, "pending", n);
        assert!(caches.get_operation(&key).is_none());
        caches.insert_operation(key, Arc::clone(&operation));
    }
    caches
}

#[library_benchmark]
#[bench::simple_select(args = ("simple_select"), setup = parsed)]
#[bench::simple_select_variables(args = ("simple_select_variables"), setup = parsed)]
#[bench::select_many(args = ("select_many"), setup = parsed)]
#[bench::select_many_variables(args = ("select_many_variables"), setup = parsed)]
#[bench::select_many_where(args = ("select_many_where"), setup = parsed)]
#[bench::select_many_where_variables(args = ("select_many_where_variables"), setup = parsed)]
#[bench::object_relationship(args = ("object_relationship"), setup = parsed)]
#[bench::object_relationship_variables(args = ("object_relationship_variables"), setup = parsed)]
#[bench::array_relationship(args = ("array_relationship"), setup = parsed)]
#[bench::array_relationship_variables(args = ("array_relationship_variables"), setup = parsed)]
#[bench::relay_node_field(args = ("relay_node_field"), setup = parsed)]
#[bench::relay_node_field_variables(args = ("relay_node_field_variables"), setup = parsed)]
fn normalize_uncached(input: (&'static Pipeline, ExecutableDocument)) -> Operation<'static, GDS> {
    let (pipeline, document) = input;
    black_box(pipeline.normalize(document))
}

#[library_benchmark]
#[bench::simple_select(args = ("simple_select"), setup = hit)]
#[bench::simple_select_variables(args = ("simple_select_variables"), setup = hit)]
#[bench::select_many(args = ("select_many"), setup = hit)]
#[bench::select_many_variables(args = ("select_many_variables"), setup = hit)]
#[bench::select_many_where(args = ("select_many_where"), setup = hit)]
#[bench::select_many_where_variables(args = ("select_many_where_variables"), setup = hit)]
#[bench::object_relationship(args = ("object_relationship"), setup = hit)]
#[bench::object_relationship_variables(args = ("object_relationship_variables"), setup = hit)]
#[bench::array_relationship(args = ("array_relationship"), setup = hit)]
#[bench::array_relationship_variables(args = ("array_relationship_variables"), setup = hit)]
#[bench::relay_node_field(args = ("relay_node_field"), setup = hit)]
#[bench::relay_node_field_variables(args = ("relay_node_field_variables"), setup = hit)]
fn normalize_hit(input: (&'static Tier1Caches, &'static Pipeline)) -> CachedOperation {
    let (caches, pipeline) = input;
    black_box(caches.get_operation(&pipeline.key()).expect("a hit"))
}

#[library_benchmark]
#[bench::simple_select(args = ("simple_select"), setup = miss)]
#[bench::simple_select_variables(args = ("simple_select_variables"), setup = miss)]
#[bench::select_many(args = ("select_many"), setup = miss)]
#[bench::select_many_variables(args = ("select_many_variables"), setup = miss)]
#[bench::select_many_where(args = ("select_many_where"), setup = miss)]
#[bench::select_many_where_variables(args = ("select_many_where_variables"), setup = miss)]
#[bench::object_relationship(args = ("object_relationship"), setup = miss)]
#[bench::object_relationship_variables(args = ("object_relationship_variables"), setup = miss)]
#[bench::array_relationship(args = ("array_relationship"), setup = miss)]
#[bench::array_relationship_variables(args = ("array_relationship_variables"), setup = miss)]
#[bench::relay_node_field(args = ("relay_node_field"), setup = miss)]
#[bench::relay_node_field_variables(args = ("relay_node_field_variables"), setup = miss)]
fn normalize_miss_overhead(
    input: (
        &'static Tier1Caches,
        &'static Pipeline,
        Operation<'static, GDS>,
    ),
) -> Option<CachedOperation> {
    let (caches, pipeline, operation) = input;
    let key = pipeline.key();
    let found = caches.get_operation(&key);
    assert!(found.is_none());
    caches.insert_operation(key, owned(caches, operation));
    black_box(found)
}

// One housekeeping pass. Divide by the pending inserts for the cost per miss.
#[library_benchmark]
#[bench::one_pending_insert(args = (1), setup = pending)]
#[bench::thirty_two_pending_inserts(args = (32), setup = pending)]
fn housekeeping(caches: &'static Tier1Caches) {
    caches.run_pending_tasks();
}

library_benchmark_group!(
    name = normalized_query_cache;
    benchmarks = normalize_uncached, normalize_hit, normalize_miss_overhead, housekeeping
);

main!(library_benchmark_groups = normalized_query_cache);
