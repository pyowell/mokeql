//! One atomic swap closes a window, even under concurrent refusals. Only
//! individual records and the timer touch the writer or allocate.
use super::{Denied, Journal, Principal, Subject, Writer, now, subject};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use tokio::time::{Duration, Instant, sleep_until};
use uuid::Uuid;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Early {
    MissingGrant,
    Throttled,
    Policy,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Line {
    timestamp_ms: u64,
    #[serde(flatten)]
    event: Event,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Refusal {
        attempt: Uuid,
        reason: Early,
        operator: Option<Subject>,
        operator_role: Option<String>,
        requested_target: Option<String>,
    },
    RefusalSummary {
        missing_grant: u64,
        throttled: u64,
        policy: u64,
    },
}

const PERIOD: Duration = Duration::from_secs(60);
const BITS: u32 = 20;
const COUNT: u64 = (1 << BITS) - 1;
const MISSING_GRANT: u32 = 4;
const THROTTLED: u32 = MISSING_GRANT + BITS;
const POLICY: u32 = THROTTLED + BITS;

// The low four bits count individual lines. Three saturating 20-bit
// counters hold the excess by reason. No identifier reaches the counters.
pub(super) struct Window {
    counts: AtomicU64,
    writer: Arc<Writer>,
}

impl Window {
    fn shared(writer: &Arc<Writer>) -> Arc<Self> {
        // Only the first refusal on each journal takes this lock. Keep the
        // same budget across generations and overlapping journal handles.
        static NODE: Mutex<Weak<Window>> = Mutex::new(Weak::new());
        let mut node = NODE.lock().unwrap();
        if let Some(active) = node.upgrade() {
            return active;
        }
        let window = Arc::new(Self {
            counts: AtomicU64::new(0),
            writer: writer.clone(),
        });
        *node = Arc::downgrade(&window);
        let mut active = window.clone();
        let mut end = Instant::now() + PERIOD;
        tokio::spawn(async move {
            loop {
                sleep_until(end).await;
                let summary = active.close();
                end = Instant::now() + PERIOD;
                if let Some(event) = summary {
                    let _ = append(&active.writer, event).await;
                }
                // Retain the budget and its sink through the whole window
                // even when a reload briefly leaves no journal handles.
                match Arc::try_unwrap(active) {
                    Ok(_) => return,
                    Err(shared) => active = shared,
                }
            }
        });
        window
    }

    fn individual(&self, reason: Early) -> bool {
        let shift = match reason {
            Early::MissingGrant => MISSING_GRANT,
            Early::Throttled => THROTTLED,
            Early::Policy => POLICY,
        };
        let old = self.counts.fetch_update(Relaxed, Relaxed, |word| {
            if word & 15 < 10 {
                Some(word + 1)
            } else if (word >> shift) & COUNT == COUNT {
                None
            } else {
                Some(word + (1 << shift))
            }
        });
        matches!(old, Ok(word) if word & 15 < 10)
    }

    fn close(&self) -> Option<Event> {
        let word = self.counts.swap(0, Relaxed);
        (word >> MISSING_GRANT != 0).then_some(Event::RefusalSummary {
            missing_grant: (word >> MISSING_GRANT) & COUNT,
            throttled: (word >> THROTTLED) & COUNT,
            policy: word >> POLICY,
        })
    }
}

async fn append(writer: &Writer, event: Event) -> Result<(), Denied> {
    let line = serde_json::to_vec(&Line {
        timestamp_ms: now(),
        event,
    })
    .map_err(|_| Denied)?;
    // All early records use the same 16-slot bucket. Admitted attempts
    // use their operator's bucket and the remaining writer capacity.
    writer
        .enqueue(line, None)
        .map_err(|_| Denied)?
        .await
        .map_err(|_| Denied)
}

impl Journal {
    /// Pre-intent only. An unauthenticated caller cannot supply an identity.
    pub(crate) async fn refuse(
        &self,
        reason: Early,
        operator: Option<(&Principal, &str)>,
        target: Option<&str>,
    ) -> Result<(), Denied> {
        let window = self.refusals.get_or_init(|| Window::shared(&self.writer));
        if !window.individual(reason) {
            return Ok(());
        }
        append(
            &self.writer,
            Event::Refusal {
                attempt: Uuid::new_v4(),
                reason,
                operator: operator.map(|(p, _)| subject(p)),
                operator_role: operator
                    .and_then(|(_, role)| Principal::valid_part(role).then(|| role.into())),
                requested_target: operator
                    .and(target)
                    .filter(|s| Principal::valid_part(s))
                    .map(str::to_owned),
            },
        )
        .await
    }
}
