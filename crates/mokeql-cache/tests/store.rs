use bytes::Bytes;
use http::HeaderMap;
use mokeql_cache::{Bypass, Cache, Key, Loaded, Policy, Status};
use serde_json::json;
use std::time::Duration;

fn key(n: u64) -> Key {
    Key::new(
        1,
        n,
        "read",
        &json!({}),
        "reader",
        &json!({}),
        [],
        &HeaderMap::new(),
    )
    .unwrap()
}

fn policy() -> Policy {
    Policy {
        ttl: Duration::from_secs(30),
        ttl_jitter_percent: 0,
        max_entry_bytes: 64,
        coalesce: true,
        headers: std::collections::BTreeSet::new(),
    }
}

#[tokio::test]
async fn only_a_complete_result_can_become_a_hit() {
    let cache = Cache::default();
    let policy = policy();
    let body = Bytes::from_static(b"rows");
    for reason in [Bypass::Error, Bypass::Partial, Bypass::Error] {
        let reply = cache
            .resolve(Ok(key(1)), &policy, vec![], move || async move {
                Loaded::Uncacheable(reason, Bytes::from_static(b"bad"))
            })
            .await;
        assert_eq!(reply.status, Status::Bypass(reason));
    }
    let result = cache
        .resolve(Ok(key(1)), &policy, vec![], || async {
            Loaded::Complete(Bytes::from_static(b"rows"))
        })
        .await;
    assert_eq!(result.status, Status::Miss);
    let hit = cache
        .resolve(Ok(key(1)), &policy, vec![], || async {
            panic!("hit executed")
        })
        .await;
    assert_eq!(hit.status, Status::Hit);
    assert_eq!(hit.body, body);
    assert_eq!(hit.body.as_ptr(), result.body.as_ptr());
}

#[tokio::test]
async fn jitter_only_shortens_the_lowest_ttl_and_fills_expire() {
    let cache = Cache::default();
    let mut p = policy();
    p.ttl_jitter_percent = 50;
    let mut shorter = false;
    let fill = || async { Loaded::Complete(Bytes::from_static(b"data")) };
    for n in 0..64 {
        let reply = cache.resolve(Ok(key(n)), &p, vec![], fill).await;
        assert!((Duration::from_secs(15)..=p.ttl).contains(&reply.ttl));
        shorter |= reply.ttl < p.ttl;
    }
    assert!(shorter);
    p.ttl = Duration::from_millis(10);
    cache.resolve(Ok(key(64)), &p, vec![], fill).await;
    tokio::time::sleep(p.ttl).await;
    assert_eq!(
        cache.resolve(Ok(key(64)), &p, vec![], fill).await.status,
        Status::Miss
    );
}

#[tokio::test]
async fn oversize_and_missing_header_bypass_and_are_counted() {
    let cache = Cache::default();
    let mut p = policy();
    let counts = std::sync::Arc::new(mokeql_cache::Counters::default());
    p.max_entry_bytes = 3;
    for reason in [Bypass::TooLarge, Bypass::TooLarge, Bypass::MissingHeader] {
        let request = if reason == Bypass::MissingHeader {
            Err(reason)
        } else {
            Ok(key(0))
        };
        let reply = cache
            .resolve(request, &p, vec![counts.clone()], || async {
                Loaded::Complete(Bytes::from_static(b"data"))
            })
            .await;
        assert_eq!(reply.status, Status::Bypass(reason));
        assert_eq!(reply.ttl, Duration::ZERO);
    }
    assert_eq!(counts.bypasses(), 3);
}

#[tokio::test]
async fn overlapping_misses_use_one_flight_unless_disabled() {
    for coalesce in [true, false] {
        let cache = Cache::default();
        let mut p = policy();
        p.coalesce = coalesce;
        let load = |text| {
            move || async move {
                tokio::task::yield_now().await;
                Loaded::Complete(Bytes::from_static(text))
            }
        };
        let (first, second) = tokio::join!(biased;
            cache.resolve(Ok(key(0)),&p,vec![],load(b"first")),
            cache.resolve(Ok(key(0)),&p,vec![],load(b"second"))
        );
        assert_eq!(first.body == second.body, coalesce);
    }
}

#[tokio::test]
async fn overlapping_generations_share_one_reservation_limit() {
    let mut p = policy();
    p.max_entry_bytes = 16_000_000;
    let bytes = Bytes::from(vec![0_u8; 16_000_000]);
    let load = || {
        let shared = bytes.clone();
        async move { Loaded::Complete(shared) }
    };
    // Each individual store is below its weighted target. Together the
    // fourth would exceed 48 MiB, irrespective of housekeeping timing.
    let generations = [Cache::default(), Cache::default(), Cache::default()];
    for cache in &generations {
        let reply = cache.resolve(Ok(key(10)), &p, vec![], load).await;
        assert_eq!(reply.status, Status::Miss);
    }
    let next = Cache::default();
    let reply = next.resolve(Ok(key(10)), &p, vec![], load).await;
    assert_eq!(reply.status, Status::Bypass(Bypass::Capacity));
}
