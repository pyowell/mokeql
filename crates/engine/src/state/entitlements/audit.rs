//! Selected at bind time. The ordinary resolver doesn't construct an event.
use super::{
    Denied, EntitlementResolver, Lookup, Resolution, Variables,
    cache::{Cache, Event},
};
use crate::write_journal::access::{Journal, Outcome, Reason};
use std::sync::Arc;

pub(super) struct Audited {
    cache: Cache,
    journal: Arc<Journal>,
}

impl Audited {
    pub(super) fn new(
        cache: Cache,
        config: &mokeql_metadata::entitlements::AccessAudit,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            cache,
            journal: Journal::open(config)?,
        })
    }
}

impl EntitlementResolver for Audited {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async move {
            let principal = lookup.principal;
            let version = lookup.metadata_version;
            let mut event = None;
            let result = self.cache.observe(lookup, |e| event = Some(e)).await;
            let decision = match result.as_deref() {
                Ok(values) => Ok((
                    if matches!(event, Some(Event::Hit)) {
                        Outcome::Hit
                    } else {
                        Outcome::Fill
                    },
                    values,
                )),
                Err(error) => Err(match event {
                    Some(Event::Cap) => Reason::Cap,
                    Some(Event::Reload) => Reason::Reload,
                    Some(Event::Cancelled) => Reason::Cancelled,
                    _ => match error {
                        Denied::TooLarge => Reason::TooLarge,
                        Denied::Invalid => Reason::Policy,
                        _ => Reason::SourceFailure,
                    },
                }),
            };
            let record = self
                .journal
                .record(Some(principal), version, decision)
                .map_err(|_| Denied::Unavailable)?;
            if result.is_ok() {
                crate::routes::access::resolved(self.journal.clone(), record)
                    .await
                    .map_err(|_| Denied::Unavailable)?;
            } else {
                let _ = self.journal.append(record, Vec::new()).await;
            }
            result.map(Arc::unwrap_or_clone)
        })
    }

    fn audits_access(&self) -> bool {
        true
    }

    fn missing_principal(
        &self,
        version: u64,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>>> {
        Some(Box::pin(async move {
            // Already denied, including if the audit itself fails.
            let decision: Result<(Outcome, &Variables), _> = Err(Reason::Policy);
            if let Ok(record) = self.journal.record(None, version, decision) {
                let _ = self.journal.append(record, Vec::new()).await;
            }
        }))
    }

    fn retire(&self) {
        self.cache.retire();
    }
    fn write_metrics(&self, out: &mut String) {
        self.cache.write_metrics(out);
        self.journal.write_metrics(out);
    }
}
