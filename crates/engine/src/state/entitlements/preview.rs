//! Preview-only target resolution. The ordinary audited resolver remains
//! exclusively on the operator side of a preview.
use super::{Denied, EntitlementResolver, Lookup, Provider, Variables, cache::Cache};
use crate::{
    issuer_lookup::VerifiedIdentity,
    write_journal::access::preview::{Denied as Refused, Journal, Reason, Request, Stop},
};

// Bind only a fresh raw adapter. Neither the live cache nor the access
// observer implements this trait, even when accessAudit is configured.
pub(super) trait RawSource: EntitlementResolver + 'static {}
impl RawSource for super::FileSource {}
impl RawSource for super::model::Database {}
impl RawSource for super::api::Endpoint {}

pub(super) struct Target {
    resolver: Cache,
    generation: u64,
}

impl Target {
    pub(super) fn new(
        source: impl RawSource,
        provider: &Provider,
        generation: u64,
    ) -> Result<Self, Refused> {
        if source.audits_access() {
            return Err(Refused);
        }
        Ok(Self {
            resolver: Cache::for_preview(Box::new(source), provider),
            generation,
        })
    }

    pub(super) fn retire(&self) {
        self.resolver.retire();
    }

    /// G4 supplies the ordinary operator stage and both issuer checks.
    /// G5 supplies the two-plan model union and a deferred, buffered read.
    pub(super) async fn run<T, V, R, F>(
        &self,
        journal: &Journal,
        request: Request<'_>,
        verify: impl FnOnce() -> V,
        plan: impl FnOnce(VerifiedIdentity, Variables) -> (Vec<String>, Result<R, Stop>),
    ) -> Result<T, Refused>
    where
        V: Future<Output = Result<(VerifiedIdentity, VerifiedIdentity), Stop>>,
        R: FnOnce() -> F,
        F: Future<Output = Result<T, Stop>>,
    {
        let mut attempt = journal.begin(&request).await?;
        if request.metadata_version != self.generation {
            attempt.stop(Stop::Denied(Reason::Reload)).await?;
            return Err(Refused);
        }
        let target = match verify().await {
            Ok((operator, target))
                if operator.principal == *request.operator && operator.tenant == target.tenant =>
            {
                target
            }
            result => {
                attempt
                    .stop(result.err().unwrap_or(Stop::Denied(Reason::Issuer)))
                    .await?;
                return Err(Refused);
            }
        };
        attempt.verified(&target.principal, &target.role.0).await?;
        let result = self
            .resolver
            .resolve(Lookup {
                principal: &target.principal,
                marker: None,
                metadata_version: self.generation,
            })
            .await;
        let values = match result {
            Ok(values) => {
                attempt.lookup(Ok(())).await?;
                values
            }
            Err(error) => {
                let reason = match error {
                    Denied::TooLarge => Reason::TooLarge,
                    Denied::Invalid => Reason::Policy,
                    _ => Reason::Source,
                };
                attempt.lookup(Err(reason)).await?;
                attempt
                    .stop(if error == Denied::Timeout {
                        Stop::Timeout
                    } else {
                        Stop::Denied(reason)
                    })
                    .await?;
                return Err(Refused);
            }
        };
        // Preserve already-resolved dependencies even on a planning denial.
        let (models, read) = plan(target, values);
        attempt.dispatch(models, read).await
    }
}

#[cfg(all(test, unix))]
mod tests;
