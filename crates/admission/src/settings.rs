//! L, Q and W as operator settings (ADR 0020, section 7 and open question
//! 5): their defaults and how each is read. The engine binary takes them as
//! flags and environment variables (`engine::AdmissionSettings`); their names
//! are provisional until Paul names operator settings
//! (`docs/adr/0020/as-built/173-admission-tuning.md`). A value the node
//! cannot run with is rejected at start, with a message saying why.

use std::num::{NonZeroU64, NonZeroUsize};
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::Limits;

/// L when none is set: requests in flight per node. Section 7's proposal,
/// kept: #173's run over L = 64 to 256 found no L that holds spec 02 H4 (d)
/// on one node, and a smaller L cost goodput, so the choice is Paul's
/// (`173-admission-tuning.md`).
pub const DEFAULT_IN_FLIGHT: NonZeroUsize = NonZeroUsize::new(256).unwrap();
/// Q when none is set: section 7's proposal, a burst of about 100 ms at the
/// floor rate.
pub const DEFAULT_QUEUE: NonZeroUsize = NonZeroUsize::new(512).unwrap();
/// W when none is set, in milliseconds: section 7's proposal, the bound
/// spec 02 H4 (d) adds to single-user p99.
pub const DEFAULT_WAIT_MS: NonZeroU64 = NonZeroU64::new(10).unwrap();

/// The defaults, as [`Limits`].
pub const DEFAULT_LIMITS: Limits = Limits {
    in_flight: DEFAULT_IN_FLIGHT.get(),
    queue: DEFAULT_QUEUE.get(),
    wait: Duration::from_millis(DEFAULT_WAIT_MS.get()),
};

impl Limits {
    /// The limits of the three settings, each already read by its parser
    /// below.
    pub const fn of(in_flight: NonZeroUsize, queue: NonZeroUsize, wait_ms: NonZeroU64) -> Self {
        Self {
            in_flight: in_flight.get(),
            queue: queue.get(),
            wait: Duration::from_millis(wait_ms.get()),
        }
    }
}

/// Reads L: a whole number of requests, at least 1 and at most what the
/// permits' semaphore can hold.
pub fn parse_in_flight(text: &str) -> Result<NonZeroUsize, String> {
    let n = whole(text, "requests in flight")?;
    if n > Semaphore::MAX_PERMITS {
        return Err(format!(
            "{n} requests in flight is more than the node can count; set at most {}",
            Semaphore::MAX_PERMITS
        ));
    }
    NonZeroUsize::new(n).ok_or_else(|| {
        format!(
            "0 is not allowed: no request could ever be admitted. Set the most requests the \
             node serves at once, at least 1 (default {DEFAULT_IN_FLIGHT})"
        )
    })
}

/// Reads Q: a whole number of waiting requests, at least 1.
pub fn parse_queue(text: &str) -> Result<NonZeroUsize, String> {
    NonZeroUsize::new(whole(text, "waiting requests")?).ok_or_else(|| {
        format!(
            "0 is not allowed: it does not mean unlimited. Set the most requests that may wait \
             for admission at once, at least 1 (default {DEFAULT_QUEUE})"
        )
    })
}

/// Reads W: a whole number of milliseconds, at least 1.
pub fn parse_wait_ms(text: &str) -> Result<NonZeroU64, String> {
    NonZeroU64::new(whole(text, "milliseconds")?).ok_or_else(|| {
        format!(
            "0 is not allowed: a request that may not wait is shed whenever the node is full, \
             and the queue is never used. Set the longest a request waits for admission, in \
             milliseconds, at least 1 (default {DEFAULT_WAIT_MS})"
        )
    })
}

fn whole<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, String> {
    text.trim()
        .parse()
        .map_err(|_| format!("`{text}` is not a whole number of {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_limits_of_the_engine() {
        assert_eq!(DEFAULT_LIMITS, crate::LIMITS);
        assert_eq!(
            Limits::of(DEFAULT_IN_FLIGHT, DEFAULT_QUEUE, DEFAULT_WAIT_MS),
            DEFAULT_LIMITS
        );
        // Q and W stay at section 7's proposal.
        assert_eq!(DEFAULT_LIMITS.queue, 512);
        assert_eq!(DEFAULT_LIMITS.wait, Duration::from_millis(10));
    }

    #[test]
    fn a_whole_number_of_at_least_one_is_read() {
        assert_eq!(parse_in_flight("96").map(NonZeroUsize::get), Ok(96));
        assert_eq!(parse_in_flight(" 1 ").map(NonZeroUsize::get), Ok(1));
        assert_eq!(parse_queue("512"), Ok(DEFAULT_QUEUE));
        assert_eq!(parse_wait_ms("10"), Ok(DEFAULT_WAIT_MS));
        assert_eq!(parse_wait_ms("250").map(NonZeroU64::get), Ok(250));
        assert_eq!(
            Limits::of(
                parse_in_flight("64").unwrap(),
                parse_queue("128").unwrap(),
                parse_wait_ms("5").unwrap()
            ),
            Limits {
                in_flight: 64,
                queue: 128,
                wait: Duration::from_millis(5)
            }
        );
    }

    #[test]
    fn zero_is_rejected_with_the_reason() {
        let l = parse_in_flight("0").unwrap_err();
        assert!(l.contains("no request could ever be admitted"), "{l}");
        let q = parse_queue("0").unwrap_err();
        assert!(q.contains("does not mean unlimited"), "{q}");
        let w = parse_wait_ms("0").unwrap_err();
        assert!(w.contains("0 is not allowed"), "{w}");
    }

    #[test]
    fn what_is_not_a_whole_number_is_rejected() {
        for text in ["-1", "many", "1.5", "10ms", ""] {
            assert!(parse_in_flight(text).is_err(), "{text}");
            assert!(parse_queue(text).is_err(), "{text}");
            assert!(parse_wait_ms(text).is_err(), "{text}");
        }
    }

    #[test]
    fn more_permits_than_the_semaphore_holds_are_rejected() {
        let max = Semaphore::MAX_PERMITS;
        assert_eq!(
            parse_in_flight(&max.to_string()).map(NonZeroUsize::get),
            Ok(max)
        );
        let over = parse_in_flight(&(max + 1).to_string()).unwrap_err();
        assert!(over.contains("more than the node can count"), "{over}");
    }
}
