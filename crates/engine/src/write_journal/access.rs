//! Durable access records share the write journal's file protections, never
//! its locks, failure counter, receipt recovery or record format.
mod health;
mod segments;
use segments::Segments;
pub(super) const SEGMENT_BYTES: u64 = 4 * 1024 * 1024;
use super::{
    Principal, Subject, now,
    storage::{DEADLINE, Kind, MAX_LINE},
};
use health::{Caller, Failure, Health, Work};
use mokeql_metadata::entitlements::AccessAudit;
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex, Weak, mpsc},
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Hit,
    Fill,
    Denied,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    SourceFailure,
    TooLarge,
    Policy,
    Cap,
    Reload,
    Cancelled,
}

/// Admission at the durable fence, independent of the entitlement outcome.
/// Admission does not imply connector success or delivery of the response.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkingSet {
    Create,
    Read,
    Drop,
    CreateRefused,
    ReadRefused,
    DropRefused,
}

impl WorkingSet {
    pub(crate) fn refused(self) -> Self {
        match self {
            Self::Create | Self::CreateRefused => Self::CreateRefused,
            Self::Read | Self::ReadRefused => Self::ReadRefused,
            Self::Drop | Self::DropRefused => Self::DropRefused,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) working_set: Option<WorkingSet>,
    timestamp_ms: u128,
    metadata_version: u64,
    principal: Option<Subject>,
    digest: Option<String>,
    models: Vec<String>,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
}

enum Request {
    #[cfg(test)]
    Inspect(Box<dyn FnOnce() + Send>),
    #[cfg(test)]
    Inject(Box<dyn FnOnce() -> io::Result<()> + Send>),
    Append {
        line: Vec<u8>,
        caller: Caller,
        epoch: u64,
        ack: oneshot::Sender<Result<(), &'static str>>,
    },
    Validate(mpsc::SyncSender<bool>),
    Verify(mpsc::SyncSender<()>),
}

const RECOVERY: Duration = Duration::from_secs(30);
// A generation can still own both OS locks when its successor loads.
// Weak references by exact file pair, pruned on open, at most 32 live pairs.
static LIVE: Mutex<Vec<Weak<Journal>>> = Mutex::new(Vec::new());

pub(crate) struct Journal {
    key: [u8; 32],
    paths: (PathBuf, PathBuf),
    sender: mpsc::SyncSender<Request>,
    health: Arc<Mutex<Health>>,
}

impl Journal {
    pub(crate) async fn refusal(&self, mut record: Record, models: Vec<String>) -> io::Result<()> {
        record.timestamp_ms = now();
        record.working_set = record.working_set.map(WorkingSet::refused);
        self.append(record, models).await
    }

    pub(crate) fn open(config: &AccessAudit) -> anyhow::Result<Arc<Self>> {
        let (log, checkpoint) = (config.journal.clone(), config.checkpoint.clone());
        anyhow::ensure!(
            log.is_absolute() && checkpoint.is_absolute(),
            "expected absolute access journal and checkpoint paths"
        );
        let unavailable = || anyhow::anyhow!("access journal unavailable");
        let mut live = LIVE.lock().map_err(|_| unavailable())?;
        live.retain(|weak| weak.strong_count() > 0);
        let (ready, startup) = mpsc::sync_channel(1);
        let paths = (log, checkpoint);
        if let Some(journal) = live
            .iter()
            .filter_map(Weak::upgrade)
            .find(|j| j.paths == paths)
        {
            let (verified, validation) = mpsc::sync_channel(1);
            journal
                .sender
                .try_send(Request::Validate(verified))
                .map_err(|_| unavailable())?;
            if !validation
                .recv_timeout(RECOVERY)
                .map_err(|_| unavailable())?
            {
                return Err(unavailable());
            }
            // Recheck the live pair before publication.
            journal
                .sender
                .try_send(Request::Verify(ready))
                .map_err(|_| unavailable())?;
            startup.recv_timeout(DEADLINE).map_err(|_| unavailable())?;
            journal.health.lock().unwrap().expedite();
            return Ok(journal);
        }
        anyhow::ensure!(live.len() < 32, "too many live access journals");
        let journal = Self::start(paths, Kind::Access).map_err(|_| unavailable())?;
        live.push(Arc::downgrade(&journal));
        Ok(journal)
    }

    // Preview uses the same writer, with its own locks, schema and health.
    // It can never borrow a live access writer through the reload registry.
    fn start(paths: (PathBuf, PathBuf), kind: Kind) -> anyhow::Result<Arc<Self>> {
        let (log, checkpoint) = paths.clone();
        let (ready, startup) = mpsc::sync_channel(1);
        let (sender, requests) = mpsc::sync_channel(256);
        let health = Arc::new(Mutex::new(Health::new(kind)));
        let state = health.clone();
        std::thread::Builder::new().spawn(move || {
            let Ok(files) = Segments::open(&log, &checkpoint, kind, &state) else {
                return;
            };
            if ready.send(()).is_err() {
                return;
            }
            run(files, requests, &state);
        })?;
        startup
            .recv_timeout(RECOVERY)
            .map_err(|_| anyhow::anyhow!("journal unavailable"))?;
        Ok(Arc::new(Self {
            paths,
            key: rand::random(),
            sender,
            health,
        }))
    }

    pub(crate) fn write_metrics(&self, out: &mut String) {
        self.health.lock().unwrap().write_metrics(out);
    }

    pub(crate) fn record(
        &self,
        principal: Option<&Principal>,
        metadata_version: u64,
        decision: Result<(Outcome, &impl Serialize), Reason>,
    ) -> io::Result<Record> {
        let (outcome, digest, reason) = match decision {
            Ok((outcome, values)) => {
                let mut hash = blake3::Hasher::new_keyed(&self.key);
                serde_json::to_writer(&mut hash, values)?;
                (outcome, Some(hash.finalize().to_hex().to_string()), None)
            }
            Err(reason) => (Outcome::Denied, None, Some(reason)),
        };
        Ok(Record {
            working_set: None,
            timestamp_ms: now(),
            metadata_version,
            principal: principal.map(|principal| Subject {
                issuer: principal.issuer().into(),
                subject: principal.subject().into(),
            }),
            digest,
            reason,
            models: Vec::new(),
            outcome,
        })
    }

    pub(crate) async fn append(&self, mut record: Record, models: Vec<String>) -> io::Result<()> {
        record.models = models;
        let line = serde_json::to_vec(&record)?;
        let caller = record.principal.map(|p| (p.issuer, p.subject));
        self.enqueue(line, caller)?.await
    }

    // Queue synchronously so dropping an attempt can submit cancellation
    // even during runtime shutdown. Only acknowledgement requires a task.
    fn enqueue(
        &self,
        mut line: Vec<u8>,
        caller: Caller,
    ) -> io::Result<impl Future<Output = io::Result<()>> + '_> {
        line.push(b'\n');
        if line.len() > MAX_LINE {
            return Err(self.health.lock().unwrap().deny("oversized"));
        }
        let (ack, reply) = oneshot::channel();
        let epoch = {
            let mut health = self.health.lock().unwrap();
            let epoch = health
                .admit(&caller)
                .map_err(|reason| health.deny(reason))?;
            if let Err(error) = self.sender.try_send(Request::Append {
                line,
                caller,
                epoch,
                ack,
            }) {
                let (mpsc::TrySendError::Full(Request::Append { caller, .. })
                | mpsc::TrySendError::Disconnected(Request::Append { caller, .. })) = error
                else {
                    unreachable!()
                };
                health.release(&caller);
                return Err(health.deny("queue"));
            }
            health.queued();
            epoch
        };
        Ok(async move {
            match tokio::time::timeout(DEADLINE, reply).await {
                Ok(Ok(Ok(()))) => Ok(()),
                Ok(Ok(Err(reason))) => Err(self.health.lock().unwrap().deny(reason)),
                _ => {
                    let mut health = self.health.lock().unwrap();
                    if health.current(epoch) {
                        health.fail(Failure::Timeout);
                    }
                    Err(health.deny("timeout"))
                }
            }
        })
    }
}

fn run(mut files: Segments, requests: mpsc::Receiver<Request>, state: &Arc<Mutex<Health>>) {
    #[cfg(test)]
    let mut fault = None;
    for request in requests {
        match request {
            #[cfg(test)]
            Request::Inspect(inspect) => inspect(),
            #[cfg(test)]
            Request::Inject(inject) => fault = Some(inject),
            Request::Append {
                line,
                caller,
                epoch,
                ack,
            } => {
                // Old work cannot repair or extend an outage. Check
                // again after I/O in case an acknowledgement timed out.
                let work = state.lock().unwrap().start(epoch);
                if matches!(work, Work::Expired) {
                    state.lock().unwrap().release(&caller);
                    let _ = ack.send(Err("backoff"));
                    continue;
                }
                let mut write = || {
                    if matches!(work, Work::Recover) {
                        files.recover()?;
                    }
                    #[cfg(test)]
                    if let Some(inject) = fault.take() {
                        inject()?;
                    }
                    files.append(&line)
                };
                let result = write();
                let reply = state.lock().unwrap().finish(&caller, epoch, result.is_ok());
                let _ = ack.send(reply);
            }
            Request::Validate(ack) => {
                // A scan can finish after the reload's deadline. Publish a
                // detected fault even when nobody is left to receive the reply.
                let health = Arc::clone(state);
                let report = move |valid: bool| {
                    if !valid {
                        health.lock().unwrap().fail(Failure::Validation);
                    }
                    let _ = ack.send(valid);
                };
                if state.lock().unwrap().unhealthy() {
                    report(files.recover().is_ok());
                    continue;
                }
                let Ok(check) = files.access_validation() else {
                    report(false);
                    continue;
                };
                let _ = std::thread::Builder::new().spawn(move || {
                    report(check().is_ok());
                });
            }
            Request::Verify(ack) => {
                if files.verify().is_err() {
                    state.lock().unwrap().fail(Failure::Validation);
                    continue;
                }
                let _ = ack.send(());
            }
        }
    }
}

// A blocked diagnostic pipe must not extend an append deadline.
pub(super) fn warn(source: &'static str, message: &'static str) {
    static WARNINGS: std::sync::LazyLock<mpsc::SyncSender<(&'static str, &'static str)>> =
        std::sync::LazyLock::new(|| {
            let (sender, messages) = mpsc::sync_channel(64);
            let _ = std::thread::Builder::new().spawn(move || {
                use std::io::Write as _;
                for (source, message) in messages {
                    let _ = writeln!(std::io::stderr(), "WARN {source}: {message}");
                }
            });
            sender
        });
    let _ = WARNINGS.try_send((source, message));
}

#[cfg(all(test, unix))]
mod tests;

#[cfg_attr(
    not(all(unix, any(test, feature = "private-preview"))),
    allow(dead_code)
)]
pub(crate) mod preview;
