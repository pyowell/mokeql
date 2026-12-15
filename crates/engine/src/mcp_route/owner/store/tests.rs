use super::*;
use crate::owner::{Lifetime, Principal, Revoker, Signal};
use serde_json::json;
use std::time::{Duration, SystemTime};

fn all(rows: &[u8]) -> Result<&[u8], Error> {
    match rows {
        [b'[', .., b']'] => Ok(rows),
        _ => Err(Error::Unavailable),
    }
}

fn empty(store: &Store, generation: Generation, owner: &Credential, user: &Session) -> Handle {
    store
        .begin(generation, owner, user)
        .unwrap()
        .publish()
        .unwrap()
}

fn limits() -> Limits {
    Limits {
        set_rows: 3,
        max_leases: 0,
        set_bytes: 64,
        memory_threshold: 48,
        principal_sets: 2,
        principal_rows: 4,
        principal_bytes: 64,
        node_bytes: 128 * 1024,
    }
}

#[tokio::test]
async fn only_the_sole_configured_node_can_admit_work() {
    assert!(Store::start(1, &[1], 7, None, None).is_none());
    for nodes in [&[][..], &[2], &[1, 2], &[1, 1]] {
        assert!(Store::start(1, nodes, 7, Some(limits()), None).is_none());
    }
    let store = Store::start(1, &[1], 7, Some(limits()), None).unwrap();
    assert!(store.generation(1, 7).is_ok());
    assert_eq!(store.generation(2, 7), Err(Error::Unavailable));
    assert_eq!(store.generation(1, 6), Err(Error::Unavailable));
}

fn credential(subject: &str, marker: u8) -> (Revoker, Credential) {
    let (revoke, signal) = Signal::new(SystemTime::now() + Duration::from_secs(3600));
    (
        revoke,
        Credential {
            principal: Principal::from_verified("issuer", subject).unwrap(),
            binding: blake3::hash(&[marker]),
            lifetime: Lifetime::token(signal),
        },
    )
}

fn session(role: &str) -> Session {
    serde_json::from_value(json!({"role":role, "variables":{}})).unwrap()
}

fn start(limits: Limits) -> (Store, Generation) {
    let store = Store::start(1, &[1], 7, Some(limits), None).unwrap();
    let generation = store.generation(1, 7).unwrap();
    (store, generation)
}

#[tokio::test]
async fn complete_ordered_snapshot_is_private_to_its_creator_until_drop() {
    let (store, generation) = start(limits());
    let (_token, owner) = credential("alice", 1);
    let (_other, bob) = credential("bob", 1);
    let (_refresh, refreshed) = credential("alice", 2);
    let user = session("user");
    let mut create = store.begin(generation, &owner, &user).unwrap();
    for id in [3, 1, 3] {
        create.push(&json!({"id":id})).await.unwrap();
    }
    let handle = create.publish().unwrap();
    for (who, role) in [(&bob, "user"), (&refreshed, "user"), (&owner, "staff")] {
        assert_eq!(
            store
                .read(generation, who, &session(role), handle, all)
                .map(drop),
            Err(Error::NotFound)
        );
        assert_eq!(
            store.remove(generation, who, &session(role), handle),
            Err(Error::NotFound)
        );
    }
    store
        .read(generation, &owner, &user, handle, |rows| {
            assert_eq!(rows, br#"[{"id":3},{"id":1},{"id":3}]"#);
            Ok(rows)
        })
        .unwrap();
    store.remove(generation, &owner, &user, handle).unwrap();
    assert_eq!(
        store.read(generation, &owner, &user, handle, all).map(drop),
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn simultaneous_creates_share_one_quota_across_credentials_and_roles() {
    let (store, generation) = start(limits());
    let barrier = std::sync::Barrier::new(8);
    let credentials: Vec<_> = (1..=8).map(|id| credential("alice", id)).collect();
    let admitted = std::thread::scope(|scope| {
        let attempts: Vec<_> = credentials
            .iter()
            .enumerate()
            .map(|(i, (_, owner))| {
                let (store, barrier) = (&store, &barrier);
                scope.spawn(move || {
                    let user = session(if i % 2 == 0 { "user" } else { "staff" });
                    barrier.wait();
                    store.begin(generation, owner, &user)
                })
            })
            .collect();
        attempts
            .into_iter()
            .filter_map(|attempt| match attempt.join().unwrap() {
                Ok(create) => Some(create),
                Err(Error::Quota) => None,
                Err(error) => panic!("unexpected refusal {error:?}"),
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(admitted.len(), 2);
    let (_token, owner) = credential("alice", 9);
    let user = session("user");
    assert!(matches!(
        store.begin(generation, &owner, &user),
        Err(Error::Quota)
    ));
    let (_other, bob) = credential("bob", 1);
    store
        .begin(generation, &bob, &user)
        .unwrap()
        .publish()
        .unwrap();
    drop(admitted);
    store
        .begin(generation, &owner, &user)
        .unwrap()
        .publish()
        .unwrap();
}

#[tokio::test]
async fn reserve_framed_utf8_rows_before_growth_and_never_publish_a_prefix() {
    let (_token, owner) = credential("alice", 1);
    let user = session("user");
    for (limits, row, refusal) in [
        (
            Limits {
                set_rows: 1,
                ..limits()
            },
            json!(1),
            Error::TooLarge,
        ),
        (
            Limits {
                set_bytes: 9,
                memory_threshold: 9,
                ..limits()
            },
            json!(1),
            Error::TooLarge,
        ),
        (
            Limits {
                memory_threshold: 9,
                ..limits()
            },
            json!(1),
            Error::TempUnsupported,
        ),
        (
            Limits {
                principal_rows: 1,
                ..limits()
            },
            json!(1),
            Error::Quota,
        ),
        (
            Limits {
                principal_bytes: 11,
                ..limits()
            },
            json!(1),
            Error::Quota,
        ),
    ] {
        let (store, generation) = start(limits);
        let mut create = store.begin(generation, &owner, &user).unwrap();
        create.push(&json!(["é"])).await.unwrap(); // [["é"]] occupies eight UTF-8 bytes
        let _pending = store.begin(generation, &owner, &user).unwrap();
        assert_eq!(create.push(&row).await, Err(refusal));
        assert!(create.publish().is_err());
        store
            .begin(generation, &owner, &user)
            .unwrap()
            .publish()
            .unwrap();
    }
}

#[tokio::test]
async fn full_node_refuses_without_eviction_and_reuses_freed_capacity() {
    let (store, generation) = start(Limits {
        node_bytes: 16 * 1024,
        set_bytes: 4096,
        memory_threshold: 4096,
        ..limits()
    });
    let (_token, owner) = credential("alice", 1);
    let (_other, bob) = credential("bob", 1);
    let user = session("user");
    let pending = store.begin(generation, &owner, &user).unwrap();
    assert!(matches!(
        store.begin(generation, &bob, &user),
        Err(Error::Capacity)
    ));
    let handle = pending.publish().unwrap();
    assert!(matches!(
        store.begin(generation, &bob, &user),
        Err(Error::Capacity)
    ));
    store
        .read(generation, &owner, &user, handle, |rows| {
            assert_eq!(rows, b"[]");
            Ok(rows)
        })
        .unwrap();
    store.remove(generation, &owner, &user, handle).unwrap();
    store
        .begin(generation, &bob, &user)
        .unwrap()
        .publish()
        .unwrap();
    assert!(
        Store::start(
            1,
            &[1],
            7,
            Some(Limits {
                memory_threshold: 1,
                ..limits()
            }),
            None
        )
        .is_none()
    );
    assert!(
        Store::start(
            1,
            &[1],
            7,
            Some(Limits {
                node_bytes: 1,
                ..limits()
            }),
            None
        )
        .is_none()
    );
}

#[tokio::test]
async fn reload_permission_change_restart_and_drain_fence_old_work() {
    let (_token, alice) = credential("alice", 1);
    let (_other, bob) = credential("bob", 2);
    let user = session("user");
    for next_metadata in [Some(8), Some(7), None] {
        let (store, old) = start(limits());
        let handle = store.begin(old, &alice, &user).unwrap().publish().unwrap();
        let pending = store.begin(old, &bob, &user).unwrap();
        let (other, fresh) = start(limits());
        assert!(other.begin(old, &alice, &user).is_err());
        assert!(store.read(fresh, &alice, &user, handle, all).is_err());
        assert!(other.read(fresh, &alice, &user, handle, all).is_err());
        if let Some(version) = next_metadata {
            store.invalidate(version, &[1], None);
            let new = store.generation(1, version).unwrap();
            assert_ne!(old, new);
            assert_eq!(
                store.read(new, &alice, &user, handle, all).map(drop),
                Err(Error::NotFound)
            );
            store.begin(new, &bob, &user).unwrap().publish().unwrap();
        } else {
            store.drain();
            store.invalidate(8, &[1], None);
            assert!(store.generation(1, 8).is_err());
        }
        assert!(pending.publish().is_err());
        assert!(store.read(old, &alice, &user, handle, all).is_err());
        assert!(store.begin(old, &bob, &user).is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn owner_loss_fences_pending_creates_and_releases_quota_without_grace() {
    use Loss::{Disconnect, Expire, Logout, Revoke};
    enum Loss {
        Revoke,
        Logout,
        Disconnect,
        Expire,
    }
    let user = session("user");
    for loss in [Revoke, Logout, Disconnect, Expire] {
        let (store, generation) = start(limits());
        let (revoke, mut owner) = credential("alice", 1);
        let (logout, login) = Signal::new(SystemTime::now() + Duration::from_secs(60));
        owner.lifetime = owner.lifetime.in_session([7; 32], login);
        let handle = empty(&store, generation, &owner, &user);
        let pending = store.begin(generation, &owner, &user).unwrap();
        match loss {
            Revoke => revoke.close(),
            Logout => logout.close(),
            Disconnect => drop(revoke),
            Expire => tokio::time::advance(Duration::from_secs(60)).await,
        }
        assert!(
            store
                .read(generation, &owner, &user, handle, |_| panic!("stale read"))
                .is_err()
        );
        assert!(pending.publish().is_err());
        assert!(store.begin(generation, &owner, &user).is_err());
        let (_fresh, other) = credential("alice", 2);
        for _ in 0..2 {
            store
                .begin(generation, &other, &user)
                .unwrap()
                .publish()
                .unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn idle_retirement_needs_no_traffic_and_only_a_successful_read_renews() {
    let (store, generation) = start(limits());
    let (revoke, owner) = credential("alice", 1);
    let user = session("user");
    let handle = empty(&store, generation, &owner, &user);
    let second = empty(&store, generation, &owner, &user);
    tokio::time::advance(Duration::from_secs(14 * 60)).await;
    store.read(generation, &owner, &user, handle, all).unwrap();
    assert!(
        store
            .read(generation, &owner, &session("staff"), second, all)
            .is_err()
    );
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    assert_eq!(store.occupied_slots(), 1);
    assert!(store.read(generation, &owner, &user, second, all).is_err());
    tokio::time::advance(Duration::from_secs(14 * 60)).await;
    assert!(store.read(generation, &owner, &user, handle, all).is_err());
    let _pending = store.begin(generation, &owner, &user).unwrap();
    store
        .begin(generation, &owner, &user)
        .unwrap()
        .publish()
        .unwrap();
    tokio::task::yield_now().await;
    assert_eq!(store.occupied_slots(), 2);
    revoke.close();
    tokio::task::yield_now().await;
    assert_eq!(store.occupied_slots(), 0);
}

#[tokio::test]
async fn final_typed_variables_are_canonical_without_collapsing_distinct_grants() {
    let (store, generation) = start(limits());
    let (_token, owner) = credential("alice", 1);
    let grants = |value| {
        serde_json::from_value::<Session>(json!({
            "role":"user", "variables":{"x-mokeql-grants":value}
        }))
        .unwrap()
    };
    let original = grants(json!({"Parsed":{"ids":[1,2],"other":null}}));
    let handle = store
        .begin(generation, &owner, &original)
        .unwrap()
        .publish()
        .unwrap();
    for changed in [
        json!({"Parsed":{"ids":[2,1],"other":null}}),
        json!({"Parsed":{"ids":[1,2]}}),
        json!({"Parsed":{"ids":["1","2"],"other":null}}),
        json!({"Unparsed":"{\"ids\":[1,2],\"other\":null}"}),
    ] {
        assert_eq!(
            store
                .read(generation, &owner, &grants(changed), handle, all)
                .map(drop),
            Err(Error::NotFound)
        );
    }
    let reordered = grants(json!({"Parsed":{"other":null,"ids":[1,2]}}));
    store
        .read(generation, &owner, &reordered, handle, all)
        .unwrap();
}

#[tokio::test]
async fn revocation_waits_for_an_active_read_commit_and_fences_the_next() {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};

    let (store, generation) = start(limits());
    let (revoke, owner) = credential("alice", 1);
    let user = session("user");
    let handle = empty(&store, generation, &owner, &user);
    // Even a stale authority replaying the same binding with a fresh signal
    // cannot revive a snapshot whose stored lifetime ended.
    let (_replacement, replay) = credential("alice", 1);
    let (started, closing) = sync_channel(0);
    let (finished, closed) = sync_channel(1);
    std::thread::scope(|scope| {
        store
            .read(generation, &owner, &user, handle, |rows| {
                scope.spawn(move || {
                    started.send(()).unwrap();
                    revoke.close();
                    finished.send(()).unwrap();
                });
                closing.recv().unwrap();
                assert_eq!(
                    closed.recv_timeout(Duration::from_millis(50)),
                    Err(RecvTimeoutError::Timeout)
                );
                Ok(rows)
            })
            .unwrap();
        closed.recv().unwrap();
    });
    assert_eq!(
        store
            .read(generation, &replay, &user, handle, all)
            .map(drop),
        Err(Error::NotFound)
    );
    assert_eq!(
        store.read(generation, &owner, &user, handle, all).map(drop),
        Err(Error::NotFound)
    );
}

#[tokio::test(start_paused = true)]
async fn an_aborted_page_commit_cannot_renew_the_set() {
    let (store, generation) = start(limits());
    let (_token, owner) = credential("alice", 1);
    let user = session("user");
    let handle = empty(&store, generation, &owner, &user);
    tokio::time::advance(Duration::from_secs(899)).await;
    let result = store.read(generation, &owner, &user, handle, |_| {
        Err(Error::Unavailable)
    });
    assert_eq!(result.map(drop), Err(Error::Unavailable));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(
        store.remove(generation, &owner, &user, handle),
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn adding_a_second_node_permanently_disables_the_live_store() {
    let (store, generation) = start(limits());
    let (_revoke, owner) = credential("alice", 1);
    let user = session("user");
    let handle = empty(&store, generation, &owner, &user);
    let pending = store.begin(generation, &owner, &user).unwrap();
    store.invalidate(8, &[1, 2], None);
    assert_eq!(store.occupied_slots(), 0);
    assert!(pending.publish().is_err());
    assert!(store.read(generation, &owner, &user, handle, all).is_err());
    assert!(store.begin(generation, &owner, &user).is_err());
    store.invalidate(9, &[1], None);
    assert_eq!(store.generation(1, 9), Err(Error::Unavailable));
}

#[tokio::test]
async fn outstanding_pages_stay_charged_over_reload_until_delivery_finishes() {
    let (store, generation) = start(Limits {
        node_bytes: 16 * 1024,
        set_bytes: 4096,
        memory_threshold: 4096,
        ..limits()
    });
    let (_token, owner) = credential("alice", 1);
    let user = session("user");
    let handle = empty(&store, generation, &owner, &user);
    let page = store.read(generation, &owner, &user, handle, all).unwrap();
    assert_eq!(page.as_ref(), b"[]");
    store.invalidate(8, &[1], None);
    let fresh = store.generation(1, 8).unwrap();
    let next = store
        .begin(fresh, &owner, &user)
        .unwrap()
        .publish()
        .unwrap();
    assert!(matches!(
        store.read(fresh, &owner, &user, next, all),
        Err(Error::Capacity)
    ));
    drop(page);
    assert_eq!(
        store
            .read(fresh, &owner, &user, next, all)
            .unwrap()
            .as_ref(),
        b"[]"
    );
}

#[test]
fn crossing_an_idle_or_owner_deadline_during_page_selection_denies_delivery() {
    // Drive only the clock during selection, never the retirement task.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    let _entered = runtime.enter();
    for expiry in [60, 3600] {
        let (store, generation) = start(limits());
        let (_token, mut owner) = credential("alice", 1);
        let (_logout, login) = Signal::new(SystemTime::now() + Duration::from_secs(expiry));
        owner.lifetime = owner.lifetime.in_session([7; 32], login);
        let user = session("user");
        let handle = empty(&store, generation, &owner, &user);
        let page = store.read(generation, &owner, &user, handle, |rows| {
            runtime
                .handle()
                .block_on(tokio::time::advance(Duration::from_secs(expiry.min(900))));
            Ok(rows)
        });
        assert_eq!(page.map(drop), Err(Error::NotFound));
    }
}

#[tokio::test]
async fn failed_store_stays_unavailable_through_reload_and_drain() {
    let (store, generation) = start(limits());
    let (_token, owner) = credential("alice", 1);
    let user = session("user");
    let handle = empty(&store, generation, &owner, &user);
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = store.read(generation, &owner, &user, handle, |_| {
            panic!("aborted selection")
        });
    }));
    assert!(panic.is_err());
    assert_eq!(store.generation(1, 7), Err(Error::Unavailable));
    store.invalidate(8, &[1], None);
    store.drain();
    assert_eq!(store.generation(1, 8), Err(Error::Unavailable));
}

#[tokio::test]
async fn changeable_entitlements_disable_both_stores_even_on_reload() {
    use mokeql_metadata::entitlements::Source;
    for source in [
        json!({"model":{"name":"grants"}}),
        json!({"api":{"url":"https://example.com","bearerToken":{"valueFromEnv":"MOKEQL_TEST_TOKEN"}}}),
    ] {
        let source: Source = serde_json::from_value(source).unwrap();
        let kind = crate::EngineState::source_kind(&source);
        assert!(Store::start(1, &[1], 7, Some(limits()), Some(kind)).is_none());
        let (store, _) = start(limits());
        store.invalidate(8, &[1], Some(kind));
        assert_eq!(store.generation(1, 8), Err(Error::Unavailable));
    }
}

#[tokio::test]
async fn postgres_v02_refuses_spill_even_if_metadata_claims_lease_support() {
    use execute::ndc::client::{Configuration, leases};
    use metadata_resolve::data_connectors::NdcVersion;
    let fixture: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/execute/common_metadata/postgres_connector_ndc_v02_schema.json"
    )))
    .unwrap();
    let connector = &fixture["subgraphs"][0]["objects"][0]["definition"];
    let capabilities = &connector["schema"]["capabilities"];
    let url = connector["url"]["singleUrl"]["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let client = Configuration {
        base_path: &url,
        client: reqwest::Client::new(),
        headers: std::borrow::Cow::Owned(reqwest::header::HeaderMap::new()),
        response_size_limit: None,
        flights: None,
    };
    assert!(!leases::advertised(NdcVersion::V02, capabilities));
    for response in [capabilities, &advertisement()] {
        let (store, generation) = start(limits());
        let (_token, owner) = credential("alice", 1);
        let mut create = store
            .begin(generation, &owner, &session("user"))
            .unwrap()
            .with_source(leases::qualify(
                &[leases::Client::Query(&client)],
                NdcVersion::V02,
                response,
            ));
        assert_eq!(
            create.push(&json!("x".repeat(46))).await,
            Err(Error::TempUnsupported)
        );
        assert!(create.publish().is_err());
    }
}

fn advertisement() -> Value {
    json!({"version":"0.2.0","capabilities":{"query":{"working_sets":{
        "create":{}, "ordered_page":{}, "renew":{}, "drop":{}
    }}}})
}

mod temp;

#[cfg(all(unix, feature = "postgres-leases"))]
mod postgres;
