//! Independent preview resolvers. Only the operator writes access records.
use super::{Denied, EntitlementResolver, Lookup, Provider, Variables, cache::Cache};
use crate::{
    issuer_lookup::VerifiedIdentity,
    write_journal::access::preview::{Denied as Refused, Journal, Reason, Request, Stop},
};

#[cfg(all(unix, any(test, feature = "private-preview")))]
use crate::write_journal::access::preview::Operation;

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

pub struct Generation {
    #[cfg(all(unix, feature = "private-preview"))]
    reads: Option<read::Reads>,
    auth: super::ResolvedAuthConfig,
    digest: String,
    target: Target,
    api: Option<mokeql_metadata::entitlements::Api>,
}

impl Generation {
    pub(super) fn bind(
        auth: &super::ResolvedAuthConfig,
        metadata: &metadata_resolve::Metadata,
        mut provider: Provider,
        directory: &std::path::Path,
        generation: u64,
        (digest, grants): (String, super::Grants),
    ) -> anyhow::Result<Self> {
        let issuer = auth.entitlement_issuer().map_err(anyhow::Error::msg)?;
        let target = Target::bind(&provider, metadata, issuer, &grants, generation)?;
        // Same reviewed bytes and access writer, independent flights and no storage.
        provider.cache_bytes = 0;
        let (auth, _) = super::EngineState::bind_source(
            auth.verification_policy(),
            &provider,
            metadata,
            directory,
            generation,
            Some(grants),
        )?;
        let api = match provider.source {
            super::Source::Api(api) => Some(api),
            _ => None,
        };
        Ok(Self {
            #[cfg(all(unix, feature = "private-preview"))]
            reads: None,
            auth,
            digest,
            target,
            api,
        })
    }

    pub(super) fn digest(&self) -> &str {
        &self.digest
    }
}

impl Target {
    pub(super) fn bind(
        provider: &Provider,
        metadata: &metadata_resolve::Metadata,
        issuer: String,
        grants: &super::Grants,
        generation: u64,
    ) -> anyhow::Result<Self> {
        use super::{Source, limits};
        let limits = limits(provider);
        Ok(match &provider.source {
            Source::File { .. } => Self::new(
                super::FileSource {
                    issuer,
                    users: grants.clone(),
                },
                provider,
                generation,
            )?,
            Source::Api(api) => Self::new(
                super::api::Endpoint::new(api, issuer, provider, limits)?,
                provider,
                generation,
            )?,
            Source::Model(model) => Self::new(
                super::model::Database::new(metadata, model, issuer, provider, limits)?,
                provider,
                generation,
            )?,
        })
    }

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
    pub(super) async fn run<T, V, R, F, O>(
        &self,
        journal: &Journal,
        request: Request<'_>,
        verify: impl FnOnce() -> V,
        plan: impl FnOnce(O, VerifiedIdentity, Variables) -> (Vec<String>, Result<R, Stop>),
    ) -> Result<T, Refused>
    where
        V: Future<Output = Result<(VerifiedIdentity, VerifiedIdentity, O), Stop>>,
        R: FnOnce() -> F,
        F: Future<Output = Result<T, Stop>>,
    {
        let mut attempt = journal.begin(&request).await?;
        if request.metadata_version != self.generation {
            attempt.stop(Stop::Denied(Reason::Reload)).await?;
            return Err(Refused);
        }
        let (target, session) = match verify().await {
            Ok((operator, target, session))
                if operator.principal == *request.operator && operator.tenant == target.tenant =>
            {
                (target, session)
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
        let (models, read) = plan(session, target, values);
        attempt.dispatch(models, read).await
    }
}

#[cfg(all(unix, feature = "private-preview"))]
async fn bounded_reply(mut response: reqwest::Response, bound: usize) -> Result<Vec<u8>, Stop> {
    if response.status() != reqwest::StatusCode::OK {
        return Err(Stop::Failed(Reason::Read));
    }
    let mut bytes = vec![];
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Stop::Failed(Reason::Read))?
    {
        if chunk.len() > bound - bytes.len() {
            return Err(Stop::Denied(Reason::TooLarge));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(all(unix, feature = "private-preview"))]
mod cli;
#[cfg(all(unix, any(test, feature = "private-preview")))]
mod deployment;
#[cfg(all(unix, any(test, feature = "private-preview")))]
mod gateway;
#[cfg(all(unix, any(test, feature = "private-preview")))]
mod operator;
#[cfg(all(unix, feature = "private-preview"))]
mod read;
#[cfg(all(unix, feature = "private-preview"))]
pub use cli::Args;
#[cfg(all(unix, any(test, feature = "private-preview")))]
mod transport;
#[cfg(all(test, unix))]
mod transport_tests;
#[cfg(all(unix, any(test, feature = "private-preview")))]
pub use deployment::Listener;
