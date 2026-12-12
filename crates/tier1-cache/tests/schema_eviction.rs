//! Run in a separate process. Moka defers destruction of evicted entries
//! while other threads are reading caches in the same epoch (#220).
#[path = "../benches/support/mod.rs"]
mod support;

use std::sync::Arc;

use graphql_frontend::{NormalizedRequest, parse_and_normalize_request};
use support::Pipeline;
use tier1_cache::persisted::{Digest, Persisted};
use tier1_cache::{CachedOperation, NormalizedKey, Tier1Caches};

fn normalize(
    caches: &Tier1Caches,
    input: &Pipeline,
    persisted: Option<Persisted>,
) -> CachedOperation {
    match parse_and_normalize_request(
        Some(caches),
        &input.schema,
        &input.session,
        &input.request,
        persisted,
        &input.metadata.runtime_flags,
    )
    .unwrap()
    .unwrap()
    {
        NormalizedRequest::Cached(operation) => operation,
        NormalizedRequest::Uncached(_) => panic!("caches were given"),
    }
}

#[test]
fn evicted_hits_keep_their_schema_until_the_last_reader_finishes() {
    let mut input = support::pipeline("simple_select_variables");
    let retired = Arc::downgrade(&input.schema);
    let caches = Tier1Caches::new(Arc::clone(&input.schema));

    // Two entries fit under the byte bound, three do not.
    input.request.query.push_str(&" ".repeat(240_000));
    let digest = Digest::of(&input.request.query);
    let text_key = input.key();
    let id_key =
        NormalizedKey::for_id("admin", None, &digest, input.request.variables.as_ref()).unwrap();
    let first = normalize(&caches, &input, None);
    let registered = normalize(
        &caches,
        &input,
        Some(Persisted {
            digest,
            registers: true,
        }),
    );
    caches.run_pending_tasks();
    let text = caches.get_operation(&text_key).unwrap();
    let (id, _) = caches.get_id_operation(&id_key).unwrap();
    assert!(Arc::ptr_eq(&text, &first));
    assert!(Arc::ptr_eq(&id, &registered));
    drop((first, registered));

    // Make new candidates hotter than the old hits for TinyLFU admission.
    // Shrink the padding so either victim alone makes room for a candidate.
    input.request.query.truncate(225_000);
    for n in 2..=6 {
        input.request.variables =
            Some(serde_json::from_value(serde_json::json!({ "authorId": n })).unwrap());
        let candidate = input.key();
        for _ in 0..8 {
            assert!(caches.get_operation(&candidate).is_none());
        }
        caches.run_pending_tasks();
        normalize(&caches, &input, None);
        caches.run_pending_tasks();
    }
    assert!(caches.get_operation(&text_key).is_none());
    assert!(caches.get_id_operation(&id_key).is_none());
    drop(caches);
    drop(input);

    assert!(retired.upgrade().is_some());
    assert_eq!(text.operation(), id.operation());
    drop(text);
    assert!(retired.upgrade().is_some());
    let field = &id.operation().selection_set.fields[0];
    assert!(matches!(
        field.field_call().unwrap().info.generic,
        graphql_schema::Annotation::Output(_)
    ));
    drop(id);
    assert!(retired.upgrade().is_none());
}
