//! Offline review and explicit, uncached source probes. No server or route installation.
mod diff;
mod filters;
mod probes;
#[cfg(test)]
mod tests;

use super::{
    Denied, EngineState, EntitlementResolver, FileSource, Grants, Lookup, Provider, Source, authn,
    limits, target_names,
};
use authn::entitlements::{EntitlementStage, Resolution};
use mokeql_metadata::entitlements::AccessAudit;
use sha2::{Digest as _, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

type Review<T> = Result<T, &'static str>;

/// Inspect a permissions release without publishing it.
#[derive(clap::Parser)]
#[command(name = "release")]
pub enum Args {
    /// Compare releases offline. Does not load authentication or contact sources.
    Diff { base: PathBuf, candidate: PathBuf },
    /// Validate an independently reviewed candidate and probe its source.
    Validate {
        metadata: PathBuf,
        #[arg(long)]
        authn_config_path: PathBuf,
        /// Private JSON with designated test subjects and expected narrow rows.
        #[arg(long)]
        probes: PathBuf,
    },
}

impl Args {
    pub async fn run(&self) -> Review<String> {
        match self {
            Self::Diff { base, candidate } => {
                diff::compare(&Release::load(base)?, &Release::candidate(candidate)?).await
            }
            Self::Validate {
                metadata,
                authn_config_path,
                probes,
            } => {
                let mut release = Release::candidate(metadata)?;
                let report = release.validate(authn_config_path, probes).await?;
                Ok(format!("candidate sha256 {}\n{report}", release.digest))
            }
        }
    }
}

struct Release {
    metadata: Arc<metadata_resolve::Metadata>,
    catalog: mcp::Catalog,
    exclusions: Vec<String>,
    digest: String,
    flags: open_dds::flags::OpenDdFlags,
    provider: Option<Provider>,
    grants: Grants,
}

impl Release {
    fn candidate(path: &Path) -> Review<Self> {
        let release = Self::load(path)?;
        if release.grants.values().any(Result::is_err) {
            return Err("file oversized");
        }
        Ok(release)
    }

    fn load(path: &Path) -> Review<Self> {
        let input = fs::read_to_string(path).map_err(|_| "metadata unreadable")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("metadata path")?;
        let (metadata, mut extensions) =
            mokeql_metadata::parse(&input).map_err(|_| "metadata malformed")?;
        let flags = metadata.get_flags().into_owned();
        let (resolved, _) = metadata_resolve::resolve(
            metadata,
            &metadata_resolve::configuration::Configuration::default(),
        )
        .map_err(|_| "metadata invalid")?;
        let provider = extensions.provider.take();
        let settings = extensions
            .resolve(&resolved)
            .map_err(|_| "settings invalid")?;
        let metadata = Arc::new(resolved);
        graphql_schema::GDS {
            metadata: metadata.clone(),
        }
        .build_schema()
        .map_err(|_| "schema invalid")?;
        jsonapi::Catalog::new(&metadata);
        let exclusions = diff::exclusions(&metadata, &settings);
        let catalog = EngineState::build_mcp_catalog(&metadata, settings, false);

        // Hash exactly the buffers passed to the two engine parsers, never a second read.
        let mut files = BTreeMap::from([(name, input.as_bytes())]);
        let mut grants = Grants::new();
        let bytes;
        if let Some(provider) = &provider
            && let Source::File { path: relative } = &provider.source
        {
            bytes = FileSource::read(path.parent().ok_or("metadata path")?, relative)
                .map_err(|_| "file unreadable")?;
            if files.insert(relative, &bytes).is_some() {
                return Err("duplicate release path");
            }
            grants = FileSource::index(&bytes, &provider.mapping, limits(provider))
                .map_err(|_| "file malformed")?;
        }
        let mut hash = Sha256::new();
        for (name, bytes) in files {
            for part in [name.as_bytes(), bytes] {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part);
            }
        }
        Ok(Self {
            catalog,
            exclusions,
            metadata,
            digest: format!("{:x}", hash.finalize()),
            flags,
            provider,
            grants,
        })
    }

    async fn validate(&mut self, auth_path: &Path, probes: &Path) -> Review<String> {
        let raw = fs::read_to_string(auth_path).map_err(|_| "auth unreadable")?;
        let config = authn::parse_auth_config(&raw).map_err(|_| "auth malformed")?;
        let (auth, _) =
            authn::resolve_auth_config(config, &self.flags).map_err(|_| "auth invalid")?;
        let provider = self.provider.as_ref().ok_or("provider missing")?;
        filters::validate(&self.metadata, provider)?;
        let issuer = auth.entitlement_issuer().map_err(|_| "issuer invalid")?;
        let names = target_names(provider);
        let stage = EntitlementStage::new(1, names.iter().map(String::as_str), ValidateOnly)
            .map_err(|_| "target invalid")?;
        auth.with_entitlements(stage)
            .map_err(|_| "target or auth invalid")?;
        if let Some(config) = &provider.access_audit {
            isolated_audit(config).map_err(|_| "audit invalid")?;
        }
        let probes = probes::Cases::load(probes, &issuer, provider, &self.metadata)?;
        let kind = match &provider.source {
            Source::File { .. } => {
                let file = FileSource {
                    issuer,
                    users: std::mem::take(&mut self.grants),
                };
                probes.file(&file).await?;
                "file"
            }
            Source::Model(binding) => {
                let db = super::model::Database::new(
                    &self.metadata,
                    binding,
                    issuer,
                    provider,
                    limits(provider),
                )
                .map_err(|_| "model invalid")?;
                probes.model(&db).await?;
                "model"
            }
            Source::Api(binding) => {
                let endpoint =
                    super::api::Endpoint::new(binding, issuer, provider, limits(provider))
                        .map_err(|_| "api invalid")?;
                probes.api(&endpoint).await?;
                "api"
            }
        };
        Ok(format!("{kind} narrow={} empty=1 missing=1", probes.rows))
    }
}

// Run the auth policy checks before binding credentials. Never install this stage.
struct ValidateOnly;
impl EntitlementResolver for ValidateOnly {
    fn resolve<'a>(&'a self, _: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async { Err(Denied::Invalid) })
    }
}

fn isolated_audit(config: &AccessAudit) -> anyhow::Result<()> {
    for path in [&config.journal, &config.checkpoint] {
        anyhow::ensure!(
            path.is_absolute()
                && path.file_name().is_some()
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "invalid audit path"
        );
    }
    anyhow::ensure!(config.journal != config.checkpoint, "duplicate audit path");
    let journal = tempfile::NamedTempFile::new()?;
    let checkpoint = tempfile::NamedTempFile::new()?;
    crate::write_journal::access::Journal::open(&AccessAudit {
        journal: journal.path().into(),
        checkpoint: checkpoint.path().into(),
    })?;
    Ok(())
}
