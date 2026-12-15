//! Mandatory, independently locked preview audit (ADR 0031, G3).
mod refusals;
use super::{Journal as Writer, Kind, Principal, Subject};
pub(crate) use refusals::Early;
use serde::{Deserialize, Serialize};
use std::{io, path::Path, sync::Arc};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
#[error("Preview denied")]
pub(crate) struct Denied;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    GraphqlQuery,
    McpToolsList,
}

/// Only the authenticated operator and the exact grant-authorized request.
/// The requested subject is not a verified principal.
pub(crate) struct Request<'a> {
    pub operator: &'a Principal,
    pub role: &'a str,
    pub target: &'a str,
    pub grant_id: &'a str,
    pub ticket: &'a str,
    pub expires_at_ms: u64,
    pub certificate_sha256: [u8; 32],
    pub grant_digest: [u8; 32],
    pub metadata_version: u64,
    pub release_digest: [u8; 32],
    pub operation: Operation,
    pub deadline: tokio::time::Instant,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Issuer,
    Operator,
    Policy,
    Source,
    Reload,
    TooLarge,
    Deadline,
    Cancelled,
    Read,
}

pub(crate) enum Stop {
    Denied(Reason),
    Timeout,
    // G5 deferred reads use this on execution failure.
    #[cfg_attr(not(test), allow(dead_code))]
    Failed(Reason),
    Cancelled,
}

enum Event {
    Verified,
    Lookup(Result<(), Reason>),
    Models,
    Success,
    Stopped(Stop),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Intent,
    Verified,
    TargetLookup,
    Models,
    Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Success,
    Fill,
    Denied,
    Cancelled,
    Timeout,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptLine {
    timestamp_ms: u64,
    attempt: Uuid,
    phase: Phase,
    operation: Operation,
    operator: Subject,
    operator_role: String,
    requested_target: String,
    target: Option<Subject>,
    target_role: Option<String>,
    grant_id: String,
    ticket: String,
    expires_at_ms: u64,
    certificate_sha256: [u8; 32],
    grant_digest: [u8; 32],
    metadata_version: u64,
    release_digest: [u8; 32],
    models: Vec<String>,
    outcome: Option<Outcome>,
    reason: Option<Reason>,
}

fn now() -> u64 {
    u64::try_from(super::now()).unwrap_or(u64::MAX)
}

// Recovery must accept exactly these schemas, including identity-free
// summaries. Each starts with timestamp_ms for the torn-prefix check.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Record {
    Attempt(Box<AttemptLine>),
    Early(refusals::Line),
}

pub(in crate::write_journal) fn validate(line: &[u8]) -> serde_json::Result<()> {
    serde_json::from_slice::<Record>(line).map(drop)
}

fn subject(p: &Principal) -> Subject {
    Subject {
        issuer: p.issuer().into(),
        subject: p.subject().into(),
    }
}

pub(crate) struct Journal {
    refusals: std::sync::OnceLock<Arc<refusals::Window>>,
    writer: Arc<Writer>,
}

impl Journal {
    pub(crate) fn open(log: &Path, checkpoint: &Path) -> Result<Self, Denied> {
        if !log.is_absolute() || !checkpoint.is_absolute() {
            return Err(Denied);
        }
        let writer =
            Writer::start((log.into(), checkpoint.into()), Kind::Preview).map_err(|_| Denied)?;
        Ok(Self {
            writer,
            refusals: std::sync::OnceLock::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn write_metrics(&self, out: &mut String) {
        self.writer.write_metrics(out);
    }

    pub(crate) async fn begin(&self, request: &Request<'_>) -> Result<Attempt<'_>, Denied> {
        if ![
            request.role,
            request.target,
            request.grant_id,
            request.ticket,
        ]
        .into_iter()
        .all(Principal::valid_part)
        {
            self.refuse(
                Early::Policy,
                Some((request.operator, request.role)),
                Some(request.target),
            )
            .await?;
            return Err(Denied);
        }
        let mut attempt = Attempt {
            state: State::Ready,
            deadline: request.deadline,
            writer: &self.writer,
            record: AttemptLine {
                timestamp_ms: now(),
                attempt: Uuid::new_v4(),
                phase: Phase::Intent,
                operation: request.operation,
                operator: subject(request.operator),
                operator_role: request.role.into(),
                requested_target: request.target.into(),
                target: None,
                target_role: None,
                grant_id: request.grant_id.into(),
                ticket: request.ticket.into(),
                expires_at_ms: request.expires_at_ms,
                certificate_sha256: request.certificate_sha256,
                grant_digest: request.grant_digest,
                metadata_version: request.metadata_version,
                release_digest: request.release_digest,
                models: vec![],
                outcome: None,
                reason: None,
            },
        };
        attempt.commit().await?;
        Ok(attempt)
    }
}

enum State {
    Ready,
    AwaitingAck,
    Closed,
}

#[must_use]
pub(crate) struct Attempt<'a> {
    state: State,
    deadline: tokio::time::Instant,
    writer: &'a Writer,
    record: AttemptLine,
}

impl<'a> Attempt<'a> {
    fn submit(&self) -> Result<impl Future<Output = io::Result<()>> + 'a + use<'a>, Denied> {
        let operator = &self.record.operator;
        let line = serde_json::to_vec(&self.record).map_err(|_| Denied)?;
        self.writer
            .enqueue(
                line,
                Some((operator.issuer.clone(), operator.subject.clone())),
            )
            .map_err(|_| Denied)
    }

    async fn commit(&mut self) -> Result<(), Denied> {
        // An interrupted wait still has queued work. A rejected append
        // leaves the durable prefix for reconciliation, with no retry.
        if !matches!(self.state, State::Ready) {
            return Err(Denied);
        }
        self.state = State::Closed;
        let ack = self.submit()?;
        if !matches!(self.record.phase, Phase::Outcome) {
            self.state = State::AwaitingAck;
        }
        if ack.await.is_err() {
            self.state = State::Closed;
            return Err(Denied);
        }
        if matches!(self.state, State::AwaitingAck) {
            self.state = State::Ready;
        }
        Ok(())
    }

    fn set(&mut self, event: Event) {
        self.record.timestamp_ms = now();
        (self.record.phase, self.record.outcome, self.record.reason) = match event {
            Event::Verified => (Phase::Verified, None, None),
            Event::Lookup(Ok(())) => (Phase::TargetLookup, Some(Outcome::Fill), None),
            Event::Lookup(Err(reason)) => {
                (Phase::TargetLookup, Some(Outcome::Denied), Some(reason))
            }
            Event::Models => (Phase::Models, None, None),
            Event::Success => (Phase::Outcome, Some(Outcome::Success), None),
            Event::Stopped(stop) => {
                let (outcome, reason) = match stop {
                    Stop::Denied(reason) => (Outcome::Denied, reason),
                    Stop::Timeout => (Outcome::Timeout, Reason::Deadline),
                    Stop::Failed(reason) => (Outcome::Failed, reason),
                    Stop::Cancelled => (Outcome::Cancelled, Reason::Cancelled),
                };
                (Phase::Outcome, Some(outcome), Some(reason))
            }
        };
    }

    async fn record(&mut self, event: Event) -> Result<(), Denied> {
        self.set(event);
        self.commit().await
    }

    pub(crate) async fn verified(&mut self, target: &Principal, role: &str) -> Result<(), Denied> {
        if !matches!(self.record.phase, Phase::Intent)
            || target.issuer() != self.record.operator.issuer
            || target.subject() != self.record.requested_target
            || !Principal::valid_part(role)
        {
            self.record(Event::Stopped(Stop::Denied(Reason::Issuer)))
                .await?;
            return Err(Denied);
        }
        self.record.target = Some(subject(target));
        self.record.target_role = Some(role.into());
        self.record(Event::Verified).await
    }

    pub(crate) async fn lookup(&mut self, decision: Result<(), Reason>) -> Result<(), Denied> {
        if !matches!(self.record.phase, Phase::Verified) {
            self.record(Event::Stopped(Stop::Denied(Reason::Policy)))
                .await?;
            return Err(Denied);
        }
        self.record(Event::Lookup(decision)).await
    }

    /// Only the dispatch closure can construct a reply. Keep it private until
    /// the terminal append has also been acknowledged.
    pub(crate) async fn dispatch<T, F: Future<Output = Result<T, Stop>>>(
        mut self,
        mut models: Vec<String>,
        read: Result<impl FnOnce() -> F, Stop>,
    ) -> Result<T, Denied> {
        let valid = match self.record.operation {
            Operation::GraphqlQuery => read.is_err() || !models.is_empty(),
            Operation::McpToolsList => models.is_empty(),
        };
        if self.record.target.is_none()
            || !matches!(self.record.outcome, Some(Outcome::Fill))
            || !valid
            || models.len() > 128
            || !models.iter().all(|tag| {
                tag.split_once(':').is_some_and(|(graph, name)| {
                    Principal::valid_part(graph)
                        && Principal::valid_part(name)
                        && !name.contains(':')
                })
            })
        {
            self.stop(Stop::Denied(Reason::Policy)).await?;
            return Err(Denied);
        }
        models.sort_unstable();
        models.dedup();
        let mut remaining = 8192usize;
        for name in &models {
            let bytes = serde_json::to_vec(name).map_err(|_| Denied)?.len() + 1;
            let Some(left) = remaining.checked_sub(bytes) else {
                self.stop(Stop::Denied(Reason::TooLarge)).await?;
                return Err(Denied);
            };
            remaining = left;
        }
        self.record.models = models;
        let read = match read {
            Ok(read) => read,
            Err(stop) => {
                self.stop(stop).await?;
                return Err(Denied);
            }
        };
        self.record(Event::Models).await?;
        match read().await {
            Ok(data) => {
                self.record(Event::Success).await?;
                Ok(data)
            }
            Err(stop) => {
                self.stop(stop).await?;
                Err(Denied)
            }
        }
    }

    pub(crate) async fn stop(mut self, stop: Stop) -> Result<(), Denied> {
        self.record(Event::Stopped(stop)).await
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if !matches!(self.state, State::Closed) {
            self.set(Event::Stopped(
                if tokio::time::Instant::now() >= self.deadline {
                    Stop::Timeout
                } else {
                    Stop::Cancelled
                },
            ));
            let _ = self.submit();
        }
    }
}

#[cfg(all(test, unix))]
mod tests;

// The refusal budget belongs to the process and its timer outlives a journal.
// Give each refusal test exclusive use through runtime shutdown.
#[cfg(all(test, unix))]
pub(crate) fn isolated_node(test: impl Future<Output = ()>) {
    static NODE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _exclusive = NODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}
