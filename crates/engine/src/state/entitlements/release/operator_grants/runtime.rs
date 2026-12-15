//! A single publisher independent of metadata generations.
use super::{Frontend, Policy, Principal, Review, literal, now_ms, publication, subject};
use std::path::Path;
use tokio::sync::watch;
use tokio::time::{Duration, Instant};

pub(crate) struct OperatorGrants {
    issuer: String,
    tenant: String,
    last: Option<Publication>,
    active: watch::Sender<bool>,
}

struct Publication {
    policy: Policy,
    at: Instant,
    utc_ms: u64,
}

impl OperatorGrants {
    pub(crate) fn new(issuer: &str, expected_tenant: &str) -> Review<Self> {
        if !literal(issuer) || !literal(expected_tenant) {
            return Err("grant binding");
        }
        Ok(Self {
            issuer: issuer.to_owned(),
            tenant: expected_tenant.to_owned(),
            last: None,
            active: watch::Sender::new(false),
        })
    }

    /// The protected deployment channel supplies both the reviewer's verified
    /// identity and the independent pin. Neither can come from the grant file.
    pub(crate) fn reload(&mut self, path: &Path, pin: &Path, reviewer: &Principal) -> Review<()> {
        self.active.send_replace(false);
        if reviewer.issuer() != self.issuer || !subject(reviewer.subject()) {
            return Err("grant approval");
        }
        let expected = super::regular_file(pin)
            .and_then(publication::read_pin)
            .map_err(|_| "grant approval")?;
        let candidate = Policy::candidate(path, self.last.as_ref().map(|last| &last.policy))?;
        if expected != candidate.digest
            || candidate.grants.values().any(|grant| {
                grant.operator.matches(reviewer)
                    || grant.operator.issuer != self.issuer
                    || grant.tenant != self.tenant
            })
        {
            return Err("grant approval");
        }
        self.last = Some(Publication {
            policy: candidate,
            at: Instant::now(),
            utc_ms: now_ms()?,
        });
        self.active.send_replace(true);
        Ok(())
    }

    pub(crate) fn begin(
        &self,
        operator: &Principal,
        frontend: Frontend,
        target: &str,
    ) -> Review<Attempt> {
        let published = self
            .last
            .as_ref()
            .filter(|_| *self.active.borrow())
            .ok_or("preview denied")?;
        let policy = &published.policy;
        let grant = policy
            .grants
            .values()
            .find(|grant| {
                grant.operator.matches(operator)
                    && grant.frontend == frontend
                    && grant.targets.iter().any(|subject| subject == target)
            })
            .ok_or("preview denied")?;
        // A backward wall-clock adjustment cannot extend an existing grant.
        let ttl = grant.expires_at_ms.saturating_sub(published.utc_ms);
        let deadline = published
            .at
            .checked_add(Duration::from_millis(ttl))
            .ok_or("preview denied")?;
        let attempt = Attempt {
            deadline,
            active: self.active.subscribe(),
            evidence: Evidence {
                id: grant.id.clone(),
                digest: policy.digest.clone(),
                ticket: grant.ticket.clone(),
                tenant: grant.tenant.clone(),
                expires_at_ms: grant.expires_at_ms,
            },
        };
        attempt.check_expiry()?;
        Ok(attempt)
    }
}

impl Drop for OperatorGrants {
    fn drop(&mut self) {
        self.active.send_replace(false);
    }
}

/// Private attempt record input. Never format this as a diagnostic.
pub(crate) struct Evidence {
    pub(crate) id: String,
    pub(crate) digest: String,
    pub(crate) ticket: String,
    pub(crate) tenant: String,
    pub(crate) expires_at_ms: u64,
}

pub(crate) struct Attempt {
    deadline: Instant,
    evidence: Evidence,
    active: watch::Receiver<bool>,
}

impl Attempt {
    fn check_expiry(&self) -> Review<()> {
        if Instant::now() >= self.deadline || now_ms()? >= self.evidence.expires_at_ms {
            return Err("preview denied");
        }
        Ok(())
    }

    pub(crate) fn evidence(&self) -> &Evidence {
        &self.evidence
    }

    /// Race against each pending operation. Never advance the attempt's
    /// own receiver, even if the original file is later reapproved.
    pub(crate) async fn cancelled(&self) {
        let mut active = self.active.clone();
        tokio::select! {
            _ = active.changed() => (),
            () = tokio::time::sleep_until(self.deadline) => (),
        }
    }

    /// The borrow holds the publication read lock through the synchronous
    /// handoff. Never perform I/O, wait or re-enter the publisher here.
    pub(crate) fn dispatch<T>(&self, handoff: impl FnOnce() -> T) -> Review<T> {
        let active = self.active.borrow();
        if !*active || active.has_changed() {
            return Err("preview denied");
        }
        self.check_expiry()?;
        Ok(handoff())
    }

    pub(crate) fn release<T>(self, handoff: impl FnOnce() -> T) -> Review<T> {
        self.dispatch(handoff)
    }
}
