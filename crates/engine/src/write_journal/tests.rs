use super::*;
use tempfile::NamedTempFile;

#[test]
fn denial_is_attributable_without_http_audit() {
    let log = NamedTempFile::new().unwrap();
    let checkpoint = NamedTempFile::new().unwrap();
    let mut journal = Journal::open(log.path(), checkpoint.path()).unwrap();
    let principal = Principal::from_verified("issuer", "caller").unwrap();
    let role = Role::new("reader");
    journal
        .deny(Attempt {
            started: Instant::now(),
            operation: OperationId::generate(),
            principal: Some(&principal),
            role: Some(&role),
            grant: None,
            revision: 42,
            phase: Phase::Preview,
            transport: Transport::Http,
            confirmation: Confirmation::NotRequested,
        })
        .unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(log.path()).unwrap()).unwrap();
    assert_eq!(
        record["principal"],
        serde_json::json!({"issuer":"issuer","subject":"caller"})
    );
    assert_eq!(record["role"], "reader");
    assert_eq!(record["outcome"], "denied");
    assert_eq!(record["command"], serde_json::Value::Null);
    assert_eq!(record["revision"], 42);
    assert!(checkpoint.as_file().metadata().unwrap().len() > 0);
}

struct Fixture {
    log: NamedTempFile,
    checkpoint: NamedTempFile,
    principal: Principal,
    role: Role,
    grant: WriteGrant,
}

impl Fixture {
    fn new() -> Self {
        Self {
            log: NamedTempFile::new().unwrap(),
            checkpoint: NamedTempFile::new().unwrap(),
            principal: Principal::from_verified("directory", "opaque").unwrap(),
            role: Role::new("operator"),
            grant: WriteGrant {
                command: serde_json::from_str(r#"{"subgraph":"sales","name":"cancelOrder"}"#)
                    .unwrap(),
                touches: serde_json::from_str(r#"[{"subgraph":"sales","name":"Orders"}]"#).unwrap(),
                destructive: true,
            },
        }
    }

    fn open(&self) -> Journal {
        Journal::open(self.log.path(), self.checkpoint.path()).unwrap()
    }

    fn attempt(&self, phase: Phase) -> Attempt<'_> {
        Attempt {
            started: Instant::now(),
            operation: OperationId::generate(),
            principal: Some(&self.principal),
            role: Some(&self.role),
            grant: Some(&self.grant),
            revision: 17,
            phase,
            transport: Transport::Stdio,
            confirmation: Confirmation::Pending,
        }
    }

    fn records(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.log.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn dropping_a_challenge_records_cancellation_under_the_same_attempt() {
    let f = Fixture::new();
    let mut journal = f.open();
    let guard = journal.begin(f.attempt(Phase::Challenge)).unwrap();
    assert_eq!(f.records()[0]["outcome"], "intent");
    drop(guard);
    let records = f.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["outcome"], "cancelled");
    assert_eq!(records[1]["attempt"], records[0]["attempt"]);
    assert_eq!(records[1]["operation"], records[0]["operation"]);
    assert_eq!(records[1]["principal"]["subject"], "opaque");
    assert_eq!(records[1]["command"], "sales:cancelOrder");
    assert_eq!(records[1]["tags"], serde_json::json!(["sales:Orders"]));
    assert_eq!(records[1]["transport"], "stdio");
    assert_eq!(records[1].as_object().unwrap().len(), 14);
}

#[test]
fn crash_after_intent_requires_a_matching_receipt_before_more_work() {
    let f = Fixture::new();
    let attempt = f.attempt(Phase::Execute);
    let operation = attempt.operation;
    {
        let mut journal = f.open();
        // Simulate process death before any destructor can report the outcome.
        std::mem::forget(journal.begin(attempt).unwrap());
    }
    let mut journal = f.open();
    let pending = journal.pending().unwrap();
    assert_eq!(pending.operation, operation);
    assert_eq!(pending.command, "sales:cancelOrder");
    assert!(journal.begin(f.attempt(Phase::Preview)).is_err());
    assert!(
        journal
            .reconcile(OperationId::generate(), Resolution::Committed)
            .is_err()
    );
    journal.reconcile(operation, Resolution::Committed).unwrap();
    drop(journal);
    let mut journal = f.open();
    assert!(journal.pending().is_none());
    journal
        .begin(f.attempt(Phase::Preview))
        .unwrap()
        .finish(Completion::Succeeded)
        .unwrap();
    assert_eq!(f.records().last().unwrap()["outcome"], "succeeded");
}

#[test]
fn a_fault_in_either_sink_latches_shut_before_dispatch() {
    for damage_checkpoint in [false, true] {
        let f = Fixture::new();
        let mut journal = f.open();
        let target = if damage_checkpoint {
            &f.checkpoint
        } else {
            &f.log
        };
        target.as_file().set_len(1).unwrap();
        assert!(journal.begin(f.attempt(Phase::Execute)).is_err());
        target.as_file().set_len(0).unwrap();
        let latched = failures();
        assert!(journal.begin(f.attempt(Phase::Execute)).is_err());
        assert!(journal.deny(f.attempt(Phase::Preview)).is_err());
        // Other tests may also increment the process-wide counter.
        assert!(failures() >= latched + 2);
        assert!(f.records().is_empty());
    }
}

#[test]
fn unresolved_and_unsafe_fields_cannot_open_an_intent() {
    let f = Fixture::new();
    let mut journal = f.open();
    let mut attempt = f.attempt(Phase::Execute);
    attempt.principal = None;
    assert!(journal.begin(attempt).is_err());
    assert_eq!(f.records()[0]["principal"], serde_json::Value::Null);
    for role in ["admin\nsecret", &"a".repeat(513)] {
        let role = Role::new(role);
        let mut attempt = f.attempt(Phase::Preview);
        attempt.role = Some(&role);
        assert!(journal.begin(attempt).is_err());
    }
    assert!(
        f.records()
            .iter()
            .all(|record| record["outcome"] == "denied")
    );
    assert!(
        !std::fs::read_to_string(f.log.path())
            .unwrap()
            .contains("secret")
    );
}

#[test]
fn torn_outcome_preserves_the_verified_intent_and_refuses_writes() {
    use std::io::Write as _;
    let f = Fixture::new();
    let mut journal = f.open();
    let attempt = f.attempt(Phase::Execute);
    let operation = attempt.operation;
    let guard = journal.begin(attempt).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(f.log.path())
        .unwrap();
    file.write_all(b"{\"outc").unwrap();
    assert_eq!(
        guard.finish(Completion::Succeeded),
        Err(Error::Indeterminate)
    );
    drop(journal);
    let mut journal = f.open();
    assert_eq!(journal.pending().unwrap().operation, operation);
    assert!(journal.reconcile(operation, Resolution::Committed).is_err());
    assert!(journal.begin(f.attempt(Phase::Preview)).is_err());
}

#[test]
fn no_grants_install_no_journal() {
    let settings = mokeql_metadata::Resolved::default();
    assert!(Journal::for_grants(&settings).unwrap().is_none());
}

#[test]
fn a_replaced_file_cannot_acknowledge_an_intent() {
    for replace_checkpoint in [true, false] {
        let f = Fixture::new();
        let mut journal = f.open();
        let target = if replace_checkpoint {
            &f.checkpoint
        } else {
            &f.log
        };
        let replacement = NamedTempFile::new().unwrap();
        std::fs::rename(replacement.path(), target.path()).unwrap();
        assert!(journal.begin(f.attempt(Phase::Execute)).is_err());
        assert!(f.records().is_empty());
    }
}

#[test]
fn oversized_grants_get_a_bounded_refusal_with_the_writer_preserved() {
    let mut f = Fixture::new();
    f.grant.touches = (0..128)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "subgraph":"sales","name":format!("Model{i}{}", "a".repeat(128))
            }))
            .unwrap()
        })
        .collect();
    let mut journal = f.open();
    assert!(journal.begin(f.attempt(Phase::Execute)).is_err());
    let records = f.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["outcome"], "denied");
    assert_eq!(records[0]["principal"]["subject"], "opaque");
    assert_eq!(records[0]["command"], "sales:cancelOrder");
    assert_eq!(records[0]["tags"], serde_json::Value::Null);
}

#[test]
fn locked_private_files_and_valid_checkpoints_are_mandatory() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let mut journal = f.open();
    assert!(Journal::open(f.log.path(), f.checkpoint.path()).is_err());
    journal.deny(f.attempt(Phase::Preview)).unwrap();
    drop(journal);
    std::fs::write(f.checkpoint.path(), [0; 32]).unwrap();
    assert!(Journal::open(f.log.path(), f.checkpoint.path()).is_err());
    let f = Fixture::new();
    f.log
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .unwrap();
    assert!(Journal::open(f.log.path(), f.checkpoint.path()).is_err());
}

#[test]
fn lost_execution_reply_keeps_the_attempt_open_after_restart() {
    let f = Fixture::new();
    for outcome in [Completion::Cancelled, Completion::Indeterminate] {
        let mut journal = f.open();
        let attempt = f.attempt(Phase::Execute);
        let operation = attempt.operation;
        assert_eq!(
            journal.begin(attempt).unwrap().finish(outcome),
            Err(Error::Indeterminate)
        );
        drop(journal);
        let mut journal = f.open();
        assert_eq!(journal.pending().unwrap().operation, operation);
        journal
            .reconcile(operation, Resolution::NotCommitted)
            .unwrap();
    }
}
