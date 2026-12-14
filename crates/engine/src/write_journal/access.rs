//! Durable access records share the write journal's file protections, never
//! its locks, failure counter, receipt recovery or record format.
use super::{
    Principal, Subject, now,
    storage::{DEADLINE, Files, Kind, MAX_LINE},
};
use mokeql_metadata::entitlements::AccessAudit;
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Hit,
    Fill,
    Denied,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    SourceFailure,
    TooLarge,
    Policy,
    Cap,
    Reload,
    Cancelled,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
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
    Append(Vec<u8>, oneshot::Sender<()>),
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
    failed: AtomicBool,
}

impl Journal {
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
        let paths = (log.clone(), checkpoint.clone());
        if let Some(journal) = live
            .iter()
            .filter_map(Weak::upgrade)
            .find(|j| j.paths == paths)
        {
            let (verified, validation) = mpsc::sync_channel(1);
            journal
                .send(Request::Validate(verified))
                .map_err(|_| unavailable())?;
            if !validation
                .recv_timeout(RECOVERY)
                .map_err(|_| unavailable())?
            {
                journal.failed.store(true, Ordering::Release);
                return Err(unavailable());
            }
            // Recheck the live pair and timeout latch before publication.
            journal
                .send(Request::Verify(ready))
                .map_err(|_| unavailable())?;
            startup.recv_timeout(DEADLINE).map_err(|_| unavailable())?;
            if journal.failed.load(Ordering::Acquire) {
                return Err(unavailable());
            }
            return Ok(journal);
        }
        anyhow::ensure!(live.len() < 32, "too many live access journals");
        let (sender, requests) = mpsc::sync_channel(256);
        std::thread::Builder::new().spawn(move || {
            let Ok((mut files, _)) = Files::open(&log, &checkpoint, Kind::Access) else {
                return;
            };
            if ready.send(()).is_err() {
                return;
            }
            for request in requests {
                match request {
                    Request::Append(line, ack) => {
                        if files.append(&line).is_err() {
                            break;
                        }
                        let _ = ack.send(());
                    }
                    Request::Validate(ack) => {
                        let Ok(check) = files.access_validation() else {
                            break;
                        };
                        let _ = std::thread::Builder::new().spawn(move || {
                            let _ = ack.send(check().is_ok());
                        });
                    }
                    Request::Verify(ack) => {
                        if files.verify().is_err() {
                            break;
                        }
                        let _ = ack.send(());
                    }
                }
            }
        })?;
        startup.recv_timeout(RECOVERY).map_err(|_| unavailable())?;
        let journal = Arc::new(Self {
            paths,
            key: rand::random(),
            sender,
            failed: AtomicBool::new(false),
        });
        live.push(Arc::downgrade(&journal));
        Ok(journal)
    }

    fn send(&self, request: Request) -> io::Result<()> {
        if self.failed.load(Ordering::Acquire) || self.sender.try_send(request).is_err() {
            return Err(io::ErrorKind::Other.into());
        }
        Ok(())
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
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        let (ack, reply) = oneshot::channel();
        if line.len() > MAX_LINE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.send(Request::Append(line, ack))?;
        if !matches!(tokio::time::timeout(DEADLINE, reply).await, Ok(Ok(()))) {
            self.failed.store(true, Ordering::Release);
            return Err(io::ErrorKind::Other.into());
        }
        Ok(())
    }
}
