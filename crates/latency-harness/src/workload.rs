//! The workload file: what to send, how hard, and (for `bench`) which engine
//! and connectors to start. JSON, read with unknown fields refused, so a typo
//! fails loudly instead of silently changing a benchmark. Paths in it are
//! relative to the repository root.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workload {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The path requests go to: `/graphql` now, `/mcp` later.
    pub endpoint: String,
    /// Sent round robin; each worker starts at a different one.
    pub requests: Vec<Request>,
    /// Run before every measured run; its samples are thrown away.
    pub warmup: Phase,
    /// The measured part of a run.
    pub measure: Phase,
    /// One or more settings to run the workload under, each with its fixed
    /// concurrency. `run` uses one; `bench` runs them all in order.
    pub profiles: Vec<Profile>,
    /// What `bench` starts before running the profiles.
    pub stack: Option<Stack>,
}

/// One GraphQL request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Names the request in the per-request results.
    pub name: String,
    pub query: String,
    #[serde(default)]
    pub variables: Option<serde_json::Value>,
    #[serde(default)]
    pub operation_name: Option<String>,
    /// Extra request headers, such as a role header.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// How long a phase lasts: a wall-clock time or a number of requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Seconds(u64),
    Requests(u64),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// Requests in flight at all times (a closed loop: each worker sends its
    /// next request when the last one has been read).
    pub concurrency: usize,
    /// The cores `bench` gives the engine.
    pub engine_cores: Cores,
}

/// The cores the engine may run on. Everything else `bench` starts (the
/// client, the connectors, the containers) stays off core 0 in both cases,
/// so only the engine's share changes between profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cores {
    /// The engine is pinned to core 0.
    One,
    /// The engine may run on every core.
    All,
}

/// The engine and connectors `bench` starts, and stops when it ends.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stack {
    /// Containers started with `docker compose`: databases and connectors
    /// that are not built from this repository.
    pub compose: Option<Compose>,
    /// Programs built from this repository (the release build), such as the
    /// custom connector, started before the engine.
    #[serde(default)]
    pub processes: Vec<Process>,
    pub engine: Engine,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compose {
    pub file: PathBuf,
    pub services: Vec<String>,
    /// URLs that answer 200 once the services are ready.
    #[serde(default)]
    pub ready: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    pub name: String,
    /// A binary of the release build (`--bin-dir`).
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// A URL that answers 200 once the process is ready.
    pub ready: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Engine {
    /// OpenDD metadata files, composed into one by concatenating their
    /// subgraphs (see [`crate::metadata::compose`]).
    pub metadata: Vec<PathBuf>,
    pub authn_config: PathBuf,
    pub port: u16,
    /// Extra command-line arguments for the engine.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables for the engine, such as
    /// `OTEL_TRACES_SAMPLER`.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl Workload {
    /// Reads and checks a workload file.
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read workload {}", path.display()))?;
        let workload: Self = serde_json::from_str(&text)
            .with_context(|| format!("workload {} is not valid", path.display()))?;
        workload
            .check()
            .with_context(|| format!("workload {} is not valid", path.display()))?;
        Ok(workload)
    }

    /// Checks what serde cannot.
    pub fn check(&self) -> anyhow::Result<()> {
        ensure!(!self.name.is_empty(), "name is empty");
        ensure!(
            self.endpoint.starts_with('/'),
            "endpoint {:?} must start with /",
            self.endpoint
        );
        ensure!(!self.requests.is_empty(), "requests is empty");
        unique("request", self.requests.iter().map(|r| r.name.as_str()))?;
        for request in &self.requests {
            ensure!(
                !request.query.trim().is_empty(),
                "request {} has an empty query",
                request.name
            );
        }
        ensure!(
            !matches!(self.measure, Phase::Seconds(0) | Phase::Requests(0)),
            "measure is empty"
        );
        ensure!(!self.profiles.is_empty(), "profiles is empty");
        unique("profile", self.profiles.iter().map(|p| p.name.as_str()))?;
        for profile in &self.profiles {
            ensure!(
                profile.concurrency > 0,
                "profile {} has concurrency 0",
                profile.name
            );
        }
        if let Some(stack) = &self.stack {
            ensure!(
                !stack.engine.metadata.is_empty(),
                "stack.engine.metadata is empty"
            );
            unique("process", stack.processes.iter().map(|p| p.name.as_str()))?;
            if let Some(compose) = &stack.compose {
                ensure!(
                    !compose.services.is_empty(),
                    "stack.compose.services is empty"
                );
            }
        }
        Ok(())
    }

    /// The profile called `name`, or the first one.
    pub fn profile(&self, name: Option<&str>) -> anyhow::Result<&Profile> {
        match name {
            None => self.profiles.first().context("workload has no profiles"),
            Some(name) => self
                .profiles
                .iter()
                .find(|p| p.name == name)
                .with_context(|| format!("workload {} has no profile {name}", self.name)),
        }
    }
}

fn unique<'a>(what: &str, names: impl Iterator<Item = &'a str>) -> anyhow::Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        ensure!(!name.is_empty(), "a {what} has an empty name");
        if !seen.insert(name) {
            bail!("two {what}s are called {name}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal() -> serde_json::Value {
        serde_json::json!({
            "name": "w",
            "endpoint": "/graphql",
            "requests": [{"name": "a", "query": "query { a }"}],
            "warmup": {"seconds": 1},
            "measure": {"requests": 100},
            "profiles": [{"name": "p", "concurrency": 2, "engine_cores": "one"}]
        })
    }

    fn parse(value: serde_json::Value) -> anyhow::Result<Workload> {
        let workload: Workload = serde_json::from_value(value)?;
        workload.check()?;
        Ok(workload)
    }

    #[test]
    fn a_minimal_workload_reads() {
        let w = parse(minimal()).unwrap();
        assert_eq!(w.warmup, Phase::Seconds(1));
        assert_eq!(w.measure, Phase::Requests(100));
        assert_eq!(w.profiles[0].engine_cores, Cores::One);
        assert!(w.stack.is_none());
        assert_eq!(w.profile(None).unwrap().name, "p");
        assert!(w.profile(Some("nope")).is_err());
    }

    #[test]
    fn unknown_fields_are_refused() {
        let mut v = minimal();
        v["concurency"] = 3.into();
        assert!(parse(v).is_err());
        let mut v = minimal();
        v["requests"][0]["querry"] = "x".into();
        assert!(parse(v).is_err());
    }

    #[test]
    fn mistakes_are_refused() {
        let cases: [(&str, serde_json::Value); 7] = [
            ("/endpoint", "graphql".into()),
            ("/requests", serde_json::json!([])),
            ("/measure", serde_json::json!({"seconds": 0})),
            ("/profiles/0/concurrency", 0.into()),
            ("/profiles", serde_json::json!([])),
            ("/requests/0/query", " ".into()),
            (
                "/requests",
                serde_json::json!([{"name": "a", "query": "q"}, {"name": "a", "query": "q"}]),
            ),
        ];
        for (pointer, bad) in cases {
            let mut v = minimal();
            *v.pointer_mut(pointer).unwrap() = bad;
            assert!(parse(v).is_err(), "{pointer} was accepted");
        }
    }

    /// The checked-in workloads read, and every file they name exists.
    #[test]
    fn checked_in_workloads_read_and_their_files_exist() {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = crate_dir.join("../..");
        let mut count = 0;
        for entry in std::fs::read_dir(crate_dir.join("workloads")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            count += 1;
            let w = Workload::read(&path).unwrap();
            let stack = w.stack.as_ref().expect("checked-in workloads run on bench");
            let mut files = stack.engine.metadata.clone();
            files.push(stack.engine.authn_config.clone());
            files.extend(stack.compose.iter().map(|c| c.file.clone()));
            for file in files {
                assert!(
                    root.join(&file).is_file(),
                    "{}: {}",
                    path.display(),
                    file.display()
                );
            }
        }
        assert!(count > 0, "no workloads found");
    }
}
