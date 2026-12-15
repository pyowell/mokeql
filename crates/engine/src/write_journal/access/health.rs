//! Admission and telemetry for one locked pair. Hold the mutex only for
//! bookkeeping and nonblocking sends, never for a file operation or a wait.
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    time::{Duration, Instant},
};

const FIRST_RETRY: Duration = Duration::from_millis(100);
const MAX_RETRY: Duration = Duration::from_secs(30);
const PER_PRINCIPAL: usize = 16;

pub(super) type Caller = Option<(String, String)>;

pub(super) enum Work {
    Expired,
    Append,
    Recover,
}

#[derive(Clone, Copy)]
pub(super) enum Failure {
    Validation,
    Timeout,
    Write,
}

struct Retry {
    delay: Duration,
    // None while the one trial append is outstanding.
    after: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Health {
    pub(super) tail_repairs: u64,
    #[cfg(test)]
    pub(super) chain_valid: Option<bool>,
    #[cfg(test)]
    clock: Option<Instant>,
    kind: super::Kind,
    epoch: u64,
    retry: Option<Retry>,
    needs_scan: bool,
    pending: HashMap<Caller, usize>,
    transitions: BTreeMap<&'static str, u64>,
    denials: BTreeMap<&'static str, u64>,
}

impl Health {
    pub(super) fn new(kind: super::Kind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    // The frozen clock belongs to a single writer in failure-injection tests.
    #[cfg_attr(not(test), expect(clippy::unused_self))]
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = self.clock {
            return clock;
        }
        Instant::now()
    }

    #[cfg(test)]
    pub(super) fn advance(&mut self, millis: u64) {
        self.clock = Some(self.now() + Duration::from_millis(millis));
    }
    pub(super) fn admit(&mut self, caller: &Caller) -> Result<u64, &'static str> {
        if self
            .retry
            .as_ref()
            .is_some_and(|retry| retry.after.is_none_or(|after| self.now() < after))
        {
            return Err("backoff");
        }
        let count = self.pending.entry(caller.clone()).or_default();
        if *count >= PER_PRINCIPAL {
            return Err("principal_cap");
        }
        *count += 1;
        Ok(self.epoch)
    }

    pub(super) fn queued(&mut self) {
        if let Some(retry) = &mut self.retry {
            retry.after = None;
        }
    }

    pub(super) fn release(&mut self, caller: &Caller) {
        let count = self.pending.get_mut(caller).unwrap();
        *count -= 1;
        if *count == 0 {
            self.pending.remove(caller);
        }
    }

    pub(super) fn current(&self, epoch: u64) -> bool {
        self.epoch == epoch
    }

    // A timeout alone leaves the files in the writer's hands. Rescan after
    // an I/O or validation failure, even if the caller has already timed out.
    pub(super) fn start(&mut self, epoch: u64) -> Work {
        if !self.current(epoch) {
            Work::Expired
        } else if std::mem::take(&mut self.needs_scan) {
            Work::Recover
        } else {
            Work::Append
        }
    }

    pub(super) fn finish(
        &mut self,
        caller: &Caller,
        epoch: u64,
        written: bool,
    ) -> Result<(), &'static str> {
        self.release(caller);
        self.needs_scan |= !written;
        if !self.current(epoch) {
            return Err("backoff");
        }
        if !written {
            self.fail(Failure::Write);
            return Err("write");
        }
        if self.retry.take().is_some() {
            *self.transitions.entry("verified").or_default() += 1;
            super::warn(
                self.kind.signals().source,
                "healthy, verified append recovered",
            );
        }
        Ok(())
    }

    pub(super) fn unhealthy(&self) -> bool {
        self.retry.is_some()
    }

    pub(super) fn fail(&mut self, failure: Failure) {
        let reason = match failure {
            Failure::Validation => {
                self.needs_scan = true;
                "validation"
            }
            Failure::Write => "write",
            Failure::Timeout => "timeout",
        };
        self.epoch += 1;
        let delay = if let Some(retry) = &self.retry {
            (retry.delay * 2).min(MAX_RETRY)
        } else {
            *self.transitions.entry(reason).or_default() += 1;
            super::warn(self.kind.signals().source, "unhealthy, denying requests");
            FIRST_RETRY
        };
        self.retry = Some(Retry {
            delay,
            after: Some(self.now() + delay),
        });
    }

    // A validated reload may expedite the trial but cannot acknowledge it.
    pub(super) fn expedite(&mut self) {
        let now = self.now();
        if let Some(retry) = &mut self.retry
            && retry.after.is_some()
        {
            retry.after = Some(now);
        }
    }

    pub(super) fn deny(&mut self, reason: &'static str) -> std::io::Error {
        *self.denials.entry(reason).or_default() += 1;
        std::io::ErrorKind::Other.into()
    }

    pub(super) fn write_metrics(&self, out: &mut String) {
        let prefix = self.kind.signals().prefix;
        if self.tail_repairs > 0 {
            writeln!(out, "# TYPE {prefix}_tail_repairs_total counter").unwrap();
            writeln!(out, "{prefix}_tail_repairs_total {}", self.tail_repairs).unwrap();
        }
        writeln!(out, "# TYPE {prefix}_state gauge").unwrap();
        for (state, active) in [
            ("healthy", !self.unhealthy()),
            ("unhealthy", self.unhealthy()),
        ] {
            writeln!(
                out,
                "{prefix}_state{{state=\"{state}\"}} {}",
                u8::from(active)
            )
            .unwrap();
        }
        writeln!(out, "# TYPE {prefix}_transitions_total counter").unwrap();
        for (reason, count) in &self.transitions {
            let state = if *reason == "verified" {
                "healthy"
            } else {
                "unhealthy"
            };
            writeln!(
                out,
                "{prefix}_transitions_total{{state=\"{state}\",reason=\"{reason}\"}} {count}"
            )
            .unwrap();
        }
        writeln!(out, "# TYPE {prefix}_denials_total counter").unwrap();
        for (reason, count) in &self.denials {
            writeln!(out, "{prefix}_denials_total{{reason=\"{reason}\"}} {count}").unwrap();
        }
    }
}
