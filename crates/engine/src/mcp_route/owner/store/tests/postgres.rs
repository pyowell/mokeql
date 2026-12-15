//! Real single-node connector qualification, run by cargo xtask postgres-connector.
use super::*;
use metadata_resolve::data_connectors::NdcVersion;

async fn capabilities(port: u16) -> Value {
    reqwest::get(format!("http://127.0.0.1:{port}/capabilities"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn only_explicitly_configured_postgres_advertises_leases() {
    for (port, enabled) in [(8082, false), (8083, false), (8084, true)] {
        let response = capabilities(port).await;
        assert_eq!(leases::advertised(NdcVersion::V02, &response), enabled);
        if enabled {
            assert_eq!(
                response["capabilities"]["query"]["working_sets"],
                advertisement()["capabilities"]["query"]["working_sets"]
            );
        } else {
            let (_revoke, owner) = credential("alice", 1);
            let (store, generation) = start(limits());
            let mut create = store
                .begin(generation, &owner, &session("user"))
                .unwrap()
                .with_source(qualified(port, &response));
            assert_eq!(
                create.push(&json!("x".repeat(46))).await,
                Err(Error::TempUnsupported)
            );
            assert!(create.publish().is_err());
        }
    }
}

async fn source() -> Option<leases::Qualified> {
    qualified(8084, &capabilities(8084).await)
}

fn qualified(port: u16, response: &Value) -> Option<leases::Qualified> {
    let base = format!("http://127.0.0.1:{port}").parse().unwrap();
    let dir = std::path::PathBuf::from(std::env::var_os("MOKEQL_LEASE_DIR").unwrap());
    leases::qualify(
        &[leases::Client::Postgres {
            base: &base,
            directory: &dir,
        }],
        NdcVersion::V02,
        response,
    )
}

#[tokio::test]
async fn actual_spill_preserves_memory_pages_and_retries() {
    let (_token, owner) = credential("alice", 1);
    let (_other, bob) = credential("bob", 1);
    let user = session("user");
    let mut pages = Vec::new();
    for threshold in [64, 10] {
        let (store, generation) = start(Limits {
            memory_threshold: threshold,
            max_leases: 1,
            ..limits()
        });
        let mut create = store
            .begin(generation, &owner, &user)
            .unwrap()
            .with_source(source().await);
        for row in [
            json!({"id":3}),
            json!({"z":["é",null],"a":1}),
            json!({"id":3}),
        ] {
            create.push(&row).await.unwrap();
        }
        let handle = create.publish().unwrap();
        assert_eq!(
            store
                .read_page(generation, &bob, &user, handle, 0..1)
                .await
                .map(drop),
            Err(Error::NotFound)
        );
        let mut result = Vec::new();
        for range in [0..2, 2..3, 0..2, 1..3] {
            let page = store
                .read_page(generation, &owner, &user, handle, range)
                .await
                .unwrap();
            result.push(page.as_ref().to_vec());
        }
        pages.push(result);
        store.remove(generation, &owner, &user, handle).unwrap();
    }
    assert_eq!(pages[0], pages[1]);
    assert_eq!(pages[1][1], br#"[{"id":3}]"#);
    assert_eq!(pages[1][0], pages[1][2]);
}

#[tokio::test]
async fn twelve_rows_keep_numeric_ordinals_across_pages() {
    let (_token, owner) = credential("alice", 1);
    let user = session("user");
    let mut results = Vec::new();
    for threshold in [64, 8] {
        let (store, generation) = start(Limits {
            memory_threshold: threshold,
            set_rows: 12,
            principal_rows: 12,
            max_leases: 1,
            ..limits()
        });
        let mut create = store
            .begin(generation, &owner, &user)
            .unwrap()
            .with_source(source().await);
        for value in [9, 4, 4, 7, 0, 1, 3, 2, 6, 8, 5, 0] {
            create.push(&json!(value)).await.unwrap();
        }
        let handle = create.publish().unwrap();
        let mut pages = Vec::new();
        for range in [0..4, 4..8, 8..12, 3..7, 8..12] {
            let page = store
                .read_page(generation, &owner, &user, handle, range)
                .await
                .unwrap();
            pages.push(page.as_ref().to_vec());
        }
        results.push(pages);
        store.remove(generation, &owner, &user, handle).unwrap();
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[1][2], b"[6,8,5,0]");
    assert_eq!(results[1][2], results[1][4]);
}

type Lease = Arc<dyn leases::Lease>;

async fn reserve(source: &leases::Qualified, prefix: &[u8]) -> Option<Lease> {
    let permit = Arc::new(tokio::sync::Semaphore::new(1))
        .try_acquire_owned()
        .unwrap();
    source.connector().create(prefix, permit).await.ok()
}

async fn available(source: &leases::Qualified, prefix: &[u8]) -> Lease {
    // Cleanup is asynchronous. This bound is shorter than the 4s orphan TTL.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(lease) = reserve(source, prefix).await {
                return lease;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("lease capacity did not return")
}

#[tokio::test]
async fn quota_refusals_keep_the_existing_snapshot() {
    let source = source().await.unwrap();
    assert!(
        reserve(&source, b"[1,2,3,4,5,6,7,8,9,0,1,2,3]")
            .await
            .is_none()
    );
    let wide = format!(r#"["{}"]"#, "a".repeat(124));
    assert!(
        reserve(&source, format!(r#"["{}"]"#, "a".repeat(125)).as_bytes())
            .await
            .is_none()
    );
    let first = available(&source, wide.as_bytes()).await;
    assert!(
        reserve(&source, format!(r#"["{}"]"#, "a".repeat(29)).as_bytes())
            .await
            .is_none()
    );
    let second = available(&source, b"[1,2,3,4,5,6,7,8,9,0,1,2]").await;
    assert!(reserve(&source, b"[]").await.is_none());
    assert!(second.append(12, b"5").await.is_err());
    first.release();
    let full = available(&source, b"[1,2,3,4,5,6,7,8,9,0,1,2]").await;
    assert!(reserve(&source, b"[1,2]").await.is_none());
    let other = available(&source, b"[1]").await;
    assert!(other.append(1, b"2").await.is_err());
    let mut out = [0; 32];
    let len = full.ordered_page(0..12, &mut out).await.ok().unwrap();
    assert_eq!(&out[..len], b"[1,2,3,4,5,6,7,8,9,0,1,2]");
    assert!(full.append(12, b"1").await.is_err());
    full.release();
}

#[tokio::test]
async fn explicit_drop_owner_loss_and_cancel_reclaim_before_expiry() {
    let source = source().await.unwrap();
    let blocker = available(&source, br#"["private-row-sentinel"]"#).await;
    for retire in ["drop", "revoke", "cancel", "reload"] {
        let (revoke, owner) = credential("alice", 1);
        let user = session("user");
        let (store, generation) = start(Limits {
            memory_threshold: 2,
            max_leases: 2,
            ..limits()
        });
        let mut create = store
            .begin(generation, &owner, &user)
            .unwrap()
            .with_source(self::source().await);
        create.push(&json!(1)).await.unwrap();
        let mut refused = store
            .begin(generation, &owner, &user)
            .unwrap()
            .with_source(self::source().await);
        assert_eq!(refused.push(&json!(2)).await, Err(Error::Capacity));
        assert!(refused.publish().is_err());
        if retire == "cancel" {
            drop(create);
        } else {
            let handle = create.publish().unwrap();
            match retire {
                "drop" => store.remove(generation, &owner, &user, handle).unwrap(),
                "revoke" => revoke.close(),
                _ => store.invalidate(8, &[1], None),
            }
        }
        let reclaimed = available(&source, b"[]").await;
        reclaimed.release();
        // Do not race the next iteration with an in-progress close.
        wait_for_sessions(1).await;
    }
    blocker.release();
}

// Only the disposable database created by cargo xtask postgres-connector. Observe
// physical cleanup independently of the engine's own capacity accounting.
fn postgres(sql: &str) -> String {
    let result = std::process::Command::new("docker")
        .args(["exec", "mokeql-pg", "psql", "-U", "postgres", "-XAtc", sql])
        .output()
        .unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

async fn wait_for_sessions(expected: usize) {
    let until = Instant::now() + Duration::from_secs(2);
    while postgres(
        "SELECT count(*) FROM pg_stat_activity WHERE application_name='mokeql_working_set'",
    ) != expected.to_string()
    {
        assert!(
            Instant::now() < until,
            "unexpected number of pinned connections"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn failed_renewal_cannot_revive_a_lost_session() {
    wait_for_sessions(0).await;
    let source = source().await.unwrap();
    let lease = available(&source, b"[3]").await;
    assert!(lease.ordered_page(0..1, &mut [0; 8]).await.is_ok());
    assert_eq!(
        postgres(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name='mokeql_working_set'"
        ),
        "t"
    );
    assert!(lease.prepare_renewal().await.is_err());
    assert!(lease.ordered_page(0..1, &mut [0; 8]).await.is_err());
    wait_for_sessions(0).await;
}

#[tokio::test]
async fn committed_renewal_alone_extends_the_deadline() {
    let source = source().await.unwrap();
    let retained = available(&source, b"[1]").await;
    let orphan = available(&source, b"[2]").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    for lease in [&retained, &orphan] {
        assert!(lease.ordered_page(0..1, &mut [0; 8]).await.is_ok());
    }
    drop(orphan.prepare_renewal().await.ok().unwrap());
    retained.prepare_renewal().await.ok().unwrap()()
        .ok()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2300)).await;
    wait_for_sessions(1).await;
    assert!(retained.ordered_page(0..1, &mut [0; 8]).await.is_ok());
    assert!(orphan.ordered_page(0..1, &mut [0; 8]).await.is_err());
    retained.release();
    wait_for_sessions(0).await;
}

#[tokio::test]
async fn crash_then_restart_sweeps_the_orphan_without_resuming_it() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    wait_for_sessions(0).await;
    let dir =
        std::path::PathBuf::from(std::env::var_os("MOKEQL_LEASE_DIR").unwrap()).join("restart");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let socket = dir.join("leases.sock");
    let launch = || {
        tokio::process::Command::new(std::env::var_os("MOKEQL_TEST_BINARY").unwrap())
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                "0",
                "--configuration",
            ])
            .arg(std::env::var_os("MOKEQL_TEST_METADATA").unwrap())
            .env("MOKEQL_LEASE_DIR", &dir)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let connect = || async {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(mut stream) = UnixStream::connect(&socket).await {
                    stream.write_u32(3).await.unwrap();
                    stream.write_all(b"[1]").await.unwrap();
                    assert_eq!(stream.read_u32().await.unwrap(), 4);
                    return stream;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap()
    };
    let mut child = launch();
    let mut stale = connect().await;
    wait_for_sessions(1).await;
    child.kill().await.unwrap();
    assert!(socket.exists());
    let mut restarted = launch();
    let mut fresh = connect().await;
    assert!(stale.read_u8().await.is_err());
    wait_for_sessions(1).await;
    // Simulate a silent owner crash with an open fd. No client timeout
    // or further traffic can help the connector reap this orphan.
    assert!(
        tokio::time::timeout(Duration::from_secs(6), fresh.read_u8())
            .await
            .unwrap()
            .is_err()
    );
    wait_for_sessions(0).await;
    restarted.kill().await.unwrap();
}

#[tokio::test]
async fn sweep_frees_a_broken_idle_lease_before_the_deadline() {
    wait_for_sessions(0).await;
    let source = source().await.unwrap();
    let abandoned = available(&source, b"[1,2,3,4,5,6,7,8,9,0,1,2]").await;
    assert_eq!(
        postgres(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name='mokeql_working_set'"
        ),
        "t"
    );
    let replacement = available(&source, b"[1,2,3,4,5,6,7,8,9,0,1,2]").await;
    replacement.release();
    abandoned.release();
    wait_for_sessions(0).await;
}

#[tokio::test]
async fn ordinary_requests_validate_the_mokeql_version_header() {
    let client = reqwest::Client::new();
    for port in [8083, 8084] {
        let response = client
            .get(format!("http://127.0.0.1:{port}/capabilities"))
            .header("x-mokeql-ndc-version", "0.3.0")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
}

#[tokio::test]
async fn refuses_ambiguous_ordinals_and_partial_ranges() {
    let source = source().await.unwrap();
    let gap = available(&source, b"[1]").await;
    assert!(gap.append(2, b"3").await.is_err());
    let snapshot = available(&source, b"[1]").await;
    let mut bytes = [0; 8];
    assert!(snapshot.ordered_page(0..2, &mut bytes).await.is_err());
    let sealed = available(&source, b"[1]").await;
    assert!(sealed.ordered_page(0..1, &mut bytes).await.is_ok());
    assert!(sealed.append(1, b"2").await.is_err());
    wait_for_sessions(0).await;
}

#[tokio::test]
async fn refuses_unaffordable_frames_before_reading_the_payload() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let source = source().await.unwrap();
    let full = available(&source, format!(r#"["{}"]"#, "a".repeat(124)).as_bytes()).await;
    let dir = std::path::PathBuf::from(std::env::var_os("MOKEQL_LEASE_DIR").unwrap());
    let mut pending = tokio::net::UnixStream::connect(dir.join("leases.sock"))
        .await
        .unwrap();
    // 128 bytes are already in use. Only 32 of the 160 bytes remain.
    pending.write_u32(33).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), pending.read_u8())
            .await
            .unwrap()
            .is_err()
    );
    full.release();
    wait_for_sessions(0).await;
}

#[tokio::test]
async fn the_transport_must_fit_the_node_budget() {
    // Two 32 KiB store buffers would fit, but their transport copies would not.
    let tight = Limits {
        set_bytes: 32768,
        memory_threshold: 64,
        max_leases: 1,
        node_bytes: 100 * 1024,
        ..limits()
    };
    assert!(Store::start(1, &[1], 7, Some(tight), None).is_none());
}

#[tokio::test]
async fn loss_after_prepare_fences_commit_and_discards_the_permit() {
    wait_for_sessions(0).await;
    let source = source().await.unwrap();
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let lease = source
        .connector()
        .create(b"[1]", slots.clone().try_acquire_owned().unwrap())
        .await
        .ok()
        .unwrap();
    assert!(lease.ordered_page(0..1, &mut [0; 8]).await.is_ok());
    let commit = lease.prepare_renewal().await.ok().unwrap();
    assert_eq!(
        postgres(
            "SELECT pg_terminate_backend(pid, 1000) FROM pg_stat_activity WHERE application_name='mokeql_working_set'"
        ),
        "t"
    );
    // Local publication may race a lost acknowledgement. No subsequent send
    // may succeed and disposal must finish without waiting for expiry.
    let _ = commit();
    let _returned = tokio::time::timeout(Duration::from_millis(750), slots.acquire())
        .await
        .unwrap()
        .unwrap();
    assert!(!lease.live());
    assert!(lease.ordered_page(0..1, &mut [0; 8]).await.is_err());
}
