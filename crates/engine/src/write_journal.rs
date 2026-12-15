//! Durable MCP write audit (ADR 0030). Dispatch is still disabled.

pub(crate) mod access;
mod storage;
#[cfg(all(test, unix))]
mod tests;

use hasura_authn_core::{Principal, Role};
use mcp::WriteGrant;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static FAILURES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn failures() -> u64 {
    FAILURES.load(Ordering::Relaxed)
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("write journal unavailable")]
    Unavailable,
    #[error("write denied")]
    Denied,
    #[error("unmatched recovery operation")]
    Mismatch,
    #[error("write outcome indeterminate, reconcile before resuming")]
    Indeterminate,
}

impl Error {
    fn fault() -> Self {
        // A broken or stalled diagnostic pipe must never panic during
        // cancellation or extend a journal deadline. Alert once per process.
        if FAILURES.fetch_add(1, Ordering::Relaxed) == 0 {
            let _ = std::thread::Builder::new().spawn(|| {
                use std::io::Write as _;
                let _ = writeln!(std::io::stderr(), "MCP write journal fault, writes refused");
            });
        }
        Self::Unavailable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationId(Uuid);

impl OperationId {
    /// Start an operation. Subsequent rounds reuse the verified binding's ID.
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Preview,
    Challenge,
    Execute,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Http,
    Stdio,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confirmation {
    NotRequested,
    Pending,
    Accepted,
    Declined,
    Cancelled,
    Expired,
    Invalid,
}

/// Only trusted context and compiled metadata enter the journal. No request
/// document, argument map, connector output, token or error string.
pub struct Attempt<'a> {
    pub started: Instant,
    pub operation: OperationId,
    pub principal: Option<&'a Principal>,
    pub role: Option<&'a Role>,
    pub grant: Option<&'a WriteGrant>,
    pub revision: u64,
    pub phase: Phase,
    pub transport: Transport,
    pub confirmation: Confirmation,
}

#[derive(Clone, Serialize, Deserialize)]
struct Subject {
    issuer: String,
    subject: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completion {
    Succeeded,
    Failed,
    Cancelled,
    Indeterminate,
}

/// Only after an authoritative receipt check. Absence of a receipt alone
/// cannot exclude a late commit.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Committed,
    NotCommitted,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Intent,
    Denied,
    #[serde(untagged)]
    Finished(Completion),
    #[serde(untagged)]
    Reconciled(Resolution),
}

#[derive(Serialize, Deserialize)]
struct Record {
    operation: OperationId,
    attempt: Uuid,
    timestamp_ms: u128,
    transport: Transport,
    principal: Option<Subject>,
    role: Option<String>,
    command: Option<String>,
    destructive: Option<bool>,
    tags: Option<Vec<String>>,
    revision: u64,
    phase: Phase,
    confirmation: Confirmation,
    duration_us: u128,
    outcome: Outcome,
}

impl Attempt<'_> {
    fn record(self, outcome: Outcome) -> Record {
        // Unreportable metadata or role is unresolved. Never truncate a
        // name into a different identity or allocate an unbounded tag list.
        let safe = |name: &str| {
            !name.is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
        };
        let grant = self
            .grant
            .filter(|g| safe(&g.command.subgraph.to_string()) && safe(&g.command.name.to_string()));
        // Leave half the line for the bounded identity and command, fixed
        // fields and the longest possible duration and terminal outcome.
        let tags = grant.and_then(|g| {
            if g.touches.is_empty() || g.touches.len() > 128 {
                return None;
            }
            let mut remaining = 8192_usize;
            let mut names = Vec::new();
            for model in &g.touches {
                let graph = model.subgraph.to_string();
                let name = model.name.to_string();
                if !safe(&graph) || !safe(&name) {
                    return None;
                }
                let tag = format!("{graph}:{name}");
                remaining = remaining.checked_sub(serde_json::to_vec(&tag).ok()?.len() + 1)?;
                names.push(tag);
            }
            Some(names)
        });
        Record {
            operation: self.operation,
            attempt: Uuid::new_v4(),
            timestamp_ms: now(),
            transport: self.transport,
            principal: self.principal.map(|p| Subject {
                issuer: p.issuer().to_owned(),
                subject: p.subject().to_owned(),
            }),
            role: self
                .role
                .filter(|role| safe(&role.0))
                .map(|role| role.0.clone()),
            command: grant.map(|g| format!("{}:{}", g.command.subgraph, g.command.name)),
            destructive: grant.map(|g| g.destructive),
            tags,
            revision: self.revision,
            phase: self.phase,
            confirmation: self.confirmation,
            duration_us: self.started.elapsed().as_micros(),
            outcome,
        }
    }
}

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// One exclusive writer and at most one outstanding intent per journal.
/// Recovery has a constant memory bound regardless of journal age.
pub struct Journal {
    writer: storage::Writer,
    pending: Option<Record>,
}

pub struct Pending<'a> {
    pub operation: OperationId,
    pub attempt: Uuid,
    pub command: &'a str,
    pub phase: Phase,
    pub revision: u64,
}

impl Record {
    fn still_open(&self) -> bool {
        match self.outcome {
            Outcome::Intent | Outcome::Finished(Completion::Indeterminate) => true,
            Outcome::Finished(Completion::Cancelled) => matches!(self.phase, Phase::Execute),
            _ => false,
        }
    }
}

impl Journal {
    /// Called by the write module at installation. A configured path alone
    /// cannot enable writes, and HTTP audit configuration is irrelevant.
    pub fn for_grants(settings: &mokeql_metadata::Resolved) -> Result<Option<Self>, Error> {
        if settings
            .roles
            .values()
            .all(|s| s.write_procedures.is_empty())
        {
            return Ok(None);
        }
        let log = std::env::var_os("MOKEQL_WRITE_JOURNAL").ok_or_else(Error::fault)?;
        let checkpoint = std::env::var_os("MOKEQL_WRITE_CHECKPOINT").ok_or_else(Error::fault)?;
        Self::open(Path::new(&log), Path::new(&checkpoint)).map(Some)
    }

    pub fn open(log: &Path, checkpoint: &Path) -> Result<Self, Error> {
        let (writer, pending) = storage::Writer::open(log, checkpoint)?;
        Ok(Self { writer, pending })
    }

    pub fn pending(&self) -> Option<Pending<'_>> {
        let record = self.pending.as_ref()?;
        Some(Pending {
            operation: record.operation,
            attempt: record.attempt,
            command: record.command.as_deref()?,
            phase: record.phase,
            revision: record.revision,
        })
    }

    pub fn reconcile(
        &mut self,
        operation: OperationId,
        resolution: Resolution,
    ) -> Result<(), Error> {
        if self
            .pending
            .as_ref()
            .is_none_or(|r| r.operation != operation)
        {
            return Err(Error::Mismatch);
        }
        self.complete(Outcome::Reconciled(resolution), None)
    }

    pub fn deny(&mut self, attempt: Attempt<'_>) -> Result<(), Error> {
        self.writer.append(&attempt.record(Outcome::Denied))
    }

    pub fn begin(&mut self, attempt: Attempt<'_>) -> Result<Intent<'_>, Error> {
        let started = attempt.started;
        let mut record = attempt.record(Outcome::Intent);
        if self.pending.is_some()
            || record.principal.is_none()
            || record.role.is_none()
            || record.command.is_none()
            || record.tags.is_none()
        {
            record.outcome = Outcome::Denied;
            self.writer.append(&record)?;
            return Err(Error::Denied);
        }
        self.writer.append(&record)?;
        self.pending = Some(record);
        Ok(Intent {
            journal: Some(self),
            started,
        })
    }

    fn complete(&mut self, outcome: Outcome, started: Option<Instant>) -> Result<(), Error> {
        let mut record = self.pending.take().expect("durable intent");
        record.outcome = outcome;
        let time = now();
        record.duration_us = started.map_or_else(
            || time.saturating_sub(record.timestamp_ms) * 1000,
            |s| s.elapsed().as_micros(),
        );
        record.timestamp_ms = time;
        let result = self.writer.append(&record);
        if result.is_err() || record.still_open() {
            self.pending = Some(record);
            return Err(Error::Indeterminate);
        }
        Ok(())
    }
}

/// Only returned after durable acknowledgement. Finish before releasing
/// a preview token, challenge or successful result.
#[must_use]
pub struct Intent<'a> {
    journal: Option<&'a mut Journal>,
    started: Instant,
}

impl Intent<'_> {
    pub fn finish(mut self, completion: Completion) -> Result<(), Error> {
        self.journal
            .take()
            .expect("unfinished")
            .complete(Outcome::Finished(completion), Some(self.started))
    }
}

impl Drop for Intent<'_> {
    fn drop(&mut self) {
        if let Some(journal) = self.journal.take() {
            let _ = journal.complete(Outcome::Finished(Completion::Cancelled), Some(self.started));
        }
    }
}
