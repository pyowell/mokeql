use bytes::Bytes;
use http::HeaderMap;
use mokeql_cache::{Bypass, Cache, Key, Loaded, Policy, Status};
use serde_json::json;
use std::time::Duration;

fn key(n: u64) -> Key {
    epoch_key(n, 0)
}

fn epoch_key(n: u64, epoch: u64) -> Key {
    Key::new(
        1,
        epoch,
        "read",
        &json!({"id": n}),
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
        let counts = std::sync::Arc::new(mokeql_cache::Counters::default());
        let load = |text| {
            move || async move {
                tokio::task::yield_now().await;
                Loaded::Complete(Bytes::from_static(text))
            }
        };
        let (first, second) = tokio::join!(biased;
            cache.resolve(Ok(key(0)),&p,vec![counts.clone()],load(b"first")),
            cache.resolve(Ok(key(0)),&p,vec![counts.clone()],load(b"second"))
        );
        assert_eq!(first.body == second.body, coalesce);
        let mut metrics = String::new();
        mokeql_cache::write_result_cache_metrics(
            &mut metrics,
            true,
            [("M".into(), "reader", counts.as_ref())],
        );
        assert!(metrics.contains(&format!("event=\"coalesced\"}} {}", u8::from(coalesce))));
    }
}

// The two pressure tests deliberately consume most of the process-wide limit.
static PRESSURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn overlapping_generations_share_one_reservation_limit() {
    let _guard = PRESSURE.lock().await;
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
    let quota = mokeql_cache::ModelQuota::default();
    for (i, cache) in generations.iter().enumerate() {
        let reply = cache
            .resolve(
                Ok(key(10)),
                &p,
                vec![if i == 0 {
                    quota.counters()
                } else {
                    mokeql_cache::ModelQuota::default().counters()
                }],
                load,
            )
            .await;
        assert_eq!(reply.status, Status::Miss);
        if i == 0 {
            // A second role on the same model would exceed its quota, even
            // with room under both the catalog target and process limit.
            let other = cache
                .resolve(Ok(key(11)), &p, vec![quota.counters()], load)
                .await;
            assert_eq!(other.status, Status::Bypass(Bypass::Capacity));
        }
    }
    let next = Cache::default();
    let reply = next.resolve(Ok(key(10)), &p, vec![], load).await;
    assert_eq!(reply.status, Status::Bypass(Bypass::Capacity));
}

#[tokio::test]
async fn writes_free_the_previous_epochs_model_budget_before_ttl() {
    let _guard = PRESSURE.lock().await;
    let cache = Cache::default();
    let quota = mokeql_cache::ModelQuota::default();
    let counts = quota.counters();
    let mut p = policy();
    p.max_entry_bytes = 16_000_000;
    let bytes = Bytes::from(vec![0_u8; 16_000_000]);
    for epoch in 0..4 {
        for expected in [Status::Miss, Status::Hit] {
            let body = bytes.clone();
            let reply = cache
                .resolve(
                    Ok(epoch_key(1, epoch)),
                    &p,
                    vec![counts.clone()],
                    || async move { Loaded::Complete(body) },
                )
                .await;
            assert_eq!(reply.status, expected, "write epoch {epoch}");
        }
    }
    let mut metrics = String::new();
    mokeql_cache::write_result_cache_metrics(
        &mut metrics,
        true,
        [("Movies".into(), "reader", counts.as_ref())],
    );
    assert!(metrics.contains("cause=\"write\"} 3"), "{metrics}");
    assert!(metrics.contains("cause=\"size\"} 0"), "{metrics}");
    assert!(metrics.contains("cause=\"expired\"} 0"), "{metrics}");
}

#[tokio::test]
async fn late_fill_cannot_flush_the_current_epoch() {
    let cache = Cache::default();
    let p = policy();
    let load = || async { Loaded::Complete(Bytes::from_static(b"current")) };
    let stale = cache.resolve(Ok(epoch_key(1, 0)), &p, vec![], || async {
        tokio::task::yield_now().await;
        Loaded::Complete(Bytes::from_static(b"old"))
    });
    let current = cache.resolve(Ok(epoch_key(1, 1)), &p, vec![], load);
    let (old, new) = tokio::join!(biased; stale, current);
    assert_eq!(new.status, Status::Miss);
    assert_eq!(old.status, Status::Bypass(Bypass::Superseded));
    assert_eq!(
        cache
            .resolve(Ok(epoch_key(1, 1)), &p, vec![], load)
            .await
            .status,
        Status::Hit
    );
}
