//! The CLI and both publication paths digest and index the same buffers.
use super::{FileSource, Grants, Provider, Review, Source, limits};
use crate::state::{ResolvedAuthConfig, preview::Generation};
use sha2::{Digest as _, Sha256};
use std::{collections::BTreeMap, fs::File, io::Read as _, path::Path};

pub(super) fn review(
    path: &Path,
    input: &str,
    provider: Option<&Provider>,
) -> Review<(String, Grants)> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("metadata path")?;
    // Hash exactly the buffers passed to the two engine parsers, never a second read.
    let mut files = BTreeMap::from([(name, input.as_bytes())]);
    let mut grants = Grants::new();
    let bytes;
    if let Some(provider) = provider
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
    Ok((digest(files), grants))
}

pub(super) fn digest(files: BTreeMap<&str, &[u8]>) -> String {
    let mut hash = Sha256::new();
    for (name, bytes) in files {
        for part in [name.as_bytes(), bytes] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
    }
    format!("{:x}", hash.finalize())
}

/// Only a configured approval file opts into review enforcement.
pub struct Publication<'a> {
    directory: &'a Path,
    approval: Option<(&'a Path, &'a Path)>,
    probes: Option<&'a Path>,
    preview: Option<&'a mut Option<Generation>>,
}

impl<'a> From<&'a Path> for Publication<'a> {
    fn from(directory: &'a Path) -> Self {
        Self {
            directory,
            approval: None,
            probes: None,
            preview: None,
        }
    }
}

impl<'a> Publication<'a> {
    pub fn new(metadata: &'a Path, approval: Option<&'a Path>) -> Self {
        Self {
            directory: metadata.parent().unwrap_or_else(|| Path::new(".")),
            approval: approval.map(|pin| (metadata, pin)),
            probes: None,
            preview: None,
        }
    }

    /// HTTP preview only. A missing provider or approval never supplies a generation.
    pub fn capture(mut self, slot: &'a mut Option<Generation>) -> Self {
        *slot = None;
        self.preview = Some(slot);
        self
    }

    /// Emergency restart only. Requires the multi-threaded server runtime.
    pub fn rollback(mut self, probes: &'a Path) -> Self {
        self.probes = Some(probes);
        self
    }

    pub fn parse(
        self,
        input: &str,
    ) -> anyhow::Result<(
        open_dds::Metadata,
        mokeql_metadata::Extensions,
        Option<Binding<'a>>,
    )> {
        let (metadata, mut extensions) = mokeql_metadata::parse(input).map_err(|error| {
            if self.approval.is_some() {
                anyhow::anyhow!("release approval")
            } else {
                error
            }
        })?;
        let provider = extensions.provider.take();
        let reviewed = if let Some((path, pin)) = self.approval {
            Some(
                approved(path, input, provider.as_ref(), pin)
                    .map_err(|_| anyhow::anyhow!("release approval"))?,
            )
        } else {
            None
        };
        anyhow::ensure!(
            self.probes.is_none() || (reviewed.is_some() && provider.is_some()),
            "rollback requires an approved provider"
        );
        Ok((
            metadata,
            extensions,
            provider.map(|provider| Binding {
                provider,
                reviewed,
                preview: self.preview,
                directory: self.directory,
                probes: self.probes,
            }),
        ))
    }
}

pub(super) fn read_pin(file: File) -> std::io::Result<String> {
    let mut expected = String::new();
    file.take(66).read_to_string(&mut expected)?;
    if expected.ends_with('\n') {
        expected.pop();
    }
    Ok(expected)
}

fn approved(
    path: &Path,
    input: &str,
    provider: Option<&Provider>,
    pin: &Path,
) -> Review<(String, Grants)> {
    let expected = File::open(pin)
        .and_then(read_pin)
        .map_err(|_| "approval unreadable")?;
    let (digest, grants) = review(path, input, provider)?;
    if expected != digest || grants.values().any(Result::is_err) {
        return Err("release rejected");
    }
    Ok((digest, grants))
}

/// Keep a reviewed file index with its provider until the generation is bound.
pub struct Binding<'a> {
    provider: Provider,
    reviewed: Option<(String, Grants)>,
    probes: Option<&'a Path>,
    preview: Option<&'a mut Option<Generation>>,
    directory: &'a Path,
}

impl Binding<'_> {
    pub fn bind(
        mut self,
        auth: ResolvedAuthConfig,
        metadata: &metadata_resolve::Metadata,
        generation: u64,
    ) -> anyhow::Result<(ResolvedAuthConfig, Vec<super::authn::Warning>)> {
        if let Some(probes) = self.probes {
            let grants = self
                .reviewed
                .as_mut()
                .map(|(_, grants)| grants)
                .ok_or_else(|| anyhow::anyhow!("release approval"))?;
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(super::probe(
                    metadata,
                    auth.verification_policy(),
                    &self.provider,
                    grants,
                    probes,
                ))
            })
            .map_err(|_| anyhow::anyhow!("rollback probes failed"))?;
        }
        // Build from the same index even if deployment changes the file under us.
        // A preview-only binding error never stops ordinary publication.
        let prepared = self.preview.as_ref().and_then(|_| {
            let (digest, grants) = self.reviewed.as_ref()?;
            let issuer = auth.entitlement_issuer().ok()?;
            let target = super::super::preview::Target::bind(
                &self.provider,
                metadata,
                issuer,
                grants,
                generation,
            )
            .ok()?;
            Some((digest.clone(), target))
        });
        let (auth, warnings) = super::EngineState::bind_source(
            auth,
            &self.provider,
            metadata,
            self.directory,
            generation,
            self.reviewed.map(|(_, grants)| grants),
        )?;
        if let (Some(slot), Some((digest, target))) = (self.preview, prepared) {
            *slot = Some(Generation::new(
                auth.clone(),
                digest,
                target,
                self.provider.source,
            ));
        }
        Ok((auth, warnings))
    }
}
