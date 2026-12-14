use super::*;
use std::io::Write as _;
use tempfile::NamedTempFile;

struct Pair {
    log: NamedTempFile,
    checkpoint: NamedTempFile,
}

impl Pair {
    fn new() -> Self {
        Self {
            log: NamedTempFile::new().unwrap(),
            checkpoint: NamedTempFile::new().unwrap(),
        }
    }

    fn open(&self) -> anyhow::Result<Arc<Journal>> {
        Journal::open(&AccessAudit {
            journal: self.log.path().into(),
            checkpoint: self.checkpoint.path().into(),
        })
    }

    fn contents(&self) -> (Vec<u8>, Vec<u8>) {
        (
            std::fs::read(self.log.path()).unwrap(),
            std::fs::read(self.checkpoint.path()).unwrap(),
        )
    }
}

fn denial(journal: &Journal, subject: &str) -> Record {
    let principal = Principal::from_verified("directory", subject).unwrap();
    journal
        .record(
            Some(&principal),
            1,
            Err::<(Outcome, &()), _>(Reason::Policy),
        )
        .unwrap()
}

async fn append(journal: &Journal, subject: &str) -> io::Result<()> {
    journal.append(denial(journal, subject), vec![]).await
}

#[tokio::test]
async fn restart_preserves_the_verified_prefix_and_removes_only_one_torn_append() {
    let source = Pair::new();
    let writer = source.open().unwrap();
    append(&writer, "first").await.unwrap();
    let (line, hash) = source.contents();
    for (tail, partial) in [(&line[..5], 0), (&line[..], 0), (&line[..], 17)] {
        let mut pair = Pair::new();
        pair.log.write_all(&line).unwrap();
        pair.log.write_all(tail).unwrap();
        pair.checkpoint.write_all(&hash).unwrap();
        pair.checkpoint.write_all(&hash[..partial]).unwrap();
        let journal = pair.open().unwrap();
        assert_eq!(pair.contents(), (line.clone(), hash.clone()));
        append(&journal, "next").await.unwrap();
        let (log, hashes) = pair.contents();
        assert!(log.starts_with(&line));
        assert_eq!(hashes.len(), 64);
        assert_eq!(&hashes[32..], blake3::hash(&log[line.len()..]).as_bytes());
    }
}

#[test]
fn invalid_history_is_never_repaired_as_a_torn_append() {
    for (log, checks) in [
        (&b"bad\n"[..], 32),
        (b"bad\n", 64),
        (b"", 32),
        (b"one\ntwo\n", 0),
        (b"partial", 8),
        (b"{}\n", 0),
    ] {
        let mut pair = Pair::new();
        pair.log.write_all(log).unwrap();
        pair.checkpoint.write_all(&vec![0; checks]).unwrap();
        let before = pair.contents();
        assert!(pair.open().is_err());
        assert_eq!(pair.contents(), before);
    }
}

fn advance(journal: &Journal, millis: u64) {
    journal.health.lock().unwrap().advance(millis);
}

fn full_disk(journal: &Journal) {
    journal
        .sender
        .try_send(Request::Inject(Box::new(|| {
            Err(io::ErrorKind::StorageFull.into())
        })))
        .unwrap();
}

async fn expire(request: &mut tokio_test::task::Spawn<impl Future<Output = io::Result<()>>>) {
    tokio::time::pause();
    tokio::time::advance(DEADLINE + Duration::from_millis(1)).await;
    assert!(matches!(request.poll(), std::task::Poll::Ready(Err(_))));
    tokio::time::resume();
}

fn stall(journal: &Journal) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
    let (release, blocked) = mpsc::channel();
    let (started, wait) = mpsc::channel();
    journal
        .sender
        .try_send(Request::Inject(Box::new(move || {
            started.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(10));
            Ok(())
        })))
        .unwrap();
    (release, wait)
}

#[tokio::test]
async fn late_success_cannot_admit_a_request_during_backoff() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    let (release, wait) = stall(&journal);
    advance(&journal, 0);
    let mut slow = tokio_test::task::spawn(append(&journal, "slow"));
    assert!(slow.poll().is_pending());
    wait.recv_timeout(DEADLINE).unwrap();
    expire(&mut slow).await;
    release.send(()).unwrap();
    assert!(append(&journal, "early").await.is_err());
    let mut out = String::new();
    journal.write_metrics(&mut out);
    assert!(out.contains("mokeql_access_audit_denials_total{reason=\"backoff\"} 1\n"));
    advance(&journal, 100);
    append(&journal, "on-time").await.unwrap();
    assert_eq!(pair.contents().1.len(), 64);
}

#[tokio::test]
async fn a_full_disk_denies_until_a_new_append_commits() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    advance(&journal, 0);
    full_disk(&journal);
    assert!(append(&journal, "failed").await.is_err());
    assert!(append(&journal, "early").await.is_err());
    assert_eq!(pair.contents(), (vec![], vec![]));
    advance(&journal, 100);
    append(&journal, "recovered").await.unwrap();
    assert_eq!(pair.contents().1.len(), 32);
}

#[tokio::test]
async fn one_principal_cannot_fill_the_queue_even_with_cancelled_denials() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    let (release, wait) = stall(&journal);
    assert!(
        tokio_test::task::spawn(append(&journal, "busy"))
            .poll()
            .is_pending()
    );
    wait.recv_timeout(DEADLINE).unwrap();
    for _ in 1..16 {
        assert!(
            tokio_test::task::spawn(append(&journal, "busy"))
                .poll()
                .is_pending()
        );
    }
    assert!(matches!(
        tokio_test::task::spawn(append(&journal, "busy")).poll(),
        std::task::Poll::Ready(Err(_))
    ));
    release.send(()).unwrap();
    append(&journal, "other").await.unwrap();
    append(&journal, "busy").await.unwrap();
    assert_eq!(pair.contents().1.len(), 18 * 32);
}

#[tokio::test]
async fn oversized_lines_are_refused_without_disabling_the_writer() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    assert!(
        journal
            .append(denial(&journal, "large"), vec!["x".repeat(MAX_LINE)])
            .await
            .is_err()
    );
    append(&journal, "ok").await.unwrap();
    assert_eq!(pair.contents().1.len(), 32);
}

#[tokio::test]
async fn full_queue_rejects_only_overflow_and_drains() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    let (release, wait) = stall(&journal);
    assert!(
        tokio_test::task::spawn(append(&journal, "first"))
            .poll()
            .is_pending()
    );
    wait.recv_timeout(DEADLINE).unwrap();
    for index in 0..256 {
        assert!(
            tokio_test::task::spawn(append(&journal, &index.to_string()))
                .poll()
                .is_pending()
        );
    }
    assert!(matches!(
        tokio_test::task::spawn(append(&journal, "overflow")).poll(),
        std::task::Poll::Ready(Err(_))
    ));
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while pair.checkpoint.as_file().metadata().unwrap().len() < 257 * 32 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    append(&journal, "last").await.unwrap();
    assert_eq!(pair.contents().1.len(), 258 * 32);
}

#[tokio::test]
async fn reload_revalidates_a_partial_disk_full_write_but_only_an_append_restores_health() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    append(&journal, "committed").await.unwrap();
    let before = pair.contents();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(pair.log.path())
        .unwrap();
    journal
        .sender
        .try_send(Request::Inject(Box::new(move || {
            file.write_all(b"{\"timestamp_ms\":1")?;
            Err(io::ErrorKind::StorageFull.into())
        })))
        .unwrap();
    assert!(append(&journal, "failed").await.is_err());
    let reloaded = pair.open().unwrap();
    assert_eq!(pair.contents(), before);
    let mut metrics = String::new();
    reloaded.write_metrics(&mut metrics);
    assert!(metrics.contains("mokeql_access_audit_state{state=\"unhealthy\"} 1\n"));
    append(&reloaded, "new").await.unwrap();
    append(&journal, "old").await.unwrap();
    assert_eq!(pair.contents().1.len(), 96);
}

#[tokio::test]
async fn lost_live_checkpoint_cannot_be_mistaken_for_a_torn_append() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    append(&journal, "committed").await.unwrap();
    pair.checkpoint.as_file().set_len(0).unwrap();
    let damaged = pair.contents();
    assert!(append(&journal, "failed").await.is_err());
    assert!(pair.open().is_err());
    assert_eq!(pair.contents(), damaged);
}

#[tokio::test]
async fn only_one_trial_can_run_and_a_second_failure_extends_backoff() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    advance(&journal, 0);
    full_disk(&journal);
    assert!(append(&journal, "first").await.is_err());
    advance(&journal, 100);
    let (release, wait) = stall(&journal);
    let mut trial = tokio_test::task::spawn(append(&journal, "trial"));
    assert!(trial.poll().is_pending());
    wait.recv_timeout(DEADLINE).unwrap();
    assert!(matches!(
        tokio_test::task::spawn(append(&journal, "other")).poll(),
        std::task::Poll::Ready(Err(_))
    ));
    expire(&mut trial).await;
    release.send(()).unwrap();
    advance(&journal, 199);
    assert!(append(&journal, "too-soon").await.is_err());
    advance(&journal, 1);
    append(&journal, "next").await.unwrap();
    let mut out = String::new();
    journal.write_metrics(&mut out);
    assert!(out.contains("mokeql_access_audit_denials_total{reason=\"timeout\"} 1\n"));
    assert_eq!(
        out.lines()
            .filter(|line| line.starts_with("mokeql_access_audit_transitions_total"))
            .count(),
        2
    );
}

#[tokio::test]
async fn consecutive_failures_double_the_delay_up_to_thirty_seconds_then_success_resets_it() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    advance(&journal, 0);
    for delay in [
        100, 200, 400, 800, 1600, 3200, 6400, 12800, 25600, 30000, 30000,
    ] {
        full_disk(&journal);
        assert!(append(&journal, "fails").await.is_err());
        advance(&journal, delay - 1);
        assert!(append(&journal, "early").await.is_err());
        advance(&journal, 1);
    }
    append(&journal, "ok").await.unwrap();
    full_disk(&journal);
    assert!(append(&journal, "new-fault").await.is_err());
    advance(&journal, 100);
    append(&journal, "ok").await.unwrap();
    let mut out = String::new();
    journal.write_metrics(&mut out);
    assert!(out.contains("mokeql_access_audit_denials_total{reason=\"write\"} 12\n"));
    assert!(out.contains("mokeql_access_audit_denials_total{reason=\"backoff\"} 11\n"));
}

#[tokio::test]
async fn a_validation_failure_survives_the_reload_waiter_timing_out() {
    let pair = Pair::new();
    let journal = pair.open().unwrap();
    append(&journal, "first").await.unwrap();
    let mut corrupt = pair.contents().1;
    corrupt[0] ^= 1;
    std::fs::write(pair.checkpoint.path(), &corrupt).unwrap();
    // Inject an abandoned validation reply without waiting 30 seconds.
    let (ack, waiter) = mpsc::sync_channel(1);
    drop(waiter);
    journal.sender.try_send(Request::Validate(ack)).unwrap();
    tokio::time::timeout(DEADLINE, async {
        loop {
            let mut metrics = String::new();
            journal.write_metrics(&mut metrics);
            if metrics.contains("mokeql_access_audit_state{state=\"unhealthy\"} 1\n") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("lost validation failure");
    assert!(append(&journal, "later").await.is_err());
    assert_eq!(pair.contents().1, corrupt);
}
