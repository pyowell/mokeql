use super::*;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

struct Pair {
    log: NamedTempFile,
    checkpoint: NamedTempFile,
    _dir: tempfile::TempDir,
}

impl Pair {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            log: NamedTempFile::new_in(&dir).unwrap(),
            checkpoint: NamedTempFile::new_in(&dir).unwrap(),
            _dir: dir,
        }
    }

    fn open(&self) -> Journal {
        Journal::open(self.log.path(), self.checkpoint.path()).unwrap()
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(self.log.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn request(operator: &Principal) -> Request<'_> {
    Request {
        operator,
        role: "reviewer",
        target: "employee",
        grant_id: "grant-7",
        ticket: "OPS-7",
        expires_at_ms: 123456,
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(60),
        certificate_sha256: [7; 32],
        grant_digest: [1; 32],
        metadata_version: 12,
        release_digest: [2; 32],
        operation: Operation::GraphqlQuery,
    }
}

#[tokio::test]
async fn intent_precedes_verification_and_a_denied_attempt_survives_restart() {
    let pair = Pair::new();
    let operator = Principal::from_verified("directory", "operator").unwrap();
    let journal = pair.open();
    let attempt = journal.begin(&request(&operator)).await.unwrap();
    let intent = pair.lines();
    assert_eq!(intent.len(), 1);
    assert_eq!(intent[0]["phase"], "intent");
    assert_eq!(intent[0]["certificate_sha256"], json!(vec![7u8; 32]));
    assert_eq!(intent[0]["ticket"], "OPS-7");
    assert_eq!(intent[0]["expires_at_ms"], 123456);
    assert_eq!(
        intent[0]["operator"],
        json!({"issuer":"directory","subject":"operator"})
    );
    assert_eq!(intent[0]["requested_target"], "employee");
    assert!(intent[0]["target"].is_null());
    assert!(intent[0]["target_role"].is_null());
    assert_eq!(pair.checkpoint.as_file().metadata().unwrap().len(), 32);
    attempt.stop(Stop::Denied(Reason::Issuer)).await.unwrap();

    let copy = Pair::new();
    std::fs::copy(pair.log.path(), copy.log.path()).unwrap();
    std::fs::copy(pair.checkpoint.path(), copy.checkpoint.path()).unwrap();
    let _recovered = copy.open();
    let lines = copy.lines();
    assert_eq!(lines.len(), 2);
    assert!(uuid::Uuid::parse_str(lines[0]["attempt"].as_str().unwrap()).is_ok());
    assert_eq!(lines[0]["attempt"], lines[1]["attempt"]);
    assert_eq!(lines[1]["phase"], "outcome");
    assert_eq!(lines[1]["outcome"], "denied");
    assert_eq!(lines[1]["reason"], "issuer");
    assert_eq!(lines[1]["models"], json!([]));
}

#[test]
fn a_flood_shares_ten_slots_then_one_identity_free_summary_even_if_traffic_stops() {
    isolated_node(check_flood());
}

async fn check_flood() {
    let pair = Pair::new();
    let journal = Arc::new(pair.open());
    let operator = Principal::from_verified("directory", "private").unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    // Different principals share the same node-wide budget.
    for i in 0..40 {
        let journal = journal.clone();
        tasks.spawn(async move {
            let who = Principal::from_verified("directory", &format!("person-{i}")).unwrap();
            journal
                .refuse(
                    Early::MissingGrant,
                    Some((&who, "sensitive")),
                    Some("employee"),
                )
                .await
        });
    }
    for result in tasks.join_all().await {
        result.unwrap();
    }
    for _ in 0..127 {
        journal.refuse(Early::Throttled, None, None).await.unwrap();
    }
    journal
        .refuse(Early::Policy, Some((&operator, "reviewer")), None)
        .await
        .unwrap();
    let lines = pair.lines();
    assert_eq!(lines.len(), 10);
    for line in lines {
        assert_eq!(line["phase"], "refusal");
        assert_eq!(line["reason"], "missing_grant");
        assert_eq!(line["operator_role"], "sensitive");
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
    tokio::time::resume();
    tokio::time::timeout(super::super::DEADLINE, async {
        while pair.checkpoint.as_file().metadata().unwrap().len() < 11 * 32 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let lines = pair.lines();
    assert_eq!(lines.len(), 11);
    assert!(lines[10]["timestamp_ms"].is_number());
    assert_eq!(
        lines[10],
        json!({"timestamp_ms":lines[10]["timestamp_ms"],
        "phase":"refusal_summary","missing_grant":30,"throttled":127,"policy":1})
    );
    journal.refuse(Early::Throttled, None, None).await.unwrap();
    assert_eq!(pair.lines().len(), 12);
    assert_eq!(pair.lines()[11]["operator"], Value::Null);
}

fn full_disk(journal: &Journal) {
    journal
        .writer
        .sender
        .try_send(super::super::Request::Inject(Box::new(|| {
            Err(io::ErrorKind::StorageFull.into())
        })))
        .unwrap();
}

#[tokio::test]
async fn unavailable_intent_does_not_start_work_or_invent_a_cancellation() {
    let pair = Pair::new();
    let journal = pair.open();
    let operator = Principal::from_verified("directory", "private-operator").unwrap();
    let request = request(&operator);
    journal.writer.health.lock().unwrap().advance(0);
    full_disk(&journal);
    assert!(journal.begin(&request).await.is_err());
    assert!(journal.begin(&request).await.is_err());
    let mut metrics = String::new();
    journal.write_metrics(&mut metrics);
    assert!(metrics.contains("mokeql_preview_journal_state{state=\"unhealthy\"} 1"));
    assert!(metrics.contains("mokeql_preview_journal_denials_total{reason=\"backoff\"} 1\n"));
    for private in [
        "private-operator",
        "directory",
        "employee",
        "grant-7",
        "reviewer",
        "access_audit",
    ] {
        assert!(!metrics.contains(private));
    }
    assert!(pair.lines().is_empty());
    journal.writer.health.lock().unwrap().advance(100);
    journal
        .begin(&request)
        .await
        .unwrap()
        .stop(Stop::Timeout)
        .await
        .unwrap();
    assert_eq!(pair.lines()[1]["outcome"], "timeout");
}

async fn ready(journal: &Journal) -> Attempt<'_> {
    let operator = Principal::from_verified("directory", "operator").unwrap();
    let target = Principal::from_verified("directory", "employee").unwrap();
    let mut request = request(&operator);
    request.operation = Operation::McpToolsList;
    let mut attempt = journal.begin(&request).await.unwrap();
    attempt.verified(&target, "analyst").await.unwrap();
    attempt.lookup(Ok(())).await.unwrap();
    attempt
}

#[tokio::test]
async fn a_fault_before_dispatch_prevents_the_read_and_a_fault_after_it_withholds_data() {
    for before in [true, false] {
        let pair = Pair::new();
        let journal = pair.open();
        let attempt = ready(&journal).await;
        if before {
            full_disk(&journal);
        }
        let called = std::cell::Cell::new(false);
        let result = attempt
            .dispatch(
                vec![],
                Ok(|| async {
                    called.set(true);
                    full_disk(&journal);
                    Ok("buffered reply")
                }),
            )
            .await;
        assert_eq!(called.get(), !before);
        assert!(result.is_err());
        assert_eq!(
            pair.lines().last().unwrap()["phase"],
            if before { "target_lookup" } else { "models" }
        );
    }
}

#[tokio::test]
async fn a_dropped_attempt_after_its_deadline_records_timeout() {
    let pair = Pair::new();
    let journal = pair.open();
    let operator = Principal::from_verified("directory", "operator").unwrap();
    let mut request = request(&operator);
    request.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let attempt = journal.begin(&request).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(6)).await;
    drop(attempt);
    tokio::time::resume();
    // Wait for the same writer to acknowledge a later intent.
    let _later = journal.begin(&request).await.unwrap();
    assert_eq!(pair.lines()[1]["outcome"], "timeout");
}

#[tokio::test]
async fn cancelled_discovery_and_failure_are_terminal_even_without_models() {
    let pair = Pair::new();
    let journal = pair.open();
    drop(ready(&journal).await);
    let result = ready(&journal)
        .await
        .dispatch::<(), _>(vec![], Ok(|| async { Err(Stop::Failed(Reason::Read)) }))
        .await;
    assert!(result.is_err());
    let lines = pair.lines();
    assert_eq!(lines[3]["outcome"], "cancelled");
    assert_eq!(lines[3]["attempt"], lines[0]["attempt"]);
    assert_eq!(lines[3]["reason"], "cancelled");
    assert_eq!(lines[8]["outcome"], "failed");
    assert_eq!(lines[8]["reason"], "read");
    assert_eq!(lines[8]["models"], json!([]));
    assert_eq!(lines[8]["operation"], "mcp_tools_list");
}

#[tokio::test]
async fn a_late_success_acknowledgement_never_releases_data() {
    use std::sync::mpsc;
    use std::time::Duration;
    let pair = Pair::new();
    let journal = pair.open();
    let attempt = ready(&journal).await;
    let (release, blocked) = mpsc::channel();
    let (entered, started) = tokio::sync::oneshot::channel();
    let read = || async {
        journal
            .writer
            .sender
            .try_send(super::super::Request::Inject(Box::new(move || {
                entered.send(()).unwrap();
                let _ = blocked.recv_timeout(Duration::from_secs(10));
                Ok(())
            })))
            .unwrap();
        Ok("private reply")
    };
    let pending = attempt.dispatch(vec![], Ok(read));
    tokio::pin!(pending);
    tokio::select! {
        _ = &mut pending => panic!("released before sync"),
        result = started => result.unwrap(),
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(2001)).await;
    assert!(pending.await.is_err());
    release.send(()).unwrap();
    let mut metrics = String::new();
    journal.write_metrics(&mut metrics);
    assert!(metrics.contains("mokeql_preview_journal_denials_total{reason=\"timeout\"} 1"));
}

#[tokio::test]
async fn rotation_and_torn_restart_preserve_committed_pairs_and_open_intents() {
    use std::io::Write as _;
    let original = Pair::new();
    let journal = original.open();
    let operator = Principal::from_verified("directory", "operator").unwrap();
    let target = Principal::from_verified("directory", "employee").unwrap();
    let mut attempt = journal.begin(&request(&operator)).await.unwrap();
    attempt.verified(&target, "analyst").await.unwrap();
    attempt.lookup(Ok(())).await.unwrap();
    attempt
        .dispatch(vec!["sales:Orders".into()], Ok(|| async { Ok(()) }))
        .await
        .unwrap();
    let records = original.lines();
    let mut pair = Pair::new();
    let summary = json!({"timestamp_ms":1,"phase":"refusal_summary","missing_grant":1,"throttled":0,"policy":0});
    // Fill one segment with independently checksummed records. The final
    // intent is open. The following uncommitted line must never close it.
    let mut open_intent = records[0].clone();
    open_intent["attempt"] = json!(Uuid::new_v4());
    for record in std::iter::repeat_n(&summary, 250)
        .chain(&records)
        .chain([&open_intent])
    {
        let mut bytes = serde_json::to_vec(record).unwrap();
        bytes.resize(16383, b' ');
        bytes.push(b'\n');
        pair.log.write_all(&bytes).unwrap();
        pair.checkpoint
            .write_all(blake3::hash(&bytes).as_bytes())
            .unwrap();
    }
    let mut sealed_path = pair.log.path().as_os_str().to_owned();
    sealed_path.push(".sealed");
    let rotated = pair.open();
    assert!(pair.lines().is_empty());
    let frame = std::fs::read(&sealed_path).unwrap();
    let archived: Vec<Value> = std::str::from_utf8(&frame[40..])
        .unwrap()
        .lines()
        .skip(250)
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(&archived[..5], records);
    assert_eq!(archived[4]["target_role"], "analyst");
    assert_eq!(archived[4]["models"], json!(["sales:Orders"]));
    assert_eq!(archived[4]["outcome"], "success");
    assert_eq!(archived[5]["phase"], "intent");

    let intent = rotated.begin(&request(&operator)).await.unwrap();
    let prefix = pair.lines();
    std::mem::forget(intent);
    drop(rotated);
    // Wait for the worker to close its descriptors, as a process exit would.
    wait_unlocked(&pair);
    std::fs::OpenOptions::new()
        .append(true)
        .open(pair.log.path())
        .unwrap()
        .write_all(br#"{"timestamp_ms":12,"attempt":"unfinished"#)
        .unwrap();
    let restarted = pair.open();
    assert_eq!(pair.lines(), prefix);
    assert_eq!(std::fs::read(&sealed_path).unwrap(), frame);
    let mut metrics = String::new();
    restarted.write_metrics(&mut metrics);
    assert!(metrics.contains("mokeql_preview_journal_tail_repairs_total 1"));
    drop(restarted);
    wait_unlocked(&pair);
    std::fs::write(pair.checkpoint.path(), [0; 32]).unwrap();
    assert!(Journal::open(pair.log.path(), pair.checkpoint.path()).is_err());
    assert_eq!(pair.lines(), prefix);
}

fn wait_unlocked(pair: &Pair) {
    let start = std::time::Instant::now();
    loop {
        let file = std::fs::File::open(pair.checkpoint.path()).unwrap();
        if file.try_lock().is_ok() {
            return;
        }
        assert!(start.elapsed() < super::super::DEADLINE);
        std::thread::yield_now();
    }
}

#[tokio::test]
async fn a_full_queue_never_admits_an_intent() {
    use std::sync::mpsc;
    let pair = Pair::new();
    let journal = pair.open();
    let (release, blocked) = mpsc::channel();
    let (started, wait) = mpsc::channel();
    journal
        .writer
        .sender
        .try_send(super::super::Request::Inspect(Box::new(move || {
            started.send(()).unwrap();
            let _ = blocked.recv_timeout(std::time::Duration::from_secs(10));
        })))
        .unwrap();
    wait.recv_timeout(super::super::DEADLINE).unwrap();
    for _ in 0..256 {
        journal
            .writer
            .sender
            .try_send(super::super::Request::Inspect(Box::new(|| {})))
            .unwrap();
    }
    let operator = Principal::from_verified("issuer", "operator").unwrap();
    assert!(journal.begin(&request(&operator)).await.is_err());
    release.send(()).unwrap();
    assert!(pair.lines().is_empty());
    let mut metrics = String::new();
    journal.write_metrics(&mut metrics);
    assert!(metrics.contains("mokeql_preview_journal_denials_total{reason=\"queue\"} 1"));
}

#[tokio::test]
async fn rejected_lookup_cannot_dispatch_after_the_writer_recovers() {
    let pair = Pair::new();
    let journal = pair.open();
    let operator = Principal::from_verified("directory", "operator").unwrap();
    let target = Principal::from_verified("directory", "employee").unwrap();
    let mut attempt = journal.begin(&request(&operator)).await.unwrap();
    attempt.verified(&target, "analyst").await.unwrap();
    journal.writer.health.lock().unwrap().advance(0);
    full_disk(&journal);
    assert!(attempt.lookup(Ok(())).await.is_err());
    journal.writer.health.lock().unwrap().advance(100);
    let result = attempt
        .dispatch(vec!["sales:Orders".into()], Ok(|| async { Ok("leak") }))
        .await;
    assert!(result.is_err());
    assert_eq!(pair.lines().len(), 2);
}

#[tokio::test]
async fn planning_denials_preserve_resolved_dependencies_without_dispatch() {
    let pair = Pair::new();
    let journal = pair.open();
    let operator = Principal::from_verified("directory", "operator").unwrap();
    let target = Principal::from_verified("directory", "employee").unwrap();
    let mut attempt = journal.begin(&request(&operator)).await.unwrap();
    attempt.verified(&target, "analyst").await.unwrap();
    attempt.lookup(Ok(())).await.unwrap();
    let denied =
        Err::<fn() -> std::future::Ready<Result<(), Stop>>, _>(Stop::Denied(Reason::Policy));
    assert!(
        attempt
            .dispatch(vec!["sales:Orders".into()], denied)
            .await
            .is_err()
    );
    let lines = pair.lines();
    assert_eq!(lines[3]["models"], json!(["sales:Orders"]));
    assert_eq!(lines[3]["outcome"], "denied");
    assert_eq!(lines[3]["reason"], "policy");
}
