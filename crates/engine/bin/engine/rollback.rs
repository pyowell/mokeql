//! Start the emergency clock at the decision, including independent review.
//! Once observed, a wall-clock adjustment cannot buy extra time.
use engine::StartupError;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WINDOW: Duration = Duration::from_secs(5 * 60);

pub(super) struct Deadline {
    decision: SystemTime,
    expires: Instant,
}

fn expired() -> StartupError {
    StartupError::ReadSchema(anyhow::anyhow!("rollback deadline invalid or expired"))
}

impl Deadline {
    pub(super) fn new(decision_ms: u64) -> Result<Self, StartupError> {
        let start = Instant::now();
        let decision = UNIX_EPOCH
            .checked_add(Duration::from_millis(decision_ms))
            .ok_or_else(expired)?;
        let elapsed = decision.elapsed().map_err(|_| expired())?;
        let remaining = WINDOW
            .checked_sub(elapsed)
            .filter(|d| !d.is_zero())
            .ok_or_else(expired)?;
        Ok(Self {
            decision,
            expires: start + remaining,
        })
    }

    pub(super) fn check(&self) -> Result<(), StartupError> {
        if Instant::now() >= self.expires
            || self.decision.elapsed().map_err(|_| expired())? >= WINDOW
        {
            return Err(expired());
        }
        Ok(())
    }
}
