//! Validate all evidence before opening a source. Only fixed classes escape.
use super::super::{Variables, api::Endpoint, map_rows};
use super::authn::entitlements::Principal;
use super::{Denied, EntitlementResolver, Lookup, Provider, Review, limits};
use mokeql_metadata::entitlements::source_json;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subjects {
    visibility: super::filters::Visibility,
    narrow: Narrow,
    empty: String,
    missing: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Narrow {
    subject: String,
    rows: Vec<Value>,
}

pub(super) struct Cases {
    narrow: Principal,
    empty: Principal,
    missing: Principal,
    expected: Variables,
    none: Variables,
    pub(super) rows: usize,
}

impl Cases {
    pub(super) fn load(
        path: &Path,
        issuer: &str,
        provider: &Provider,
        metadata: &metadata_resolve::Metadata,
    ) -> Review<Self> {
        let input = std::fs::read(path).map_err(|_| "probes unreadable")?;
        let Subjects {
            visibility,
            narrow,
            empty,
            missing,
        } = serde_json::from_value(source_json(&input).ok_or("probes malformed")?)
            .map_err(|_| "probes malformed")?;
        visibility.check(metadata, provider)?;
        if narrow.rows.is_empty()
            || empty == missing
            || narrow.subject == empty
            || narrow.subject == missing
        {
            return Err("probes invalid");
        }
        let principal =
            |id: &str| Principal::from_verified(issuer, id).ok_or("probe subject invalid");
        let map = |rows: &[Value]| map_rows(&provider.mapping, rows, limits(provider));
        Ok(Self {
            narrow: principal(&narrow.subject)?,
            empty: principal(&empty)?,
            missing: principal(&missing)?,
            expected: map(&narrow.rows).map_err(|_| "probe rows invalid")?,
            none: map(&[]).map_err(|_| "empty probe requires collection mappings")?,
            rows: narrow.rows.len(),
        })
    }

    async fn known(&self, source: &dyn EntitlementResolver) -> Review<()> {
        let values = lookup(source, &self.narrow).await.map_err(class)?;
        if values != self.expected {
            let count = values
                .values()
                .next()
                .and_then(Value::as_array)
                .map_or(1, Vec::len);
            return Err(match count {
                0 => "grant empty",
                n if n > self.rows => "grant overbroad",
                _ => "grant unexpected",
            });
        }
        self.expect_empty(source, &self.empty).await
    }

    async fn expect_empty(
        &self,
        source: &dyn EntitlementResolver,
        subject: &Principal,
    ) -> Review<()> {
        if lookup(source, subject).await.map_err(class)? != self.none {
            return Err("grant overbroad");
        }
        Ok(())
    }

    pub(super) async fn file(&self, source: &dyn EntitlementResolver) -> Review<()> {
        self.known(source).await?;
        match lookup(source, &self.missing).await {
            Err(Denied::Missing) => Ok(()),
            Err(reason) => Err(class(reason)),
            Ok(_) => Err("grant unexpected"),
        }
    }

    pub(super) async fn model(&self, source: &dyn EntitlementResolver) -> Review<()> {
        self.known(source).await?;
        // A model cannot distinguish unknown subjects from zero memberships.
        self.expect_empty(source, &self.missing).await
    }

    pub(super) async fn api(&self, source: &Endpoint) -> Review<()> {
        self.known(source).await?;
        if !source
            .probe_missing(self.missing.subject())
            .await
            .map_err(class)?
        {
            return Err("grant unexpected");
        }
        Ok(())
    }
}

async fn lookup(
    source: &dyn EntitlementResolver,
    principal: &Principal,
) -> Result<Variables, Denied> {
    source
        .resolve(Lookup {
            principal,
            marker: None,
            metadata_version: 1,
        })
        .await
}

fn class(reason: Denied) -> &'static str {
    match reason {
        Denied::Missing => "grant missing",
        Denied::TooLarge => "grant oversized",
        Denied::Timeout => "source timeout",
        Denied::Unavailable => "source unavailable",
        Denied::Invalid | Denied::Malformed => "grant malformed",
    }
}
