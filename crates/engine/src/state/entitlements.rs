//! Per-generation source binding. Only the authenticated principal selects rows.
mod model;
use super::{EngineState, Path, ResolvedAuthConfig, authn};
use anyhow::{Result, ensure};
use authn::entitlements::{
    Denied, EntitlementResolver, EntitlementStage, Lookup, Resolution, Variables,
};
use mokeql_metadata::entitlements::{Mapping, Provider, Source};
use open_dds::types::InbuiltType;
use serde_json::Value;
use std::{collections::BTreeMap, io::Read as _};

impl EngineState {
    pub fn bind_entitlements(
        auth: ResolvedAuthConfig,
        provider: Provider,
        metadata: &metadata_resolve::Metadata,
        directory: &Path,
        generation: u64,
    ) -> Result<(ResolvedAuthConfig, Vec<authn::Warning>)> {
        let limits = Limits {
            bytes: provider.max_bytes_per_user,
            entries: provider.max_entries_per_user,
        };
        let targets = || provider.mapping.iter().map(|m| m.session_variable.as_str());
        EntitlementStage::validate_targets(targets()).map_err(anyhow::Error::msg)?;
        let issuer = auth.entitlement_issuer().map_err(anyhow::Error::msg)?;
        let stage = match provider.source {
            Source::File { path } => {
                let file = FileSource::load(directory, &path, issuer, &provider.mapping, limits)?;
                EntitlementStage::new(generation, targets(), file)
            }
            Source::Model(ref model) => {
                let db = model::Database::new(metadata, model, issuer, &provider, limits)?;
                EntitlementStage::new(generation, targets(), db)
            }
        }
        .map_err(anyhow::Error::msg)?;
        auth.with_entitlements(stage).map_err(anyhow::Error::msg)
    }
}

/// Immutable metadata indexed by verified subject in one issuer namespace.
/// Its cardinality is bounded by the file, independent of active sessions.
struct FileSource {
    issuer: String,
    users: BTreeMap<String, Result<Variables, Denied>>,
}

impl FileSource {
    fn load(
        directory: &Path,
        path: &str,
        issuer: String,
        mapping: &[Mapping],
        limits: Limits,
    ) -> Result<Self> {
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
        let Some(Value::Object(users)) = mokeql_metadata::entitlements::source_json(&input) else {
            anyhow::bail!("invalid entitlement file")
        };
        let users = users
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
            .collect::<Result<_>>()?;
        Ok(Self { issuer, users })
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

fn map_rows(mapping: &[Mapping], rows: &[Value], limits: Limits) -> Result<Variables, Denied> {
    if rows.len().saturating_mul(mapping.len()) > limits.entries {
        return Err(Denied::TooLarge);
    }
    let mut values = Variables::new();
    for item in mapping {
        let field = |row: &Value| {
            let value = row.get(&item.field).ok_or(Denied::Missing)?;
            let valid = match item.scalar {
                InbuiltType::String | InbuiltType::ID => value.is_string(),
                InbuiltType::Int => value.is_i64(),
                InbuiltType::Boolean => value.is_boolean(),
                InbuiltType::Float => value.is_number(),
            };
            valid.then(|| value.clone()).ok_or(Denied::Malformed)
        };
        let value = if item.collect {
            Value::Array(rows.iter().map(field).collect::<Result<_, _>>()?)
        } else {
            let [row] = rows else {
                return Err(Denied::Malformed);
            };
            field(row)?
        };
        values.insert(item.session_variable.parse().unwrap(), value);
    }
    if serde_json::to_vec(&values)
        .map_err(|_| Denied::Malformed)?
        .len()
        > limits.bytes
    {
        return Err(Denied::TooLarge);
    }
    Ok(values)
}
