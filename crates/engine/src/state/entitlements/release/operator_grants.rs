//! Independent review of test-as-user grants (ADR 0031, G7).
use super::{Review, authn::entitlements::Principal, publication};
use mokeql_metadata::entitlements::source_json;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read as _,
    path::Path,
    time::SystemTime,
};

#[cfg(test)]
mod tests;

// Internal until G4 binds the private listener. Nothing is installed at startup.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod runtime;

#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Frontend {
    Graphql,
    Mcp,
}

// A policy declaration is never an authenticated Principal.
#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Operator {
    issuer: String,
    subject: String,
}

impl Operator {
    fn matches(&self, principal: &Principal) -> bool {
        self.issuer == principal.issuer() && self.subject == principal.subject()
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Grant {
    id: String,
    operator: Operator,
    tenant: String,
    frontend: Frontend,
    targets: Vec<String>,
    expires_at_ms: u64,
    ticket: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: String,
    grants: Vec<Grant>,
}

impl Document {
    fn validate(&self) -> Review<()> {
        if self.version != "v1" {
            return Err("grants invalid");
        }
        let Some(first) = self.grants.first() else {
            return Ok(());
        };
        let mut targets = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for grant in &self.grants {
            if grant.operator.issuer != first.operator.issuer
                || grant.tenant != first.tenant
                || !ids.insert(&grant.id)
                || !literal(&grant.id)
                || !literal(&grant.operator.issuer)
                || !literal(&grant.operator.subject)
                || !literal(&grant.tenant)
                || !literal(&grant.ticket)
                || grant.targets.is_empty()
            {
                return Err("grants invalid");
            }
            for target in &grant.targets {
                if !literal(target)
                    || target == &grant.operator.subject
                    || !targets.insert((&grant.operator, grant.frontend, target))
                {
                    return Err("grants invalid");
                }
            }
        }
        Ok(())
    }
}

fn literal(value: &str) -> bool {
    Principal::valid_part(value)
        && !value.chars().any(char::is_whitespace)
        && !value.contains([
            '*', '?', '[', ']', '{', '}', '(', ')', '^', '$', '+', '|', '\\', '%',
        ])
}

fn now_ms() -> Review<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|time| time.as_millis().try_into().ok())
        .ok_or("clock unavailable")
}

struct Policy {
    digest: String,
    grants: BTreeMap<String, Grant>,
}

impl Policy {
    fn load(path: &Path) -> Review<Self> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("grant path")?;
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(65_537).read_to_end(&mut bytes))
            .map_err(|_| "grants unreadable")?;
        if bytes.len() > 65_536 {
            return Err("grants oversized");
        }
        // Serde structs also accept positional arrays. Check the object shapes
        // before conversion, including the nested operator and unit enum.
        let value = source_json(&bytes).ok_or("grants invalid")?;
        let rows = value["grants"].as_array().ok_or("grants invalid")?;
        if rows
            .iter()
            .any(|row| !row["operator"].is_object() || !row["frontend"].is_string())
        {
            return Err("grants invalid");
        }
        let file: Document = serde_json::from_value(value).map_err(|_| "grants invalid")?;
        file.validate()?;
        let grants = file
            .grants
            .into_iter()
            .map(|grant| (grant.id.clone(), grant))
            .collect();
        Ok(Self {
            digest: publication::digest(BTreeMap::from([(name, bytes.as_slice())])),
            grants,
        })
    }

    fn candidate(path: &Path, base: Option<&Self>) -> Review<Self> {
        let policy = Self::load(path)?;
        let now = now_ms()?;
        if policy
            .grants
            .values()
            .any(|grant| grant.expires_at_ms <= now)
        {
            return Err("grants invalid");
        }
        if let Some(base) = base
            && policy
                .grants
                .iter()
                .any(|(id, grant)| base.grants.get(id).is_some_and(|old| old != grant))
        {
            return Err("grant ID reused");
        }
        Ok(policy)
    }

    fn additions(&self, base: &Self) -> (usize, usize) {
        self.grants
            .values()
            .filter(|grant| !base.grants.contains_key(&grant.id))
            .fold((0, 0), |(count, targets), grant| {
                (count + 1, targets + grant.targets.len())
            })
    }
}

pub(super) fn compare(base: &Path, candidate: &Path) -> Review<String> {
    let before = Policy::load(base)?;
    let after = Policy::candidate(candidate, Some(&before))?;
    let (added, added_targets) = after.additions(&before);
    let (removed, removed_targets) = before.additions(&after);
    Ok(format!(
        "base sha256 {}\ncandidate sha256 {}\n~ grants added={added} removed={removed} targets added={added_targets} removed={removed_targets}",
        before.digest, after.digest
    ))
}
