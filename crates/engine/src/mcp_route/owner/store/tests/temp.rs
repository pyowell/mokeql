use super::*;
use metadata_resolve::data_connectors::NdcVersion;

#[test]
fn all_four_operations_are_required_even_with_a_lease_client() {
    let connector = Fake::default();
    assert!(connector.source(&advertisement()).is_some());
    for op in ["create", "ordered_page", "renew", "drop"] {
        let mut response = advertisement();
        response["capabilities"]["query"]["working_sets"][op] = Value::Null;
        assert!(connector.source(&response).is_none());
    }
    assert!(!leases::advertised(NdcVersion::V01, &advertisement()));
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Database>>);

impl Fake {
    fn client(&self) -> leases::Client<'_> {
        leases::Client::Test(Arc::new(self.clone()))
    }

    fn source(&self, response: &Value) -> Option<leases::Qualified> {
        leases::qualify(&[self.client()], NdcVersion::V02, response)
    }
}

#[tokio::test]
async fn ordered_pages_and_retries_match_memory_across_the_spill() {
    let (_token, owner) = credential("alice", 1);
    let user = session("user");
    let connector = Fake::default();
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
            .with_source(connector.source(&advertisement()));
        create.push(&json!({"id":3})).await.unwrap();
        assert_eq!(connector.live(), 0);
        create.push(&json!({"key":["é",null]})).await.unwrap();
        create.push(&json!({"id":3})).await.unwrap();
        let handle = create.publish().unwrap();
        assert_eq!(connector.live(), usize::from(threshold == 10));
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
        assert_eq!(connector.live(), 0);
    }
    assert_eq!(pages[0], pages[1]);
    assert_eq!(pages[1][0], r#"[{"id":3},{"key":["é",null]}]"#.as_bytes());
    assert_eq!(pages[1][1], br#"[{"id":3}]"#);
    assert_eq!(pages[1][0], pages[1][2]);
}

use leases::{Failure, Lease, Reply};
use std::collections::HashMap;
use tokio::sync::OwnedSemaphorePermit;

#[derive(Default)]
struct Database {
    pause_renew: Option<Arc<tokio::sync::Notify>>,
    short_page: bool,
    disconnected: bool,
    fail_renew: bool,
    next: usize,
    tables: HashMap<usize, Table>,
}

struct Table {
    expires: Instant,
    rows: Vec<Value>,
    _permit: OwnedSemaphorePermit,
}

struct Connection {
    db: Fake,
    id: usize,
}

impl Fake {
    async fn send(&self) -> impl Send + use<> {
        let url = format!("https://example.com/{:p}", Arc::as_ptr(&self.0))
            .parse()
            .unwrap();
        leases::test_send(&url).await
    }

    fn live(&self) -> usize {
        self.0.lock().unwrap().tables.len()
    }
}

impl leases::Connector for Fake {
    fn create<'a>(
        &'a self,
        prefix: &'a [u8],
        permit: OwnedSemaphorePermit,
    ) -> Reply<'a, Arc<dyn Lease>> {
        Box::pin(async move {
            let _send = self.send().await;
            let mut db = self.0.lock().unwrap();
            db.next += 1;
            let id = db.next;
            let mut expires = Instant::now() + LEASE_TTL;
            db.tables.insert(
                id,
                Table {
                    expires,
                    rows: serde_json::from_slice(prefix).map_err(|_| Failure)?,
                    _permit: permit,
                },
            );
            let remote = self.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep_until(expires).await;
                    let mut db = remote.0.lock().unwrap();
                    let Some(table) = db.tables.get(&id) else {
                        return;
                    };
                    expires = table.expires;
                    if expires <= Instant::now() {
                        db.tables.remove(&id);
                        return;
                    }
                }
            });
            Ok(Arc::new(Connection {
                db: self.clone(),
                id,
            }) as Arc<dyn Lease>)
        })
    }
}

impl Lease for Connection {
    fn live(&self) -> bool {
        self.db
            .0
            .lock()
            .unwrap()
            .tables
            .get(&self.id)
            .is_some_and(|table| table.expires > Instant::now())
    }

    fn append<'a>(&'a self, ordinal: usize, row: &'a [u8]) -> Reply<'a, ()> {
        Box::pin(async move {
            let _send = self.db.send().await;
            let mut db = self.db.0.lock().unwrap();
            let table = db.tables.get_mut(&self.id).ok_or(Failure)?;
            if ordinal != table.rows.len() {
                return Err(Failure);
            }
            table
                .rows
                .push(serde_json::from_slice(row).map_err(|_| Failure)?);
            Ok(())
        })
    }

    fn ordered_page<'a>(
        &'a self,
        range: std::ops::Range<usize>,
        mut output: &'a mut [u8],
    ) -> Reply<'a, usize> {
        Box::pin(async move {
            let _send = self.db.send().await;
            let db = self.db.0.lock().unwrap();
            let table = db.tables.get(&self.id).ok_or(Failure)?;
            if db.short_page {
                output[..2].copy_from_slice(b"[]");
                return Ok(2);
            }
            let len = output.len();
            serde_json::to_writer(&mut output, table.rows.get(range).ok_or(Failure)?)
                .map_err(|_| Failure)?;
            Ok(len - output.len())
        })
    }

    fn prepare_renewal(&self) -> Reply<'_, leases::Renewal<'_>> {
        Box::pin(async {
            let _send = self.db.send().await;
            let pause = self.db.0.lock().unwrap().pause_renew.clone();
            if let Some(resume) = pause {
                resume.notified().await;
            }
            if self.db.0.lock().unwrap().fail_renew {
                return Err(Failure);
            }
            let commit: leases::Renewal<'_> = Box::new(|| {
                let mut db = self.db.0.lock().unwrap();
                let table = db.tables.get_mut(&self.id).ok_or(Failure)?;
                if table.expires <= Instant::now() {
                    return Err(Failure);
                }
                table.expires = Instant::now() + LEASE_TTL;
                Ok(())
            });
            Ok(commit)
        })
    }

    fn release(&self) {
        let mut db = self.db.0.lock().unwrap();
        if !db.disconnected {
            db.tables.remove(&self.id);
        }
    }
}

fn enabled() -> (Store, Generation) {
    start(Limits {
        memory_threshold: 2,
        max_leases: 1,
        ..limits()
    })
}

async fn spill<'a>(
    store: &'a Store,
    generation: Generation,
    owner: &Credential,
    db: &Fake,
) -> Result<Create<'a>, Error> {
    let mut create = store
        .begin(generation, owner, &session("user"))?
        .with_source(db.source(&advertisement()));
    create.push(&json!({"id":1})).await?;
    Ok(create)
}

#[tokio::test(start_paused = true)]
async fn revocation_reclaims_a_lease_without_traffic_and_cancellation_releases_the_slot() {
    let (store, generation) = enabled();
    let (revoke, owner) = credential("alice", 1);
    let db = Fake::default();
    let pending = spill(&store, generation, &owner, &db).await.unwrap();
    assert_eq!(db.live(), 1);
    drop(pending);
    assert_eq!(db.live(), 0);
    spill(&store, generation, &owner, &db)
        .await
        .unwrap()
        .publish()
        .unwrap();
    revoke.close();
    tokio::task::yield_now().await;
    assert_eq!(db.live(), 0);
}

#[tokio::test]
async fn losing_a_lease_or_failing_to_renew_permanently_invalidates_the_handle() {
    for lost in [true, false] {
        let (store, generation) = enabled();
        let (_token, owner) = credential("alice", 1);
        let db = Fake::default();
        let handle = spill(&store, generation, &owner, &db)
            .await
            .unwrap()
            .publish()
            .unwrap();
        if lost {
            db.0.lock().unwrap().tables.clear();
        } else {
            db.0.lock().unwrap().fail_renew = true;
        }
        let user = session("user");
        assert_eq!(
            store
                .read_page(generation, &owner, &user, handle, 0..1)
                .await
                .map(drop),
            Err(Error::NotFound)
        );
        assert_eq!(db.live(), 0);
        assert_eq!(
            store.remove(generation, &owner, &user, handle),
            Err(Error::NotFound)
        );
    }
}

const LEASE_TTL: Duration = Duration::from_secs(16 * 60);

#[tokio::test(start_paused = true)]
async fn connector_timeout_reclaims_an_orphan_after_owner_crash() {
    let (store, generation) = enabled();
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    spill(&store, generation, &owner, &db)
        .await
        .unwrap()
        .publish()
        .unwrap();
    // Lose the entire engine, including any release messages.
    db.0.lock().unwrap().disconnected = true;
    drop(store);
    tokio::time::advance(LEASE_TTL.checked_sub(Duration::from_secs(1)).unwrap()).await;
    assert_eq!(db.live(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(db.live(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_live_lease_consumes_no_send_permits_and_reload_fences_a_blocked_read() {
    use futures_util::FutureExt as _;
    let (store, generation) = enabled();
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    let handle = spill(&store, generation, &owner, &db)
        .await
        .unwrap()
        .publish()
        .unwrap();
    assert!(matches!(
        spill(&store, generation, &owner, &db).await,
        Err(Error::Capacity)
    ));
    let mut sends = Vec::new();
    for _ in 0..engine_types::ConnectorLimits::DEFAULT.max_concurrency {
        sends.push(db.send().now_or_never().expect("only a lease is held"));
    }
    let user = session("user");
    let mut read = Box::pin(store.read_page(generation, &owner, &user, handle, 0..1));
    assert!(futures_util::poll!(&mut read).is_pending());
    store.invalidate(8, &[1], None);
    drop(sends);
    assert!(read.await.is_err());
    assert_eq!(db.live(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_engine_idle_deadline_wins_over_a_longer_lease_and_a_cancelled_read() {
    let (store, generation) = enabled();
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    let handle = spill(&store, generation, &owner, &db)
        .await
        .unwrap()
        .publish()
        .unwrap();
    let user = session("user");
    let read = || store.read_page(generation, &owner, &user, handle, 0..1);
    tokio::time::advance(Duration::from_secs(840)).await;
    read().await.unwrap();
    tokio::time::advance(Duration::from_secs(899)).await;
    let mut sends = Vec::new();
    for _ in 0..engine_types::ConnectorLimits::DEFAULT.max_concurrency {
        sends.push(db.send().await);
    }
    let mut cancelled = Box::pin(read());
    assert!(futures_util::poll!(&mut cancelled).is_pending());
    drop(cancelled);
    assert_eq!(db.live(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    drop(sends);
    assert_eq!(read().await.map(drop), Err(Error::NotFound));
    tokio::task::yield_now().await;
    assert_eq!(db.live(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_unpublished_lease_cannot_outlive_its_connector_deadline() {
    let (store, generation) = enabled();
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    let create = spill(&store, generation, &owner, &db).await.unwrap();
    tokio::time::advance(LEASE_TTL).await;
    assert!(matches!(create.publish(), Err(Error::NotFound)));
    assert_eq!(db.live(), 0);
}

#[tokio::test]
async fn mixed_sources_cannot_spill_even_when_each_one_supports_leases() {
    let (store, generation) = enabled();
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    let source = leases::qualify(
        &[db.client(), db.client()],
        NdcVersion::V02,
        &advertisement(),
    );
    let mut create = store
        .begin(generation, &owner, &session("user"))
        .unwrap()
        .with_source(source);
    assert_eq!(create.push(&json!(1)).await, Err(Error::TempUnsupported));
    assert!(create.publish().is_err());
    assert_eq!(db.live(), 0);
}

#[tokio::test]
async fn a_short_connector_page_is_not_delivered_or_renewed() {
    let (store, generation) = enabled();
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    let handle = spill(&store, generation, &owner, &db)
        .await
        .unwrap()
        .publish()
        .unwrap();
    db.0.lock().unwrap().short_page = true;
    assert_eq!(
        store
            .read_page(generation, &owner, &session("user"), handle, 0..1)
            .await
            .map(drop),
        Err(Error::NotFound)
    );
    assert_eq!(db.live(), 0);
}

#[tokio::test]
async fn memory_and_temp_charge_the_same_principal_and_never_publish_a_partial_upload() {
    let (store, generation) = start(Limits {
        memory_threshold: 4,
        max_leases: 1,
        principal_bytes: 13,
        ..limits()
    });
    let (_token, owner) = credential("alice", 1);
    let db = Fake::default();
    let user = session("user");
    let mut small = store.begin(generation, &owner, &user).unwrap();
    small.push(&json!(1)).await.unwrap();
    let handle = small.publish().unwrap();
    let mut large = spill(&store, generation, &owner, &db).await.unwrap();
    assert_eq!(large.push(&json!(2)).await, Err(Error::Quota));
    assert!(large.publish().is_err());
    assert_eq!(db.live(), 0);
    assert_eq!(
        store
            .read_page(generation, &owner, &user, handle, 0..1)
            .await
            .unwrap()
            .as_ref(),
        b"[1]"
    );
}

#[tokio::test(start_paused = true)]
async fn retiring_an_upload_releases_capacity_while_sends_are_still_blocked() {
    let (store, generation) = enabled();
    let (revoke, owner) = credential("alice", 1);
    let db = Fake::default();
    let mut sends = Vec::new();
    for _ in 0..engine_types::ConnectorLimits::DEFAULT.max_concurrency {
        sends.push(db.send().await);
    }
    let mut pending = Box::pin(spill(&store, generation, &owner, &db));
    assert!(futures_util::poll!(&mut pending).is_pending());
    revoke.close();
    assert!(matches!(
        futures_util::poll!(&mut pending),
        std::task::Poll::Ready(Err(Error::NotFound))
    ));
    let (_other, bob) = credential("bob", 2);
    let other = Fake::default();
    let next = spill(&store, generation, &bob, &other).await.unwrap();
    assert_eq!(other.live(), 1);
    drop(sends);
    assert_eq!(db.live(), 0);
    drop(next);
}

#[tokio::test(start_paused = true)]
async fn revocation_during_renewal_leaves_the_original_connector_expiry() {
    let (store, generation) = enabled();
    let (revoke, owner) = credential("alice", 1);
    let db = Fake::default();
    let handle = spill(&store, generation, &owner, &db)
        .await
        .unwrap()
        .publish()
        .unwrap();
    tokio::time::advance(Duration::from_secs(840)).await;
    let resume = Arc::new(tokio::sync::Notify::new());
    db.0.lock().unwrap().pause_renew = Some(resume.clone());
    let user = session("user");
    let mut page = Box::pin(store.read_page(generation, &owner, &user, handle, 0..1));
    assert!(futures_util::poll!(&mut page).is_pending());
    // Losing the cleanup message makes an illicit extension observable.
    db.0.lock().unwrap().disconnected = true;
    revoke.close();
    resume.notify_one();
    assert!(matches!(page.await, Err(Error::NotFound)));
    tokio::time::advance(Duration::from_secs(120)).await;
    tokio::task::yield_now().await;
    assert_eq!(db.live(), 0);
}
