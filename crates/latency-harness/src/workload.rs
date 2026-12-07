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
    /// Seeds every draw: the user of each sending and the values of the
    /// requests' [`Request::draw`] variables (see [`crate::draw`]).
    #[serde(default)]
    pub seed: u64,
    /// Who sends the requests: each sending draws one, and sends that user's
    /// JWT. Empty: every request is sent as written.
    #[serde(default)]
    pub users: Vec<User>,
    /// How the users' JWTs are signed; required with `users`.
    #[serde(default)]
    pub jwt: Option<Jwt>,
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
    /// Variables whose value each sending draws anew, set on top of
    /// `variables`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub draw: BTreeMap<String, Draw>,
}

/// Where a drawn variable's values come from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draw {
    /// The fixed set each sending draws one value from, uniformly.
    pub values: Vec<serde_json::Value>,
    /// Exactly one sending in `fresh.one_in` sends an integer never sent
    /// before instead, so a cache keyed on the value misses at that rate
    /// however long the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh: Option<Fresh>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fresh {
    pub one_in: u64,
    /// The smallest fresh value; all of them are GraphQL `Int`s (32 bits).
    pub from: i64,
}

/// A user requests are sent as.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    /// The JWT's default and only allowed role.
    pub role: String,
    /// More claims, each an `x-mokeql-*` session variable.
    #[serde(default)]
    pub session_variables: BTreeMap<String, serde_json::Value>,
}

/// The JWT the engine's auth config expects (HS256 with a fixed key).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Jwt {
    /// The HS256 key: test data made for a workload, never a real secret.
    pub hs256_key: String,
    /// The top-level claim holding the `x-mokeql-*` claims, as the auth
    /// config's `claimsConfig.namespace.location` (`/claims`) names it.
    pub claims_namespace: String,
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
            request
                .check_draw()
                .with_context(|| format!("request {}", request.name))?;
        }
        unique("user", self.users.iter().map(|u| u.name.as_str()))?;
        for user in &self.users {
            ensure!(!user.role.is_empty(), "user {} has no role", user.name);
            for name in user.session_variables.keys() {
                ensure!(
                    name.starts_with(mokeql_brand::NAME_PREFIX)
                        && name != mokeql_brand::ROLE_SESSION_VARIABLE
                        && *name == name.to_lowercase(),
                    "user {}: session variable {name:?} is not a lower-case {}* name other \
                     than {}",
                    user.name,
                    mokeql_brand::NAME_PREFIX,
                    mokeql_brand::ROLE_SESSION_VARIABLE
                );
            }
        }
        ensure!(
            self.users.is_empty() == self.jwt.is_none(),
            "users and jwt come together"
        );
        if let Some(jwt) = &self.jwt {
            ensure!(!jwt.hs256_key.is_empty(), "jwt.hs256_key is empty");
            ensure!(
                !jwt.claims_namespace.is_empty(),
                "jwt.claims_namespace is empty"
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
    /// Whether sendings draw anything: a user, or variable values.
    pub fn draws(&self) -> bool {
        !self.users.is_empty() || self.requests.iter().any(Request::varies)
    }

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

impl Request {
    /// Whether two sendings of this request can differ in their body.
    pub fn varies(&self) -> bool {
        !self.draw.is_empty()
    }

    fn check_draw(&self) -> anyhow::Result<()> {
        if self.draw.is_empty() {
            return Ok(());
        }
        ensure!(
            self.variables
                .as_ref()
                .is_none_or(serde_json::Value::is_object),
            "variables must be an object when some are drawn"
        );
        let mut fresh = 0;
        for (name, draw) in &self.draw {
            ensure!(!name.is_empty(), "a drawn variable has an empty name");
            ensure!(!draw.values.is_empty(), "draw {name} has no values");
            if let Some(f) = draw.fresh {
                fresh += 1;
                ensure!(f.one_in > 0, "draw {name}: fresh.one_in is 0");
                ensure!(
                    f.from >= 0 && f.from <= crate::draw::FRESH_FROM_MAX,
                    "draw {name}: fresh.from must be from 0 to {}",
                    crate::draw::FRESH_FROM_MAX
                );
                let fresh_end = f.from + crate::draw::FRESH_SPAN;
                ensure!(
                    !draw
                        .values
                        .iter()
                        .any(|v| v.as_i64().is_some_and(|v| (f.from..fresh_end).contains(&v))),
                    "draw {name}: a fixed value lies among the fresh ones, from {} to {}",
                    f.from,
                    fresh_end - 1
                );
            }
        }
        // One, so the steady-state miss rate is exactly 1 / one_in.
        ensure!(fresh <= 1, "more than one drawn variable has fresh values");
        Ok(())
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

    fn with_draws_and_users() -> serde_json::Value {
        let mut v = minimal();
        v["seed"] = 7.into();
        v["requests"][0]["variables"] = serde_json::json!({"limit": 10});
        v["requests"][0]["draw"] = serde_json::json!({
            "id": {"values": [1, 2, 3]},
            "limit": {"values": [100], "fresh": {"one_in": 4, "from": 1000}}
        });
        v["users"] = serde_json::json!([
            {"name": "u1", "role": "artist", "session_variables": {"x-mokeql-artist-id": 1}},
            {"name": "u2", "role": "genre"}
        ]);
        v["jwt"] = serde_json::json!({"hs256_key": "k", "claims_namespace": "claims"});
        v
    }

    #[test]
    fn draws_and_users_read() {
        let w = parse(with_draws_and_users()).unwrap();
        assert_eq!(w.seed, 7);
        let request = &w.requests[0];
        assert!(request.varies());
        assert_eq!(request.draw["id"].values.len(), 3);
        assert_eq!(
            request.draw["limit"].fresh,
            Some(Fresh {
                one_in: 4,
                from: 1000
            })
        );
        assert_eq!(w.users[0].session_variables["x-mokeql-artist-id"], 1);
        assert_eq!(w.users[1].role, "genre");
        assert!(!parse(minimal()).unwrap().requests[0].varies());
        assert!(w.draws());
        assert!(!parse(minimal()).unwrap().draws());
    }

    #[test]
    fn draw_and_user_mistakes_are_refused() {
        let cases: [(&str, serde_json::Value); 10] = [
            ("/requests/0/draw/id/values", serde_json::json!([])),
            (
                "/requests/0/draw/limit/values",
                serde_json::json!([100, 5000]),
            ),
            (
                "/requests/0/draw/limit/fresh",
                serde_json::json!({"one_in": 0, "from": 1}),
            ),
            (
                "/requests/0/draw/limit/fresh",
                serde_json::json!({"one_in": 2, "from": -1}),
            ),
            (
                "/requests/0/draw/id",
                serde_json::json!({"values": [1], "fresh": {"one_in": 2, "from": 5}}),
            ),
            ("/requests/0/variables", serde_json::json!([1])),
            (
                "/users/0/session_variables",
                serde_json::Value::Object(
                    [(
                        format!("{}artist-id", mokeql_brand::UPSTREAM_NAME_PREFIX),
                        1.into(),
                    )]
                    .into_iter()
                    .collect(),
                ),
            ),
            (
                "/users/0/session_variables",
                serde_json::json!({"x-mokeql-role": "admin"}),
            ),
            ("/users/1/name", "u1".into()),
            ("/users/1/role", "".into()),
        ];
        for (pointer, bad) in cases {
            let mut v = with_draws_and_users();
            *v.pointer_mut(pointer).unwrap() = bad;
            assert!(parse(v).is_err(), "{pointer} was accepted");
        }
        let mut v = with_draws_and_users();
        v.as_object_mut().unwrap().remove("jwt");
        assert!(parse(v).is_err(), "users without jwt were accepted");
        let mut v = minimal();
        v["jwt"] = serde_json::json!({"hs256_key": "k", "claims_namespace": "claims"});
        assert!(parse(v).is_err(), "jwt without users was accepted");
    }

    /// A workload that signs JWTs uses the key and claims namespace of the
    /// auth config its engine starts with.
    #[test]
    fn checked_in_jwt_settings_match_their_auth_config() {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = crate_dir.join("../..");
        let mut count = 0;
        for entry in std::fs::read_dir(crate_dir.join("workloads")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let w = Workload::read(&path).unwrap();
            let Some(jwt) = &w.jwt else { continue };
            count += 1;
            let stack = w
                .stack
                .as_ref()
                .expect("a workload that signs JWTs has a stack");
            let file = &stack.engine.authn_config;
            let config: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(root.join(file)).unwrap()).unwrap();
            let mode = &config["definition"]["mode"]["jwt"];
            assert_eq!(mode["key"]["fixed"]["algorithm"], "HS256", "{file:?}");
            assert_eq!(
                mode["key"]["fixed"]["key"]["value"], jwt.hs256_key,
                "{file:?}"
            );
            assert_eq!(
                mode["claimsConfig"]["namespace"]["location"],
                format!("/{}", jwt.claims_namespace),
                "{file:?}"
            );
        }
        assert!(count > 0, "no workload signs JWTs");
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
