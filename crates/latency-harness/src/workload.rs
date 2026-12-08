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
    /// The path requests go to, unless a request names its own
    /// ([`Request::endpoint`]).
    pub endpoint: String,
    /// Sent in turn, in the order [`Workload::order`] says.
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
    /// The open loop (`run --open-loop`): many generated sessions, each on
    /// its own connection, offering load on a schedule (spec 02, "High
    /// concurrency"). Without `--open-loop` the profiles run closed loop, as
    /// every workload does.
    #[serde(default)]
    pub open_loop: Option<OpenLoop>,
    /// The order each worker of a profile sends the requests in.
    #[serde(default)]
    pub order: Order,
}

/// The order each worker of a closed-loop profile sends the requests in
/// (`crate::load`). Every request is sent about equally often either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// Round robin in the order of `requests`, each worker starting at a
    /// different one: every request always follows the same one.
    #[default]
    Rotation,
    /// Every request once per cycle, in an order drawn for each worker and
    /// cycle from the seed, so a request follows every other about equally
    /// often. For twins: under `rotation` an MCP twin listed after its
    /// GraphQL twin always follows it on the same worker and pays for what
    /// that request leaves behind (`docs/adr/0017/as-built/143-mcp-twins-order.md`).
    Shuffled,
}

/// The open loop's settings ([`crate::open_loop`]). Needs `jwt`: every
/// session signs its own token with it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenLoop {
    /// How many sessions to generate (`--sessions` overrides it).
    pub sessions: u64,
    /// Each session's mean rate at 100 %, in requests per second, with
    /// exponential gaps. The stated rate (100 %) is `sessions` times this,
    /// unless `--rate` states another.
    pub rate_per_session: f64,
    /// HTTP/1.1 keep-alive, or HTTP/2 with prior knowledge.
    #[serde(default)]
    pub http: Http,
    /// The roles sessions are spread over, largest first: role `k` (from 0)
    /// gets a share proportional to `1 / (k + 1)^zipf_exponent`.
    pub roles: Vec<SessionRole>,
    #[serde(default = "one")]
    pub zipf_exponent: f64,
    /// The offered-load steps (`--steps`, `--step-seconds` override them).
    #[serde(default)]
    pub steps: Steps,
    /// How long every session stays idle after its first request before
    /// the idle memory is read (spec 02 H3: at least 5).
    #[serde(default = "five")]
    pub idle_seconds: u64,
    /// The cores `bench --open-loop` gives the engine.
    pub engine_cores: Cores,
}

fn one() -> f64 {
    1.0
}

fn five() -> u64 {
    5
}

/// The HTTP version of every session's connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Http {
    /// HTTP/1.1 with keep-alive: one request at a time on the connection.
    #[default]
    Http1,
    /// HTTP/2 with prior knowledge (h2c): no upgrade round trip.
    Http2,
}

/// A role sessions are generated in, and where each session's values of
/// its session variables come from.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRole {
    pub role: String,
    /// Each an `x-mokeql-*` session variable; every session draws its own
    /// value, fixed by the seed.
    pub session_variables: BTreeMap<String, Pick>,
}

/// Where a session variable's values come from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Pick {
    /// An integer from `from` to `to`, both included.
    Range { from: i64, to: i64 },
    /// One of these values.
    Values { values: Vec<serde_json::Value> },
}

/// The offered-load steps: each a percentage of the stated rate, held for
/// `seconds`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Steps {
    pub percents: Vec<u32>,
    pub seconds: u64,
}

impl Default for Steps {
    /// 10 %, 20 % ... 200 %, 60 s each (spec 02 H2 and H4).
    fn default() -> Self {
        Self {
            percents: (1..=20).map(|k| k * 10).collect(),
            seconds: 60,
        }
    }
}

/// One request: GraphQL (`query`, `variables`, `operation_name`) or MCP (a
/// JSON-RPC `body`), see [`Kind`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Names the request in the per-request results.
    pub name: String,
    /// The path this request goes to, such as `/mcp`; without it, the
    /// workload's `endpoint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The GraphQL query text. A request has this, `query_file` or `body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// A file holding the GraphQL query text, relative to the repository
    /// root. Read into `query` when the workload is read, so reports carry
    /// the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_file: Option<PathBuf>,
    /// How a GraphQL query is sent: as text (the default), or `persisted`,
    /// by the SHA-256 of its text alone (ADR 0019). A request sent by id that
    /// gets `PersistedQueryNotFound` is sent again with its text, which
    /// registers it; that sending counts as a registration, not a sample.
    #[serde(default, skip_serializing_if = "SendAs::is_text")]
    pub send: SendAs,
    /// For a request sent by id: the request, sent as text with the same
    /// query, that it is compared with run by run (its "twin").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_of: Option<String>,
    #[serde(default)]
    pub variables: Option<serde_json::Value>,
    #[serde(default)]
    pub operation_name: Option<String>,
    /// An MCP request: the JSON-RPC 2.0 request object (`jsonrpc`, `id`,
    /// `method`, `params`), sent as it is. Its `MCP-Protocol-Version`,
    /// `Mcp-Method` and `Mcp-Name` headers go in `headers`, and must agree with
    /// it and with its `params._meta`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    /// Extra request headers, such as a role header.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Variables whose value each sending draws anew, set on top of
    /// `variables`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub draw: BTreeMap<String, Draw>,
    /// Pairs an MCP tool call with its GraphQL twin (the GraphQL query that
    /// returns the same rows): exactly two requests share a twin name, one of
    /// each kind, and the report gives the MCP one's p50 and p99 as a share
    /// of the GraphQL one's in each run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twin: Option<String>,
    /// The workload user (by name) every sending of this request is sent
    /// as, in place of a drawn one: for a figure per role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// What a request speaks, which decides its body and when its reply is an
/// error (see `load::response_error`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `query`, `variables` and `operationName`; the reply is an error when
    /// it carries `errors`.
    #[default]
    Graphql,
    /// A JSON-RPC `body`; the reply is an error when it carries a JSON-RPC
    /// `error` or a result with `isError: true` (a failed `tools/call`).
    Mcp,
}

/// An MCP request and its GraphQL twin, by their indices in
/// [`Workload::requests`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Twin {
    pub name: String,
    pub graphql: usize,
    pub mcp: usize,
}

/// The MCP headers a server checks against the body, lower case, and the
/// `params._meta` keys it reads (MCP 2026-07-28).
const MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";
const MCP_METHOD: &str = "mcp-method";
const MCP_NAME: &str = "mcp-name";
const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

/// How a request's query is sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendAs {
    /// The text, in `query`.
    #[default]
    Text,
    /// The SHA-256 of the text, in `extensions.persistedQuery`, with no
    /// `query` (the automatic persisted queries protocol, version 1).
    Persisted,
}

impl SendAs {
    pub fn is_text(&self) -> bool {
        *self == Self::Text
    }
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
    /// Each request alone, one after another, instead of all of them in
    /// turn: a request's own throughput (`concurrency` workers sending it
    /// and nothing else), which a mix cannot give, since in a mix every
    /// request is sent as often as the others.
    #[serde(default)]
    pub alone: Option<Alone>,
}

/// How long each request runs in a profile with `alone`, in place of the
/// workload's `warmup` and `measure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alone {
    pub warmup: Phase,
    pub measure: Phase,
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
    /// A synthetic supergraph (`crates/utils/synthetic-supergraph`) that
    /// `bench` generates and composes after `metadata`, so a workload on one
    /// needs no generated file in the repository.
    #[serde(default)]
    pub synthetic: Option<Synthetic>,
}

/// The shape of a generated synthetic supergraph: its data connector link
/// points at the custom connector of `docker-compose.yaml`
/// ([`synthetic_supergraph::DEFAULT_CONNECTOR_URL`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synthetic {
    /// Models, alternating between the connector's two collections.
    pub models: usize,
    /// Roles, `admin` first, then `role01`, `role02`...
    pub roles: usize,
    /// `heavy` (the generator's default) or `light`.
    #[serde(default, deserialize_with = "permissions")]
    pub permissions: synthetic_supergraph::Permissions,
}

/// A permission shape by its name, as `--permissions` takes it.
fn permissions<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<synthetic_supergraph::Permissions, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

impl Synthetic {
    /// The generator's shape; fails on zero models or roles.
    pub fn shape(&self) -> anyhow::Result<synthetic_supergraph::Shape> {
        Ok(synthetic_supergraph::Shape::new(self.models, self.roles)?
            .with_permissions(self.permissions))
    }

    /// The supergraph itself, as `bench` composes it.
    pub fn generate(&self) -> anyhow::Result<serde_json::Value> {
        Ok(synthetic_supergraph::generate(
            &self.shape()?,
            synthetic_supergraph::DEFAULT_CONNECTOR_URL,
        ))
    }
}

impl Workload {
    /// Reads and checks a workload file, from the repository root (the
    /// current directory), which its `query_file`s are relative to.
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        Self::read_in(path, Path::new("."))
    }

    /// [`Self::read`], with the repository root given.
    pub fn read_in(path: &Path, root: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read workload {}", path.display()))?;
        let mut workload: Self = serde_json::from_str(&text)
            .with_context(|| format!("workload {} is not valid", path.display()))?;
        workload
            .read_query_files(root)
            .and_then(|()| workload.check())
            .with_context(|| format!("workload {} is not valid", path.display()))?;
        Ok(workload)
    }

    /// Fills in the `query` of each request that names a `query_file`.
    fn read_query_files(&mut self, root: &Path) -> anyhow::Result<()> {
        for request in &mut self.requests {
            let Some(file) = &request.query_file else {
                continue;
            };
            ensure!(
                request.query.is_none(),
                "request {} has both query and query_file",
                request.name
            );
            let text = std::fs::read_to_string(root.join(file)).with_context(|| {
                format!(
                    "request {}: could not read {}",
                    request.name,
                    file.display()
                )
            })?;
            request.query = Some(text);
        }
        Ok(())
    }

    /// The pairs of requests compared run by run: each request sent by id
    /// with a `pair_of`, and its twin sent as text.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.requests
            .iter()
            .filter_map(|r| Some((r.name.clone(), r.pair_of.clone()?)))
            .collect()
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
            request
                .check()
                .with_context(|| format!("request {}", request.name))?;
            if let Some(twin) = &request.pair_of {
                ensure!(
                    request.send == SendAs::Persisted,
                    "request {}: only a request sent by id has a pair_of",
                    request.name
                );
                let twin = self
                    .requests
                    .iter()
                    .find(|r| &r.name == twin)
                    .with_context(|| {
                        format!("request {}: no request is called {twin}", request.name)
                    })?;
                ensure!(
                    twin.send == SendAs::Text
                        && twin.query == request.query
                        && twin.endpoint == request.endpoint
                        && twin.variables == request.variables
                        && twin.operation_name == request.operation_name
                        && twin.headers == request.headers
                        && twin.draw.is_empty()
                        && request.draw.is_empty(),
                    "request {}: its pair_of {} must be the same request, without draws, sent as text",
                    request.name,
                    twin.name
                );
            }
        }
        self.twins()?;
        unique("user", self.users.iter().map(|u| u.name.as_str()))?;
        for request in &self.requests {
            if let Some(user) = &request.user {
                ensure!(
                    self.users.iter().any(|u| &u.name == user),
                    "request {}: no user is called {user}",
                    request.name
                );
                ensure!(
                    self.open_loop.is_none(),
                    "request {}: the open loop's sessions are its users, so a request names none",
                    request.name
                );
            }
        }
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
            if let Some(alone) = &profile.alone {
                ensure!(
                    !matches!(alone.measure, Phase::Seconds(0) | Phase::Requests(0)),
                    "profile {}: alone.measure is empty",
                    profile.name
                );
            }
        }
        if let Some(open_loop) = &self.open_loop {
            open_loop.check().context("open_loop")?;
            ensure!(
                self.jwt.is_some(),
                "open_loop needs jwt: each session signs its own token"
            );
            ensure!(
                self.requests.iter().all(|r| r.send.is_text()),
                "the open loop sends every request as text"
            );
        }
        if let Some(stack) = &self.stack {
            ensure!(
                !stack.engine.metadata.is_empty() || stack.engine.synthetic.is_some(),
                "stack.engine has neither metadata nor synthetic"
            );
            if let Some(synthetic) = &stack.engine.synthetic {
                let roles = synthetic
                    .shape()
                    .context("stack.engine.synthetic")?
                    .role_names();
                for user in &self.users {
                    ensure!(
                        roles.contains(&user.role),
                        "user {}: the synthetic supergraph has no role {}",
                        user.name,
                        user.role
                    );
                }
            }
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

    /// The index of the user every sending of `request` is sent as, when it
    /// names one.
    pub fn user_of(&self, request: &Request) -> Option<usize> {
        let name = request.user.as_ref()?;
        self.users.iter().position(|u| &u.name == name)
    }

    /// Whether sendings draw anything: a user, or variable values.
    pub fn draws(&self) -> bool {
        !self.users.is_empty() || self.requests.iter().any(Request::varies)
    }

    /// The path `request` goes to: its own, or the workload's.
    pub fn endpoint_of<'a>(&'a self, request: &'a Request) -> &'a str {
        request.endpoint.as_deref().unwrap_or(&self.endpoint)
    }

    /// The twins, by name; an error unless every twin name is shared by
    /// exactly one GraphQL and one MCP request.
    pub fn twins(&self) -> anyhow::Result<Vec<Twin>> {
        let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, request) in self.requests.iter().enumerate() {
            if let Some(twin) = &request.twin {
                by_name.entry(twin.as_str()).or_default().push(index);
            }
        }
        by_name
            .into_iter()
            .map(|(name, indices)| {
                ensure!(!name.is_empty(), "a twin has an empty name");
                let of = |kind| {
                    indices
                        .iter()
                        .copied()
                        .filter(|&i| self.requests[i].kind() == kind)
                        .collect::<Vec<_>>()
                };
                match (of(Kind::Graphql).as_slice(), of(Kind::Mcp).as_slice()) {
                    (&[graphql], &[mcp]) => Ok(Twin {
                        name: name.to_string(),
                        graphql,
                        mcp,
                    }),
                    (graphql, mcp) => bail!(
                        "twin {name} has {} GraphQL and {} MCP requests; it needs one of each",
                        graphql.len(),
                        mcp.len()
                    ),
                }
            })
            .collect()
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

impl OpenLoop {
    fn check(&self) -> anyhow::Result<()> {
        ensure!(self.sessions > 0, "sessions is 0");
        ensure!(
            self.rate_per_session.is_finite() && self.rate_per_session > 0.0,
            "rate_per_session must be above 0"
        );
        ensure!(
            self.zipf_exponent.is_finite() && self.zipf_exponent >= 0.0,
            "zipf_exponent must be 0 or more"
        );
        self.steps.check()?;
        ensure!(!self.roles.is_empty(), "roles is empty");
        unique("role", self.roles.iter().map(|r| r.role.as_str()))?;
        for role in &self.roles {
            for (name, pick) in &role.session_variables {
                check_session_variable(name).with_context(|| format!("role {}", role.role))?;
                match pick {
                    Pick::Range { from, to } => ensure!(
                        from <= to,
                        "role {}: {name} has from {from} above to {to}",
                        role.role
                    ),
                    Pick::Values { values } => ensure!(
                        !values.is_empty(),
                        "role {}: {name} has no values",
                        role.role
                    ),
                }
            }
        }
        Ok(())
    }
}

impl Steps {
    pub fn check(&self) -> anyhow::Result<()> {
        ensure!(!self.percents.is_empty(), "steps.percents is empty");
        ensure!(
            self.percents.iter().all(|&p| p > 0),
            "a step of 0 % offers nothing"
        );
        ensure!(self.seconds > 0, "steps.seconds is 0");
        Ok(())
    }
}

/// A session variable a JWT may carry: a lower-case `x-mokeql-*` name other
/// than the role's.
fn check_session_variable(name: &str) -> anyhow::Result<()> {
    ensure!(
        name.starts_with(mokeql_brand::NAME_PREFIX)
            && name != mokeql_brand::ROLE_SESSION_VARIABLE
            && *name == name.to_lowercase(),
        "session variable {name:?} is not a lower-case {}* name other than {}",
        mokeql_brand::NAME_PREFIX,
        mokeql_brand::ROLE_SESSION_VARIABLE
    );
    Ok(())
}

impl Request {
    /// Whether two sendings of this request can differ in their body.
    pub fn varies(&self) -> bool {
        !self.draw.is_empty()
    }

    /// MCP when it has a JSON-RPC `body`, else GraphQL.
    pub fn kind(&self) -> Kind {
        if self.body.is_some() {
            Kind::Mcp
        } else {
            Kind::Graphql
        }
    }

    /// The value of header `name` (lower case), whatever its case here.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn check(&self) -> anyhow::Result<()> {
        if let Some(endpoint) = &self.endpoint {
            ensure!(
                endpoint.starts_with('/'),
                "endpoint {endpoint:?} must start with /"
            );
        }
        // Only one of them would be sent.
        let mut seen = BTreeSet::new();
        for name in self.headers.keys() {
            ensure!(
                seen.insert(name.to_ascii_lowercase()),
                "header {name} is given twice"
            );
        }
        ensure!(
            self.send.is_text() || self.query.is_some(),
            "only a GraphQL query can be sent persisted"
        );
        match (&self.query, &self.body) {
            (Some(query), None) => {
                ensure!(!query.trim().is_empty(), "the query is empty");
                self.check_draw()
            }
            (None, Some(body)) => self.check_mcp(body),
            (Some(_), Some(_)) => bail!("has both a query and a body"),
            (None, None) => bail!("has neither a query nor a body"),
        }
    }

    /// A JSON-RPC request that expects a reply, whose headers agree with its
    /// body the way an MCP 2026-07-28 server checks them (`crates/mcp`'s
    /// `handle.rs`): the version in `params._meta`, the method, and the name
    /// of a `tools/call` or the URI of a `resources/read`. Whether the server
    /// supports that version is the server's to answer, at run time.
    fn check_mcp(&self, body: &serde_json::Value) -> anyhow::Result<()> {
        use serde_json::Value;
        ensure!(
            self.variables.is_none() && self.operation_name.is_none() && self.draw.is_empty(),
            "a body comes without variables, operation_name or draw"
        );
        ensure!(body.is_object(), "the body is not a JSON object");
        ensure!(
            body.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
            "the body's jsonrpc is not \"2.0\""
        );
        ensure!(
            matches!(body.get("id"), Some(Value::String(_) | Value::Number(_))),
            "the body has no id (a string or a number): a notification gets no reply to check"
        );
        let Some(method) = body.get("method").and_then(Value::as_str) else {
            bail!("the body has no method");
        };
        let Some(version) = self.header(MCP_PROTOCOL_VERSION).filter(|v| !v.is_empty()) else {
            bail!("an MCP request needs the {MCP_PROTOCOL_VERSION} header");
        };
        ensure!(
            self.header(MCP_METHOD) == Some(method),
            "the {MCP_METHOD} header must be the body's method, {method:?}"
        );
        let meta = body.pointer("/params/_meta");
        ensure!(
            meta.and_then(|m| m.get(META_PROTOCOL_VERSION))
                .and_then(Value::as_str)
                == Some(version),
            "params._meta[{META_PROTOCOL_VERSION:?}] must be the {MCP_PROTOCOL_VERSION} \
             header, {version:?}"
        );
        ensure!(
            meta.and_then(|m| m.get(META_CLIENT_CAPABILITIES))
                .is_some_and(Value::is_object),
            "params._meta[{META_CLIENT_CAPABILITIES:?}] must be an object"
        );
        let named = match method {
            "tools/call" => Some("/params/name"),
            "resources/read" => Some("/params/uri"),
            _ => None,
        };
        if let Some(pointer) = named {
            let Some(name) = body.pointer(pointer).and_then(Value::as_str) else {
                bail!("a {method} needs a string at {pointer}");
            };
            let Some(header) = self.header(MCP_NAME) else {
                bail!("a {method} needs the {MCP_NAME} header");
            };
            // The base64 form (`=?base64?…?=`, for names that are not header
            // text) is left to the server.
            let encoded = header.starts_with("=?base64?") && header.ends_with("?=");
            ensure!(
                encoded || header == name,
                "the {MCP_NAME} header must be {pointer}, {name:?}"
            );
        }
        Ok(())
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
        let cases: [(&str, serde_json::Value); 8] = [
            ("/endpoint", "graphql".into()),
            (
                "/profiles/0",
                serde_json::json!({
                    "name": "p", "concurrency": 2, "engine_cores": "one",
                    "alone": {"warmup": {"seconds": 1}, "measure": {"requests": 0}}
                }),
            ),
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

    /// A GraphQL request on the workload's endpoint and its MCP twin on
    /// `/mcp`.
    fn with_twins() -> serde_json::Value {
        let mut v = minimal();
        v["requests"] = serde_json::json!([
            {"name": "albums", "query": "query { albums { id } }", "twin": "albums"},
            {
                "name": "albums_mcp",
                "endpoint": "/mcp",
                "body": {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "query_albums", "arguments": {"limit": 50}, "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}}
                },
                "headers": {
                    "MCP-Protocol-Version": "2026-07-28",
                    "Mcp-Method": "tools/call",
                    "Mcp-Name": "query_albums"
                },
                "twin": "albums"
            },
            {
                "name": "list",
                "endpoint": "/mcp",
                "body": {"jsonrpc": "2.0", "id": "l", "method": "tools/list", "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}}},
                "headers": {"mcp-protocol-version": "2026-07-28", "mcp-method": "tools/list"}
            }
        ]);
        v
    }

    #[test]
    fn requests_name_their_own_endpoint_and_carry_a_json_rpc_body() {
        let w = parse(with_twins()).unwrap();
        let [graphql, call, list] = &w.requests[..] else {
            panic!("three requests");
        };
        assert_eq!(w.endpoint_of(graphql), "/graphql");
        assert_eq!(w.endpoint_of(call), "/mcp");
        assert_eq!(
            (graphql.kind(), call.kind(), list.kind()),
            (Kind::Graphql, Kind::Mcp, Kind::Mcp)
        );
        assert_eq!(
            call.body.as_ref().unwrap()["params"]["name"],
            "query_albums"
        );
        assert_eq!(
            w.twins().unwrap(),
            [Twin {
                name: "albums".into(),
                graphql: 0,
                mcp: 1
            }]
        );
        assert!(parse(minimal()).unwrap().twins().unwrap().is_empty());
    }

    #[test]
    fn mcp_request_mistakes_are_refused() {
        let cases: [(&str, serde_json::Value); 16] = [
            ("/requests/1/endpoint", "mcp".into()),
            ("/requests/1/body/params/_meta", "x".into()),
            (
                "/requests/1/headers/MCP-Protocol-Version",
                "2025-06-18".into(),
            ),
            ("/requests/1/body/params/name", 5.into()),
            ("/requests/1/headers/mcp-method", "tools/call".into()),
            ("/requests/1/query", "query { a }".into()),
            ("/requests/1/variables", serde_json::json!({"a": 1})),
            ("/requests/1/body", serde_json::json!([1])),
            ("/requests/1/body/jsonrpc", "1.0".into()),
            ("/requests/1/body/id", serde_json::Value::Null),
            ("/requests/1/body/method", 3.into()),
            ("/requests/1/headers/Mcp-Method", "tools/list".into()),
            ("/requests/1/headers/Mcp-Name", "query_tracks".into()),
            ("/requests/1/headers/MCP-Protocol-Version", "".into()),
            ("/requests/0/twin", "other".into()),
            ("/requests/2/twin", "albums".into()),
        ];
        for (pointer, bad) in cases {
            let mut v = with_twins();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            v.pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(key.to_string(), bad);
            assert!(parse(v).is_err(), "{pointer} was accepted");
        }
        // Neither a query nor a body.
        let mut v = with_twins();
        v["requests"][0].as_object_mut().unwrap().remove("query");
        assert!(parse(v).is_err(), "a request without query or body");
        // A missing header.
        let mut v = with_twins();
        v["requests"][1]["headers"]
            .as_object_mut()
            .unwrap()
            .remove("Mcp-Name");
        assert!(parse(v).is_err(), "a tools/call without Mcp-Name");
        // Two GraphQL twins.
        let mut v = with_twins();
        v["requests"][1] = serde_json::json!({"name": "b", "query": "q", "twin": "albums"});
        assert!(parse(v).is_err(), "two GraphQL twins");
    }

    /// What the server checks itself, or does not check, is left to it.
    #[test]
    fn mcp_checks_go_no_further_than_the_server_s() {
        // The base64 form of Mcp-Name is the server's to decode.
        let mut v = with_twins();
        v["requests"][1]["headers"]["Mcp-Name"] = "=?base64?cXVlcnlfYWxidW1z?=".into();
        parse(v).unwrap();
        // Only tools/call and resources/read carry Mcp-Name.
        let mut v = with_twins();
        v["requests"][2]["body"]["params"]["name"] = "anything".into();
        parse(v).unwrap();
        // A resources/read is named by its URI.
        let mut v = with_twins();
        v["requests"][2]["body"]["method"] = "resources/read".into();
        v["requests"][2]["headers"]["mcp-method"] = "resources/read".into();
        v["requests"][2]["body"]["params"]["uri"] = "mokeql://schema".into();
        v["requests"][2]["body"]["params"]["name"] = "schema".into();
        assert!(
            parse(v.clone()).is_err(),
            "a resources/read without Mcp-Name"
        );
        v["requests"][2]["headers"]["mcp-name"] = "schema".into();
        assert!(
            parse(v.clone()).is_err(),
            "Mcp-Name compared with params.name"
        );
        v["requests"][2]["headers"]["mcp-name"] = "mokeql://schema".into();
        parse(v).unwrap();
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
            let w = Workload::read_in(&path, &root).unwrap();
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
            let w = Workload::read_in(&path, &root).unwrap();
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

    #[test]
    fn a_synthetic_engine_is_checked_and_composes() {
        let workload = |synthetic: serde_json::Value, role: &str| -> anyhow::Result<Workload> {
            let w: Workload = serde_json::from_value(serde_json::json!({
                "name": "w", "endpoint": "/mcp",
                "requests": [{"name": "r", "query": "{ a }", "user": "u"}],
                "users": [{"name": "u", "role": role}],
                "jwt": {"hs256_key": "k", "claims_namespace": "claims"},
                "warmup": {"seconds": 1}, "measure": {"seconds": 1},
                "profiles": [{"name": "p", "concurrency": 1, "engine_cores": "one"}],
                "stack": {"engine": {
                    "metadata": [], "synthetic": synthetic,
                    "authn_config": "a.json", "port": 3000
                }}
            }))?;
            w.check()?;
            Ok(w)
        };
        let w = workload(
            serde_json::json!({"models": 3, "roles": 2, "permissions": "light"}),
            "role01",
        )
        .unwrap();
        let synthetic = w.stack.unwrap().engine.synthetic.unwrap();
        let composed = crate::metadata::compose(&[synthetic.generate().unwrap()]).unwrap();
        assert_eq!(composed["subgraphs"][0]["name"], "default");
        // The default permission shape is the generator's.
        assert_eq!(
            workload(serde_json::json!({"models": 3, "roles": 2}), "admin")
                .unwrap()
                .stack
                .unwrap()
                .engine
                .synthetic
                .unwrap()
                .permissions,
            synthetic_supergraph::Permissions::Heavy
        );
        for (synthetic, role) in [
            // No such role in two roles (admin, role01).
            (serde_json::json!({"models": 3, "roles": 2}), "role02"),
            (serde_json::json!({"models": 0, "roles": 2}), "admin"),
            (
                serde_json::json!({"models": 3, "roles": 2, "permissions": "medium"}),
                "admin",
            ),
        ] {
            assert!(
                workload(synthetic.clone(), role).is_err(),
                "{synthetic} {role}"
            );
        }
    }

    /// The `tools/list` workloads (#105) differ only in their model count:
    /// the same requests, users, phases and profiles on the light synthetic
    /// supergraph with 10 roles; and the chinook one has the same phases and
    /// profiles on chinook's metadata.
    #[test]
    fn the_tools_list_workloads_differ_only_in_their_model_count() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("workloads");
        let file = |name: &str| dir.join(format!("mcp_tools_list_{name}.json"));
        let raw = |name: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(file(name)).unwrap()).unwrap()
        };
        let same = ["requests", "users", "jwt", "warmup", "measure", "profiles"];
        let base = raw("50m");
        for (name, models) in [("50m", 50), ("500m", 500), ("2000m", 2_000)] {
            let w = raw(name);
            for key in same {
                assert_eq!(w[key], base[key], "{name}: {key}");
            }
            assert_eq!(
                w["stack"]["engine"]["synthetic"],
                serde_json::json!({"models": models, "roles": 10, "permissions": "light"}),
                "{name}"
            );
            // Every request is a list method, each sent as its own user.
            let w = Workload::read_in(&file(name), &dir.join("../../..")).unwrap();
            for request in &w.requests {
                assert_eq!(request.kind(), Kind::Mcp, "{}", request.name);
                assert!(w.user_of(request).is_some(), "{}", request.name);
            }
        }
        let chinook = raw("chinook");
        for key in ["warmup", "measure", "profiles"] {
            assert_eq!(chinook[key], base[key], "chinook: {key}");
        }
        assert!(chinook.get("users").is_none());
    }

    /// The MCP twins workload (#104) measures chinook's queries on chinook's
    /// stack and metadata: its GraphQL requests are chinook's, unchanged, and
    /// each has an MCP twin; its one-core profiles are chinook's.
    #[test]
    fn the_mcp_twins_are_chinook_s_queries_on_chinook_s_stack() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("workloads");
        let read = |name: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap()
        };
        let (chinook, twins) = (read("chinook.json"), read("mcp_twins.json"));
        assert_eq!(twins["stack"], chinook["stack"]);
        assert_eq!(
            (&twins["warmup"], &twins["measure"]),
            (&chinook["warmup"], &chinook["measure"])
        );
        for name in ["one-core-c1", "one-core-c8"] {
            let profile = |w: &serde_json::Value| {
                w["profiles"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["name"] == name)
                    .cloned()
                    .unwrap_or_else(|| panic!("no profile {name}"))
            };
            assert_eq!(profile(&twins), profile(&chinook));
        }
        let w = Workload::read(&dir.join("mcp_twins.json")).unwrap();
        // Shuffled, so no MCP twin always follows its GraphQL twin (#143).
        assert_eq!(w.order, Order::Shuffled);
        let twin_list = w.twins().unwrap();
        let named: BTreeSet<&str> = twin_list.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            named,
            BTreeSet::from([
                "album_by_id",
                "albums_artist_50",
                "tracks_50",
                "tracks_by_album"
            ])
        );
        for twin in &twin_list {
            // The GraphQL side is chinook's request of the same name, as it is.
            let graphql = serde_json::to_value(&w.requests[twin.graphql]).unwrap();
            assert_eq!(graphql["name"], twin.name.as_str());
            let theirs = chinook["requests"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == twin.name.as_str())
                .unwrap();
            for field in ["query", "variables", "operation_name"] {
                assert_eq!(
                    graphql.get(field).filter(|v| !v.is_null()),
                    theirs.get(field),
                    "{}: {field}",
                    twin.name
                );
            }
            let mcp = &w.requests[twin.mcp];
            assert_eq!(w.endpoint_of(mcp), "/mcp");
            assert_eq!(mcp.body.as_ref().unwrap()["method"], "tools/call");
        }
        assert!(
            w.profile(Some("one-core-c8-alone"))
                .unwrap()
                .alone
                .is_some(),
            "the throughput profile runs each request alone"
        );
    }

    fn with_a_pair() -> serde_json::Value {
        let mut v = minimal();
        v["requests"] = serde_json::json!([
            {"name": "text", "query": "query Q { a }", "variables": {"n": 1}},
            {"name": "by_id", "query": "query Q { a }", "variables": {"n": 1}, "send": "persisted", "pair_of": "text"}
        ]);
        v
    }

    #[test]
    fn a_request_by_id_pairs_with_its_text_twin() {
        let w = parse(with_a_pair()).unwrap();
        assert_eq!(w.requests[0].send, SendAs::Text);
        assert_eq!(w.requests[1].send, SendAs::Persisted);
        assert_eq!(w.pairs(), [("by_id".to_string(), "text".to_string())]);
        // `send` and `pair_of` are written only when set.
        let json = serde_json::to_value(&w.requests[0]).unwrap();
        assert!(json.get("send").is_none() && json.get("pair_of").is_none());
        assert_eq!(
            serde_json::to_value(&w.requests[1]).unwrap()["send"],
            "persisted"
        );
    }

    #[test]
    fn pair_mistakes_are_refused() {
        let cases: [(&str, serde_json::Value); 6] = [
            ("/requests/1/pair_of", "nope".into()),
            ("/requests/1/send", "text".into()),
            ("/requests/0/send", "persisted".into()),
            ("/requests/1/query", "query R { a }".into()),
            ("/requests/1/variables", serde_json::json!({"n": 2})),
            ("/requests/1/endpoint", "/other".into()),
        ];
        for (pointer, bad) in cases {
            let mut v = with_a_pair();
            let (request, field) = pointer
                .strip_prefix("/requests/")
                .and_then(|p| p.split_once('/'))
                .unwrap();
            v["requests"][request.parse::<usize>().unwrap()][field] = bad;
            assert!(parse(v).is_err(), "{pointer} was accepted");
        }
        let mut v = with_a_pair();
        v["requests"][1]["send"] = "carrier-pigeon".into();
        assert!(parse(v).is_err());
    }

    fn with_open_loop() -> serde_json::Value {
        let mut v = with_draws_and_users();
        v["open_loop"] = serde_json::json!({
            "sessions": 10,
            "rate_per_session": 0.1,
            "engine_cores": "all",
            "roles": [{"role": "artist", "session_variables": {"x-mokeql-artist-id": {"from": 1, "to": 22}}}]
        });
        v
    }

    #[test]
    fn an_open_loop_reads_with_its_defaults() {
        let w = parse(with_open_loop()).unwrap();
        let open = w.open_loop.unwrap();
        assert_eq!(open.http, Http::Http1);
        assert!((open.zipf_exponent - 1.0).abs() < f64::EPSILON);
        assert_eq!(open.steps, Steps::default());
        assert_eq!(open.idle_seconds, 5);
        assert_eq!(
            open.roles[0].session_variables["x-mokeql-artist-id"],
            Pick::Range { from: 1, to: 22 }
        );
        assert!(parse(minimal()).unwrap().open_loop.is_none());
    }

    #[test]
    fn open_loop_mistakes_are_refused() {
        let cases: [(&str, serde_json::Value); 9] = [
            ("/open_loop/sessions", 0.into()),
            ("/open_loop/rate_per_session", 0.into()),
            ("/open_loop/roles", serde_json::json!([])),
            ("/open_loop/http", "http3".into()),
            (
                "/open_loop/roles/0/session_variables",
                serde_json::json!({"x-mokeql-a": {"from": 5, "to": 1}}),
            ),
            (
                "/open_loop/roles/0/session_variables",
                serde_json::json!({"x-mokeql-a": {"values": []}}),
            ),
            (
                "/open_loop/roles/0/session_variables",
                serde_json::json!({"x-mokeql-role": {"values": ["admin"]}}),
            ),
            (
                "/open_loop/steps",
                serde_json::json!({"percents": [], "seconds": 60}),
            ),
            (
                "/open_loop/steps",
                serde_json::json!({"percents": [10], "seconds": 0}),
            ),
        ];
        for (pointer, bad) in cases {
            let mut v = with_open_loop();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            v.pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(key.to_string(), bad);
            assert!(parse(v).is_err(), "{pointer} was accepted");
        }
        let mut v = with_open_loop();
        v["open_loop"]["roles"] = serde_json::json!([
            {"role": "a", "session_variables": {}},
            {"role": "a", "session_variables": {}}
        ]);
        assert!(parse(v).is_err(), "two roles called a");
        let mut v = with_open_loop();
        v["requests"][0]["send"] = "persisted".into();
        assert!(parse(v).is_err(), "a request sent by id");
        let mut v = with_open_loop();
        v.as_object_mut().unwrap().remove("jwt");
        v.as_object_mut().unwrap().remove("users");
        assert!(parse(v).is_err(), "an open loop without jwt");
    }

    /// Every `sessionVariable` a permission filter reads.
    fn session_variables_in(filter: &serde_json::Value, out: &mut BTreeSet<String>) {
        match filter {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    match (key.as_str(), value) {
                        ("sessionVariable", serde_json::Value::String(name)) => {
                            out.insert(name.clone());
                        }
                        _ => session_variables_in(value, out),
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    session_variables_in(item, out);
                }
            }
            _ => {}
        }
    }

    /// spec 02, "The fleet workload": 10 roles with a Zipf spread of
    /// exponent 1, 0.1 req/s per session, the five chinook queries on
    /// `/graphql`, one sending in 10 fresh. In the metadata, every role has
    /// permissions on every model and type, filters rows on exactly the
    /// session variables its sessions draw, and no two roles filter alike.
    #[test]
    fn the_fleet_workload_s_roles_each_filter_rows_their_own_way() {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = crate_dir.join("../..");
        let w = Workload::read_in(&crate_dir.join("workloads/fleet.json"), &root).unwrap();
        let open = w.open_loop.as_ref().unwrap();
        assert_eq!(open.roles.len(), 10);
        assert!((open.zipf_exponent - 1.0).abs() < f64::EPSILON);
        assert!((open.rate_per_session - 0.1).abs() < f64::EPSILON);
        let chinook = Workload::read_in(&crate_dir.join("workloads/chinook.json"), &root).unwrap();
        let names = |w: &Workload| {
            w.requests
                .iter()
                .map(|r| r.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&w), names(&chinook));
        for request in &w.requests {
            assert_eq!(w.endpoint_of(request), "/graphql");
            let fresh: Vec<u64> = request
                .draw
                .values()
                .filter_map(|d| d.fresh.map(|f| f.one_in))
                .collect();
            assert_eq!(fresh, [10], "{}", request.name);
        }

        let stack = w.stack.as_ref().unwrap();
        let metadata: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(&stack.engine.metadata[0])).unwrap(),
        )
        .unwrap();
        let objects = metadata["subgraphs"][0]["objects"].as_array().unwrap();
        let mut filters: BTreeMap<&str, Vec<&serde_json::Value>> = BTreeMap::new();
        for object in objects {
            let kind = object["kind"].as_str().unwrap_or_default();
            if kind != "ModelPermissions" && kind != "TypePermissions" {
                continue;
            }
            let permissions = object["definition"]["permissions"].as_array().unwrap();
            for role in &open.roles {
                let found = permissions
                    .iter()
                    .find(|p| p["role"] == role.role.as_str())
                    .unwrap_or_else(|| panic!("{kind} has no role {}", role.role));
                if kind == "ModelPermissions" {
                    filters
                        .entry(role.role.as_str())
                        .or_default()
                        .push(&found["select"]["filter"]);
                }
            }
        }
        for role in &open.roles {
            let mut read = BTreeSet::new();
            for filter in &filters[role.role.as_str()] {
                session_variables_in(filter, &mut read);
            }
            let drawn: BTreeSet<String> = role.session_variables.keys().cloned().collect();
            assert_eq!(read, drawn, "role {}", role.role);
        }
        let distinct: BTreeSet<String> = filters
            .values()
            .map(|f| serde_json::to_string(f).unwrap())
            .collect();
        assert_eq!(distinct.len(), open.roles.len(), "two roles filter alike");
    }

    #[test]
    fn a_query_file_is_read_into_the_query() {
        let dir = std::env::temp_dir().join(format!("harness-query-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("q.graphql"), "query Q { a }\n").unwrap();
        let mut v = minimal();
        v["requests"] = serde_json::json!([{"name": "a", "query_file": "q.graphql"}]);
        std::fs::write(dir.join("w.json"), v.to_string()).unwrap();
        let w = Workload::read_in(&dir.join("w.json"), &dir).unwrap();
        assert_eq!(w.requests[0].query.as_deref(), Some("query Q { a }\n"));

        v["requests"][0]["query"] = "query Q { b }".into();
        std::fs::write(dir.join("w.json"), v.to_string()).unwrap();
        assert!(
            Workload::read_in(&dir.join("w.json"), &dir).is_err(),
            "both"
        );
        v["requests"][0]["query_file"] = "missing.graphql".into();
        v["requests"][0]["query"] = serde_json::Value::Null;
        std::fs::write(dir.join("w.json"), v.to_string()).unwrap();
        assert!(
            Workload::read_in(&dir.join("w.json"), &dir).is_err(),
            "missing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
