//! Selected at bind time. The ordinary resolver doesn't construct an event.
use super::{
    Denied, EntitlementResolver, Lookup, Resolution, Variables,
    cache::{Cache, Event},
};
use crate::write_journal::access::{Journal, Outcome, Reason};
use std::sync::Arc;

pub(super) struct Audited<R = Cache> {
    cache: R,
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

pub(super) trait Observed: EntitlementResolver {
    const PRIVATE: bool = false;
    fn observe(
        &self,
        lookup: Lookup<'_>,
        event: &mut Option<Event>,
    ) -> impl Future<Output = Result<Arc<Variables>, Denied>> + Send;
    fn file(&self) -> Option<super::cache::Direct> {
        None
    }
}

impl Observed for Cache {
    fn file(&self) -> Option<super::cache::Direct> {
        self.file()
    }
    async fn observe(
        &self,
        lookup: Lookup<'_>,
        event: &mut Option<Event>,
    ) -> Result<Arc<Variables>, Denied> {
        self.observe(lookup, |e| *event = Some(e)).await
    }
}

impl Observed for super::cache::Direct {
    const PRIVATE: bool = true;
    async fn observe(
        &self,
        lookup: Lookup<'_>,
        _: &mut Option<Event>,
    ) -> Result<Arc<Variables>, Denied> {
        self.resolve(lookup).await.map(Arc::new)
    }
}

impl<R: Observed> EntitlementResolver for Audited<R> {
    fn working_sets(&self) -> Option<Box<dyn EntitlementResolver>> {
        Some(Box::new(Audited {
            cache: self.cache.file()?,
            journal: self.journal.clone(),
        }))
    }

    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async move {
            let principal = lookup.principal;
            let version = lookup.metadata_version;
            let mut event = None;
            let result = self.cache.observe(lookup, &mut event).await;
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
            let mut record = self
                .journal
                .record(Some(principal), version, decision)
                .map_err(|_| Denied::Unavailable)?;
            if R::PRIVATE {
                // The handler replaces this only after session selection
                // and handle authorization. Earlier denials keep no tags.
                crate::routes::access::mark_private_refusal(&mut record);
            }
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
            if let Ok(mut record) = self.journal.record(None, version, decision) {
                if R::PRIVATE {
                    crate::routes::access::mark_private_refusal(&mut record);
                }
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
