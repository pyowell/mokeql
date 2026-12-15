use super::*;
use std::io::Write as _;
use tempfile::NamedTempFile;

struct Pair {
    log: NamedTempFile,
    checkpoint: NamedTempFile,
    _directory: tempfile::TempDir,
}

impl Pair {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        Self {
            log: NamedTempFile::new_in(&directory).unwrap(),
            checkpoint: NamedTempFile::new_in(&directory).unwrap(),
            _directory: directory,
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
        let mut metrics = String::new();
        journal.write_metrics(&mut metrics);
        assert!(metrics.contains("mokeql_access_audit_tail_repairs_total 1\n"));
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

fn segment_path(path: &std::path::Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn fixture_line(length: usize) -> Vec<u8> {
    let mut line = br#"{"timestamp_ms":1,"metadata_version":1,"principal":null,"digest":null,"models":[],"outcome":"denied","reason":"policy"}"#.to_vec();
    line.resize(length - 1, b' ');
    line.push(b'\n');
    line
}

fn damage_first_timestamp(file: &std::fs::File) {
    use std::os::unix::fs::FileExt as _;
    let offset = 8 + 32 + br#"{"timestamp_ms":"#.len() as u64;
    file.write_all_at(b"2", offset).unwrap();
}

fn full_segment(pair: &mut Pair) -> Vec<u8> {
    let line = fixture_line(MAX_LINE);
    let log = line.repeat(256);
    pair.log.write_all(&log).unwrap();
    pair.checkpoint
        .write_all(&blake3::hash(&line).as_bytes().repeat(256))
        .unwrap();
    log
}

#[tokio::test]
async fn rotation_keeps_concurrent_appends_in_queue_order() {
    let mut pair = Pair::new();
    let mut prefix = full_segment(&mut pair);
    prefix.truncate(prefix.len() - MAX_LINE);
    pair.log.as_file().set_len(prefix.len() as u64).unwrap();
    pair.checkpoint.as_file().set_len(255 * 32).unwrap();
    let journal = pair.open().unwrap();
    let (release, wait) = stall(&journal);
    let names: Vec<_> = (0..8).map(|i| format!("subject-{i}")).collect();
    let mut queued = Vec::new();
    for (index, subject) in names.iter().enumerate() {
        let record = denial(&journal, subject);
        let mut models = vec![];
        if index == 0 {
            models.push("x".repeat(MAX_LINE - serde_json::to_vec(&record).unwrap().len() - 3));
        }
        let mut task = tokio_test::task::spawn(journal.append(record, models));
        assert!(task.poll().is_pending());
        queued.push(task);
    }
    wait.recv_timeout(DEADLINE).unwrap();
    release.send(()).unwrap();
    for task in queued {
        task.await.unwrap();
    }
    let archived = std::fs::read(segment_path(pair.log.path(), ".sealed")).unwrap();
    let payload = &archived[archived.len() - 4 * 1024 * 1024..];
    assert!(payload.starts_with(&prefix));
    let (active, checks) = pair.contents();
    assert_eq!(checks.len(), (names.len() - 1) * 32);
    let actual: Vec<_> = payload[prefix.len()..]
        .split_inclusive(|b| *b == b'\n')
        .chain(active.split_inclusive(|b| *b == b'\n'))
        .map(|line| {
            serde_json::from_slice::<Record>(line)
                .unwrap()
                .principal
                .unwrap()
                .subject
        })
        .collect();
    assert_eq!(actual, names);
    pair.open().unwrap();
}

fn foreground_reads(writer: &Journal) -> usize {
    let (reply, count) = mpsc::sync_channel(1);
    writer
        .sender
        .try_send(Request::Inspect(Box::new(move || {
            reply.send(segments::FRAME_READS.replace(0)).unwrap();
        })))
        .unwrap();
    count.recv_timeout(DEADLINE).unwrap()
}

#[test]
fn large_journal_load_and_reload_only_scan_the_open_segment() {
    let mut pair = history(8);
    full_segment(&mut pair);
    let journal = pair.open().unwrap();
    // Startup also rotates a full open segment. At most two checks of
    // the old tip and two of the newly sealed frame, regardless of age.
    assert!((1..=4).contains(&foreground_reads(&journal)));
    let reloaded = pair.open().unwrap();
    assert_eq!(foreground_reads(&reloaded), 1);
    assert!(Arc::ptr_eq(&journal, &reloaded));
    assert_eq!(pair.log.as_file().metadata().unwrap().len(), 0);
    assert!(
        segment_path(pair.log.path(), ".sealed")
            .metadata()
            .unwrap()
            .len()
            > 9 * 4 * 1024 * 1024
    );
}

fn dense_segment() -> Vec<u8> {
    fixture_line(128).repeat(32768)
}

// Construct on-disk fixtures in bulk without millions of durable appends.
// Keep the wire format independent of the writer, including the hash input.
fn private_file(path: &std::path::Path) -> std::fs::File {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
}

fn write_head(pair: &Pair, head: &serde_json::Value) {
    let mut file = private_file(&segment_path(pair.checkpoint.path(), ".head"));
    let bytes = serde_json::to_vec(head).unwrap();
    file.write_all(blake3::hash(&bytes).as_bytes()).unwrap();
    file.write_all(&bytes).unwrap();
}

fn archived(pair: &Pair, count: usize, block: &[u8]) -> serde_json::Value {
    use std::os::unix::fs::MetadataExt as _;
    let mut file = private_file(&segment_path(pair.log.path(), ".sealed"));
    let mut digest = [0; 32];
    let length = (block.len() as u64).to_le_bytes();
    for _ in 0..count {
        file.write_all(&length).unwrap();
        file.write_all(&digest).unwrap();
        file.write_all(block).unwrap();
        let mut hash = blake3::Hasher::new();
        hash.update(&length).update(&digest).update(block);
        digest = *hash.finalize().as_bytes();
    }
    let meta = file.metadata().unwrap();
    serde_json::json!({
        "file": {"dev":meta.dev(),"ino":meta.ino(),"len":meta.len(),"changed":[meta.ctime(),meta.ctime_nsec()]},
        "start":meta.len() - block.len() as u64 - 40, "digest":digest
    })
}

fn history(count: usize) -> Pair {
    let pair = Pair::new();
    let tip = archived(&pair, count, &dense_segment());
    write_head(&pair, &serde_json::json!({"Ready":tip}));
    pair
}

fn stale_stamp_pair(damage: bool) -> Pair {
    let pair = Pair::new();
    let mut tip = archived(&pair, 3, &dense_segment());
    if damage {
        let path = segment_path(pair.log.path(), ".sealed");
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        damage_first_timestamp(&file);
    }
    // The stored stamp predates a change while the writer was offline.
    tip["file"]["changed"] = serde_json::json!([0, 0]);
    write_head(&pair, &serde_json::json!({"Ready":tip}));
    pair
}

async fn retry_until_committed(writer: &Journal) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            advance(writer, 30001);
            if append(writer, "restored").await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cold_start_accepts_legacy_head_after_device_renumbering() {
    let pair = Pair::new();
    let mut tip = archived(&pair, 3, &dense_segment());
    tip["file"]["dev"] = serde_json::json!(u64::MAX);
    write_head(&pair, &serde_json::json!({"Ready":tip}));
    let writer = pair.open().unwrap();
    append(&writer, "remounted").await.unwrap();
    pair.open().unwrap();
}

#[tokio::test]
async fn cold_start_denies_until_a_changed_stamp_is_verified() {
    let pair = stale_stamp_pair(false);
    let writer = pair.open().unwrap();
    assert!(writer.health.lock().unwrap().unhealthy());
    retry_until_committed(&writer).await;
    assert_eq!(writer.health.lock().unwrap().chain_valid, Some(true));
    assert!(!writer.health.lock().unwrap().unhealthy());
    let bytes = std::fs::read(segment_path(pair.checkpoint.path(), ".head")).unwrap();
    let head: serde_json::Value = serde_json::from_slice(&bytes[32..]).unwrap();
    assert_ne!(head["Ready"]["file"]["changed"], serde_json::json!([0, 0]));
    assert!(head["Ready"]["file"].get("dev").is_none());
    assert_eq!(pair.contents().1.len(), 32);
    pair.open().unwrap();
}

#[tokio::test]
async fn cold_start_cannot_repin_damaged_history() {
    let pair = stale_stamp_pair(true);
    let path = segment_path(pair.checkpoint.path(), ".head");
    let before = std::fs::read(&path).unwrap();
    let writer = pair.open().unwrap();
    assert!(writer.health.lock().unwrap().unhealthy());
    assert_failed_pass(&writer).await;
    advance(&writer, 30001);
    assert!(append(&writer, "refuse").await.is_err());
    assert!(pair.open().is_err());
    assert_eq!(pair.contents(), (vec![], vec![]));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

async fn assert_failed_pass(writer: &Journal) {
    tokio::time::timeout(DEADLINE, async {
        while writer.health.lock().unwrap().chain_valid.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(writer.health.lock().unwrap().chain_valid, Some(false));
}

#[test]
#[ignore = "release load and same-pair reload measurement including 134 million records"]
#[allow(clippy::print_stderr)]
fn measure_access_history() {
    for count in [1, 16, 128, 4096] {
        let pair = history(count);
        let start = std::time::Instant::now();
        let writer = pair.open().unwrap();
        let load = start.elapsed();
        assert_eq!(foreground_reads(&writer), 1);
        let start = std::time::Instant::now();
        let reload = pair.open().unwrap();
        let elapsed = start.elapsed();
        assert_eq!(foreground_reads(&reload), 1);
        assert!(Arc::ptr_eq(&writer, &reload));
        eprintln!("history={} MiB load={load:?} reload={elapsed:?}", 4 * count);
    }
}

#[tokio::test]
async fn restart_resumes_each_durable_rotation_step_exactly_once() {
    for step in [
        "intent",
        "partial",
        "copied",
        "clear",
        "checks gone",
        "cleared",
    ] {
        let mut pair = Pair::new();
        let block = full_segment(&mut pair);
        let tip = archived(&pair, 1, &block);
        let path = segment_path(pair.log.path(), ".sealed");
        let expected = std::fs::read(&path).unwrap();
        match step {
            "intent" | "partial" | "copied" => {
                write_head(
                    &pair,
                    &serde_json::json!({"Copy":{"previous":null,"digest":tip["digest"]}}),
                );
                if step == "intent" {
                    std::fs::remove_file(&path).unwrap();
                } else if step == "partial" {
                    std::fs::write(&path, &expected[..1234]).unwrap();
                }
            }
            _ => {
                write_head(&pair, &serde_json::json!({"Clear":tip}));
                if step != "clear" {
                    pair.checkpoint.as_file().set_len(0).unwrap();
                }
                if step == "cleared" {
                    pair.log.as_file().set_len(0).unwrap();
                }
            }
        }
        let writer = pair.open().unwrap();
        append(&writer, "after").await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expected, "{step}");
        let (line, checks) = pair.contents();
        assert_eq!(checks, blake3::hash(&line).as_bytes());
        assert_eq!(
            serde_json::from_slice::<Record>(&line)
                .unwrap()
                .principal
                .unwrap()
                .subject,
            "after"
        );
    }
}

#[tokio::test]
async fn restart_preserves_existing_seals_when_resuming_copy_or_clear() {
    use std::os::unix::fs::MetadataExt as _;
    for step in ["copy", "partial", "torn", "copied", "clear"] {
        let mut pair = Pair::new();
        let block = full_segment(&mut pair);
        let mut previous = archived(&pair, 2, &block);
        let path = segment_path(pair.log.path(), ".sealed");
        let mut expected = std::fs::read(&path).unwrap();
        let start = expected.len();
        expected.extend_from_slice(&(block.len() as u64).to_le_bytes());
        let link: [u8; 32] = serde_json::from_value(previous["digest"].clone()).unwrap();
        expected.extend_from_slice(&link);
        expected.extend_from_slice(&block);
        let digest = *blake3::hash(&expected[start..]).as_bytes();
        let mut archive = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        match step {
            "copy" => previous["file"]["changed"] = serde_json::json!([0, 0]),
            "partial" => archive.write_all(&expected[start..start + 1234]).unwrap(),
            "torn" => archive.write_all(&[0; 1234]).unwrap(),
            _ => archive.write_all(&expected[start..]).unwrap(),
        }
        let head = if step == "clear" {
            let m = archive.metadata().unwrap();
            serde_json::json!({"Clear":{"start":start,"digest":digest,
                "file":{"dev":u64::MAX,"ino":m.ino(),"len":m.len(),"changed":[0,0]}}})
        } else {
            serde_json::json!({"Copy":{"previous":previous,"digest":digest}})
        };
        write_head(&pair, &head);
        let writer = pair.open().unwrap();
        retry_until_committed(&writer).await;
        assert_eq!(std::fs::read(&path).unwrap(), expected, "{step}");
        assert_eq!(pair.contents().1.len(), 32);
        pair.open().unwrap();
    }
}

#[tokio::test]
async fn torn_copy_cannot_hide_damage_to_a_committed_prefix() {
    use std::os::unix::fs::FileExt as _;
    let mut pair = Pair::new();
    let block = full_segment(&mut pair);
    let previous = archived(&pair, 2, &block);
    let path = segment_path(pair.log.path(), ".sealed");
    let mut next = blake3::Hasher::new();
    let link: [u8; 32] = serde_json::from_value(previous["digest"].clone()).unwrap();
    next.update(&(block.len() as u64).to_le_bytes())
        .update(&link)
        .update(&block);
    let digest = *next.finalize().as_bytes();
    write_head(
        &pair,
        &serde_json::json!({"Copy":{"previous":previous,"digest":digest}}),
    );
    let archive = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    damage_first_timestamp(&archive);
    archive
        .write_all_at(&[0; 1234], archive.metadata().unwrap().len())
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let writer = pair.open().unwrap();
    assert_failed_pass(&writer).await;
    advance(&writer, 30001);
    assert!(append(&writer, "refuse").await.is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(pair.contents().0, block);
}

#[tokio::test]
async fn abandoned_head_is_cleaned_without_removing_other_files() {
    let pair = history(1);
    let head = segment_path(pair.checkpoint.path(), ".head");
    let stale = segment_path(&head, &format!(".{}", uuid::Uuid::new_v4()));
    let other = segment_path(&head, ".backup");
    private_file(&stale).write_all(b"partial").unwrap();
    private_file(&other).write_all(b"keep").unwrap();
    let writer = pair.open().unwrap();
    tokio::time::timeout(DEADLINE, async {
        while stale.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(other).unwrap(), b"keep");
    append(&writer, "ok").await.unwrap();
}

#[tokio::test]
async fn sealed_damage_fails_closed_on_reload_and_cannot_be_repaired_by_an_append() {
    for fault in ["edit", "truncate", "swap", "remove", "head"] {
        let pair = history(3);
        let writer = pair.open().unwrap();
        let path = segment_path(pair.log.path(), ".sealed");
        let mut bytes = std::fs::read(&path).unwrap();
        let frame = bytes.len() / 3;
        match fault {
            "edit" => bytes[frame + 53] ^= 1,
            "truncate" => bytes.truncate(2 * frame),
            "swap" => bytes[..2 * frame].rotate_left(frame),
            "remove" => {
                bytes.drain(..frame);
            }
            _ => std::fs::remove_file(segment_path(pair.checkpoint.path(), ".head")).unwrap(),
        }
        if fault != "head" {
            std::fs::write(path, bytes).unwrap();
            // Model a distinct change tick regardless of clock precision.
            // The matching-stamp test below relies solely on the chain.
            if matches!(fault, "edit" | "swap") {
                writer
                    .sender
                    .try_send(Request::Inspect(Box::new(|| {
                        segments::TEST_CTIME.set(Some((0, 0)));
                    })))
                    .unwrap();
            }
        }
        assert!(pair.open().is_err(), "{fault}");
        advance(&writer, 30001);
        assert!(append(&writer, "refuse").await.is_err());
        assert_eq!(pair.contents(), (vec![], vec![]));
    }
}

#[tokio::test]
async fn chain_detects_old_damage_even_when_file_metadata_matches() {
    use std::os::unix::fs::MetadataExt as _;
    let pair = Pair::new();
    let mut tip = archived(&pair, 3, &dense_segment());
    let path = segment_path(pair.log.path(), ".sealed");
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    damage_first_timestamp(&file);
    // Model a silent media error: the head still has the original hash
    // and correct file metadata. Only checking earlier frames can catch it.
    let m = file.metadata().unwrap();
    tip["file"]["changed"] = serde_json::json!([m.ctime(), m.ctime_nsec()]);
    write_head(&pair, &serde_json::json!({"Ready":tip}));
    let writer = pair.open().unwrap();
    tokio::time::timeout(DEADLINE, async {
        loop {
            let mut metrics = String::new();
            writer.write_metrics(&mut metrics);
            if metrics.contains("mokeql_access_audit_state{state=\"unhealthy\"} 1") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(append(&writer, "refuse").await.is_err());
}

#[tokio::test]
async fn restored_archive_permissions_require_chain_verification_before_recovery() {
    use segments::Interrupt;
    use std::os::unix::fs::PermissionsExt as _;
    for step in [None, Some(Interrupt::Copy), Some(Interrupt::Clear)] {
        let mut pair = history(3);
        if step.is_some() {
            let block = dense_segment();
            pair.log.write_all(&block[..block.len() - 128]).unwrap();
            pair.checkpoint
                .write_all(&blake3::hash(&block[..128]).as_bytes().repeat(32767))
                .unwrap();
        }
        let writer = pair.open().unwrap();
        let path = segment_path(pair.log.path(), ".sealed");
        if step.is_some() {
            writer
                .sender
                .try_send(Request::Inject(Box::new(move || {
                    segments::INTERRUPT.set(step);
                    Ok(())
                })))
                .unwrap();
            assert!(append(&writer, "rotate").await.is_err());
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        advance(&writer, 30001);
        assert!(append(&writer, "denied").await.is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        retry_until_committed(&writer).await;
        assert_eq!(pair.contents().1.len(), 32);
        pair.open().unwrap();
    }
}

#[tokio::test]
#[ignore = "release throughput measurement with one rotation per arm"]
#[allow(clippy::print_stderr)]
async fn measure_access_appends() {
    for writers in [1, 8, 1] {
        let pair = Pair::new();
        let journal = pair.open().unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        let start = std::time::Instant::now();
        for index in 0..writers {
            let journal = journal.clone();
            tasks.spawn(async move {
                let subject = format!("reader-{index}");
                let mut times = Vec::new();
                for _ in 0..2000 / writers {
                    let before = std::time::Instant::now();
                    journal
                        .append(denial(&journal, &subject), vec!["x".repeat(2048)])
                        .await
                        .unwrap();
                    times.push(before.elapsed());
                }
                times
            });
        }
        let mut times: Vec<_> = tasks.join_all().await.into_iter().flatten().collect();
        let elapsed = start.elapsed();
        times.sort_unstable();
        eprintln!(
            "writers={writers} n=2000 appends/s={:.1} p50={:?} p99={:?}",
            2000.0 / elapsed.as_secs_f64(),
            times[999],
            times[1979]
        );
        let archived = std::fs::read(segment_path(pair.log.path(), ".sealed")).unwrap();
        let (active, _) = pair.contents();
        assert_eq!(
            archived[40..]
                .iter()
                .chain(&active)
                .filter(|&&c| c == b'\n')
                .count(),
            2000
        );
        pair.open().unwrap();
    }
}
