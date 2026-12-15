//! Per-generation source binding. Only the authenticated principal selects rows.
mod api;
mod audit;
mod cache;
pub mod issuer_lookup;
mod model;
#[cfg_attr(
    not(all(unix, any(test, feature = "private-preview"))),
    allow(dead_code)
)]
pub mod preview;
pub mod release;
use super::{EngineState, Path, ResolvedAuthConfig, SourceKind, authn};
use anyhow::{Result, ensure};
use authn::entitlements::{
    Denied, EntitlementResolver, EntitlementStage, Lookup, Resolution, Variables,
};
use mokeql_metadata::entitlements::{Mapping, Provider, Source};
use open_dds::types::InbuiltType;
use serde_json::Value;
use std::{collections::BTreeMap, io::Read as _};

fn limits(provider: &Provider) -> Limits {
    Limits {
        bytes: provider.max_bytes_per_user,
        entries: provider.max_entries_per_user,
    }
}

fn target_names(provider: &Provider) -> Vec<String> {
    provider
        .mapping
        .iter()
        .map(|m| m.session_variable.to_string())
        .collect()
}

impl EngineState {
    pub(crate) fn source_kind(source: &Source) -> SourceKind {
        match source {
            Source::File { .. } => SourceKind::File,
            Source::Model(_) => SourceKind::Model,
            Source::Api(_) => SourceKind::Api,
        }
    }

    pub fn bind_entitlements(
        auth: ResolvedAuthConfig,
        provider: &Provider,
        metadata: &metadata_resolve::Metadata,
        directory: &Path,
        generation: u64,
    ) -> Result<(ResolvedAuthConfig, Vec<authn::Warning>)> {
        Self::bind_source(auth, provider, metadata, directory, generation, None)
    }

    fn bind_source(
        auth: ResolvedAuthConfig,
        provider: &Provider,
        metadata: &metadata_resolve::Metadata,
        directory: &Path,
        generation: u64,
        grants: Option<Grants>,
    ) -> Result<(ResolvedAuthConfig, Vec<authn::Warning>)> {
        let limits = limits(provider);
        let names = target_names(provider);
        let targets = || names.iter().map(String::as_str);
        EntitlementStage::validate_targets(targets()).map_err(anyhow::Error::msg)?;
        let issuer = auth.entitlement_issuer().map_err(anyhow::Error::msg)?;
        let (source, kind): (Box<dyn EntitlementResolver>, _) = match &provider.source {
            Source::Api(api) => (
                Box::new(api::Endpoint::new(api, issuer, provider, limits)?),
                "api",
            ),
            Source::File { path } => (
                Box::new(match grants {
                    Some(users) => FileSource { issuer, users },
                    None => FileSource::load(directory, path, issuer, &provider.mapping, limits)?,
                }),
                "file",
            ),
            Source::Model(model) => (
                Box::new(model::Database::new(
                    metadata, model, issuer, provider, limits,
                )?),
                "model",
            ),
        };
        let cache = cache::Cache::new(source, kind, provider);
        let mut stage = if let Some(config) = &provider.access_audit {
            EntitlementStage::new(generation, targets(), audit::Audited::new(cache, config)?)
        } else {
            EntitlementStage::new(generation, targets(), cache)
        }
        .map_err(anyhow::Error::msg)?;
        stage.source = Self::source_kind(&provider.source);
        auth.with_entitlements(stage).map_err(anyhow::Error::msg)
    }
}

/// Immutable metadata indexed by verified subject in one issuer namespace.
/// Its cardinality is bounded by the file, independent of active sessions.
struct FileSource {
    issuer: String,
    users: Grants,
}

type Grants = BTreeMap<String, Result<Variables, Denied>>;

impl FileSource {
    fn load(
        directory: &Path,
        path: &str,
        issuer: String,
        mapping: &[Mapping],
        limits: Limits,
    ) -> Result<Self> {
        let users = Self::index(&Self::read(directory, path)?, mapping, limits)?;
        Ok(Self { issuer, users })
    }

    fn read(directory: &Path, path: &str) -> Result<Vec<u8>> {
        const FILE_LIMIT: u64 = 32 * 1024 * 1024;
        ensure!(
            !path.is_empty()
                && Path::new(path).components().all(|part| matches!(
                    part,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )),
            "expected a metadata-relative entitlement file"
        );
        let read_error = |_| anyhow::anyhow!("cannot read entitlement file");
        let directory = directory.join(".").canonicalize().map_err(read_error)?;
        let path = directory.join(path).canonicalize().map_err(read_error)?;
        ensure!(
            path.starts_with(directory) && path.is_file(),
            "expected a metadata-relative regular file"
        );
        let mut input = Vec::new();
        std::fs::File::open(path)
            .map_err(read_error)?
            .take(FILE_LIMIT + 1)
            .read_to_end(&mut input)
            .map_err(read_error)?;
        ensure!(
            input.len() as u64 <= FILE_LIMIT,
            "entitlement file exceeds 32 MiB"
        );
        Ok(input)
    }

    fn index(input: &[u8], mapping: &[Mapping], limits: Limits) -> Result<Grants> {
        let Some(Value::Object(users)) = mokeql_metadata::entitlements::source_json(input) else {
            anyhow::bail!("invalid entitlement file")
        };
        users
            .into_iter()
            .map(|(id, rows)| {
                ensure!(!id.trim().is_empty(), "invalid entitlement subject");
                let Value::Array(rows) = rows else {
                    anyhow::bail!("expected entitlement rows")
                };
                let values = map_rows(mapping, &rows, limits);
                ensure!(
                    matches!(values, Ok(_) | Err(Denied::TooLarge)),
                    "invalid entitlement row"
                );
                Ok((id, values))
            })
            .collect()
    }
}

impl EntitlementResolver for FileSource {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async move {
            if lookup.principal.issuer() != self.issuer {
                return Err(Denied::Invalid);
            }
            self.users
                .get(lookup.principal.subject())
                .cloned()
                .ok_or(Denied::Missing)?
        })
    }
}

#[derive(Clone, Copy)]
struct Limits {
    bytes: usize,
    entries: usize,
}

/// Count compact JSON including string escapes without allocating an encoded
/// copy. Stop writing at the cap, but keep checking every row for file validity.
struct Budget(usize);

impl std::io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.take(buf.len()) {
            Ok(buf.len())
        } else {
            Err(std::io::ErrorKind::WriteZero.into())
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn map_rows(mapping: &[Mapping], rows: &[Value], limits: Limits) -> Result<Variables, Denied> {
    // Braces, colons and commas. Array brackets and separators are charged
    // below. JSON encodes all keys and scalars directly into the budget.
    let mut budget = Budget(limits.bytes);
    let mut fits = rows.len().saturating_mul(mapping.len()) <= limits.entries
        && budget.take(1 + 2 * mapping.len());
    let mut values = Variables::new();
    for item in mapping {
        if !item.collect && rows.len() != 1 {
            return Err(Denied::Malformed);
        }
        fits = fits
            && serde_json::to_writer(&mut budget, &item.session_variable).is_ok()
            && (!item.collect || budget.take(2 + rows.len().saturating_sub(1)));
        let mut list = Vec::new();
        for row in rows {
            let value = row.get(&item.field).ok_or(Denied::Missing)?;
            let valid = match item.scalar {
                InbuiltType::String | InbuiltType::ID => value.is_string(),
                InbuiltType::Int => value.is_i64(),
                InbuiltType::Boolean => value.is_boolean(),
                InbuiltType::Float => value.is_number(),
            };
            if !valid {
                return Err(Denied::Malformed);
            }
            fits = fits && serde_json::to_writer(&mut budget, value).is_ok();
            if fits {
                list.push(value.clone());
            }
        }
        if fits {
            let value = if item.collect {
                Value::Array(list)
            } else {
                list.pop().ok_or(Denied::Malformed)?
            };
            values.insert(item.session_variable.clone(), value);
        }
    }
    fits.then_some(values).ok_or(Denied::TooLarge)
}

impl Budget {
    fn take(&mut self, bytes: usize) -> bool {
        let Some(left) = self.0.checked_sub(bytes) else {
            return false;
        };
        self.0 = left;
        true
    }
}
