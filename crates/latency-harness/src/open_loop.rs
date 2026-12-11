//! The open loop (spec 02, "High concurrency"; ADR 0020): many generated
//! [sessions](crate::sessions), each holding its own connection, offering
//! load on a schedule whether or not earlier requests have answered.
//!
//! A run goes:
//!
//! 1. **Limits.** The harness's file-descriptor limit (and the engine's,
//!    given its pid) must allow every session a connection, and the run
//!    says how many local source addresses its connections need: one
//!    address has `ip_local_port_range` ports towards one destination.
//!    Towards a loopback engine it uses `127.0.0.1` and up by itself.
//! 2. **Role check.** For each role, its first session sends every request
//!    once, with each drawn variable's first value; two roles whose answers
//!    are all the same are reported, and fail the run.
//! 3. **Warm-up** on one connection (the workload's `warmup`), which is
//!    then closed. RSS is read at zero connections.
//! 4. **Connect.** Every session opens its connection (HTTP/1.1 keep-alive,
//!    or HTTP/2 with prior knowledge), sends one request and stays idle for
//!    `idle_seconds`. RSS is read again: spec 02 H3's memory per session.
//! 5. **Steps.** Each step offers a percentage of the stated rate: every
//!    session sends with exponential gaps at its share of the step's rate,
//!    one request at a time on its connection. Each request is timed from
//!    its **scheduled** start to its last response byte, so a stalled
//!    engine shows in the tail (no coordinated omission). A request belongs
//!    to the step it was scheduled in. RSS and the open connections are
//!    read at each step's end, and the verified-token cache's own counters
//!    from each node's `/metrics` before the first step and at each step's
//!    end ([`crate::cache_stats`]).
//! 6. **Idle again** for `idle_seconds`, RSS read a last time (H3's leak
//!    check), and the connections closed.
//!
//! A `503` is **shed**, counted with its latency apart and not as an error;
//! with it, what the engine's admission control says of it (#164): its
//! `Retry-After`, its reason header and its server-side time from
//! `Server-Timing`, and of an admitted request that waited for its permit,
//! its `admission_wait`.
//! a timeout, a reset connection, any other status, or a `200` with
//! `errors` is an error, as in the closed loop. A connection the load
//! generator could not set up on its own side, before it reached the
//! engine (no socket, or no source port to bind: `Address already in use`
//! while the previous run's ports are in TIME_WAIT), is the **load
//! generator's failure** ([`is_load_generator_failure`], #184): counted
//! apart, never as an error of the engine.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rates, counts and durations far below the limits of the casts"
)]

use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HOST, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::draw::{self, Choice, Sending};
use crate::load::{self, Form, Sampling, Shared, keep_error_sample, response_error};
use crate::memory::{self, MemoryReport, Reading};
use crate::otlp::{Keep, Receiver};
use crate::report::Latency;
use crate::sessions::{Sessions, unit};
use crate::stages::{Shape, StepStages, TracedRequest, step_stages, traceparent};
use crate::stats::Summary;
use crate::workload::{Http, Kind, OpenLoop, Phase, Steps, Workload};

/// How many sessions connect at once. Few, so the requests in flight
/// while they connect leave little memory behind in the idle reading (64
/// requests in flight weigh about 0.1 KiB per session at 50,000 sessions).
const CONNECT_AT_ONCE: usize = 64;

/// How long one request may take before it is an error.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How [`Ctx::connect`] words each failure on the load generator's own side
/// of a connection, before any packet reaches the engine: making the
/// socket, setting it up, and binding its source address.
const NO_SOCKET: &str = "could not make a socket";
const NO_REUSEADDR: &str = "could not set SO_REUSEADDR";
const NO_BIND: &str = "could not bind";

/// Whether `error` is the load generator's own failure, not the engine's
/// (#184): it could not make or bind a socket of its own, as when a run's
/// source ports are still in TIME_WAIT from the run before (`could not
/// bind 127.0.0.1: Address already in use (os error 98)`). Such a session
/// never reached the engine. Every other error, a refused or reset
/// connection included, is the engine's side.
pub fn is_load_generator_failure(error: &str) -> bool {
    [NO_SOCKET, NO_REUSEADDR, NO_BIND]
        .iter()
        .any(|local| error.starts_with(local))
}

/// The load generator's own failures ([`is_load_generator_failure`]) in a
/// phase or a run: an infrastructure failure, counted apart from `errors`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadGeneratorErrors {
    pub count: u64,
    pub samples: Vec<String>,
}

impl LoadGeneratorErrors {
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn add(&mut self, error: String) {
        self.count += 1;
        keep_error_sample(&mut self.samples, error);
    }

    /// Adds `other`'s count and samples to these.
    pub fn merge(&mut self, other: &Self) {
        self.count += other.count;
        for sample in &other.samples {
            keep_error_sample(&mut self.samples, sample.clone());
        }
    }
}

/// What the command line may change in the workload's `open_loop`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Overrides {
    /// Sessions to generate (default: the workload's `open_loop.sessions`).
    #[arg(long)]
    pub sessions: Option<u64>,
    /// The stated rate, 100 % of every step, in requests per second
    /// (default: sessions × `open_loop.rate_per_session`).
    #[arg(long)]
    pub rate: Option<f64>,
    /// The steps, as percentages of the stated rate, such as `10,20,30`
    /// (default: the workload's).
    #[arg(long, value_delimiter = ',')]
    pub steps: Vec<u32>,
    /// Seconds per step (default: the workload's).
    #[arg(long)]
    pub step_seconds: Option<u64>,
    /// The sessions' HTTP version (default: the workload's).
    #[arg(long, value_enum)]
    pub http: Option<Http>,
    /// Seconds every session stays idle before memory is read (default:
    /// the workload's).
    #[arg(long)]
    pub idle_seconds: Option<u64>,
    /// The engine's process id: its RSS is read from `/proc` (Linux).
    #[arg(long)]
    pub engine_pid: Option<u32>,
    /// A local address to open connections from; repeatable. Without it,
    /// none when one address has ports enough, else `127.0.0.1` and up
    /// towards a loopback engine.
    #[arg(long = "source-address")]
    pub source_addresses: Vec<IpAddr>,
    /// Skip the check that every role's answers differ.
    #[arg(long)]
    pub skip_role_check: bool,
    /// Another engine node, by its base URL; repeatable. Each session then
    /// holds one connection to every node (`--url` and these), and the
    /// requests go to the nodes in turn, round robin over all the run's
    /// requests (spec 02 H5: per request, not per session), as a
    /// round-robin balancer in front of them would send them.
    #[arg(long = "node-url")]
    pub node_urls: Vec<String>,
    /// Before the reading at zero connections, fill the engine's
    /// verified-token cache to its default bound with distinct valid tokens
    /// of sessions past the run's own (ADR 0020 section 3: H3 is measured
    /// again with the cache full).
    #[arg(long)]
    pub fill_token_cache: bool,
    /// Number the sessions from this one (default 0), so a run can send
    /// the sessions past another run's: H6's refused sessions, sent apart
    /// from the connected ones (#183).
    #[arg(long, default_value_t = 0)]
    pub first_session: u64,
    /// Lead a run that another follows (#183): write `connected` in this
    /// folder once every session has connected, and `start`, the steps'
    /// start on the wall clock, once it is set.
    #[arg(long, value_name = "DIR", conflicts_with = "follow")]
    pub lead: Option<PathBuf>,
    /// Follow the run that leads with this folder (#183): no warm-up and no
    /// `/metrics`; connect once its `connected` is there, and start the
    /// steps at its `start`, so both runs' steps are the same seconds.
    #[arg(long, value_name = "DIR")]
    pub follow: Option<PathBuf>,
}

impl Overrides {
    /// The arguments that give these overrides to `run`, but the pid.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut put = |name: &str, value: String| {
            args.push(name.to_string());
            args.push(value);
        };
        if let Some(n) = self.sessions {
            put("--sessions", n.to_string());
        }
        if let Some(rate) = self.rate {
            put("--rate", rate.to_string());
        }
        if !self.steps.is_empty() {
            let steps: Vec<String> = self.steps.iter().map(u32::to_string).collect();
            put("--steps", steps.join(","));
        }
        if let Some(s) = self.step_seconds {
            put("--step-seconds", s.to_string());
        }
        if let Some(http) = self.http {
            put(
                "--http",
                match http {
                    Http::Http1 => "http1",
                    Http::Http2 => "http2",
                }
                .into(),
            );
        }
        if let Some(s) = self.idle_seconds {
            put("--idle-seconds", s.to_string());
        }
        for address in &self.source_addresses {
            put("--source-address", address.to_string());
        }
        if self.skip_role_check {
            args.push("--skip-role-check".into());
        }
        for url in &self.node_urls {
            args.push("--node-url".into());
            args.push(url.clone());
        }
        if self.fill_token_cache {
            args.push("--fill-token-cache".into());
        }
        if self.first_session > 0 {
            args.extend(["--first-session".into(), self.first_session.to_string()]);
        }
        if let Some(dir) = &self.lead {
            args.extend(["--lead".into(), dir.display().to_string()]);
        }
        if let Some(dir) = &self.follow {
            args.extend(["--follow".into(), dir.display().to_string()]);
        }
        args
    }
}

/// Two runs started together (#183): the one that leads writes, in a folder
/// both are given, `connected` once its sessions have connected and `start`
/// once its steps' start is set; the one that follows connects after the
/// first and starts its steps at the second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartSync {
    Lead(PathBuf),
    Follow(PathBuf),
}

/// The file the leading run writes once every session has connected.
pub const CONNECTED_FILE: &str = "connected";
/// The file that holds the steps' start, in ns since the Unix epoch.
pub const START_FILE: &str = "start";
/// How long a following run waits for each of the leading run's files.
pub const FOLLOW_WAIT: Duration = Duration::from_secs(1_800);

/// `at` on the wall clock, in ns since the Unix epoch, given the same
/// moment `now` on both clocks.
pub fn wall_ns(at: Instant, now: Instant, now_wall: std::time::SystemTime) -> u128 {
    let since_epoch = now_wall
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    if at >= now {
        since_epoch + at.duration_since(now).as_nanos()
    } else {
        since_epoch.saturating_sub(now.duration_since(at).as_nanos())
    }
}

/// [`wall_ns`] back: the instant at `ns` since the Unix epoch, given the
/// same moment `now` on both clocks.
pub fn instant_of(ns: u128, now: Instant, now_wall: std::time::SystemTime) -> Instant {
    let since_epoch = now_wall
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let gap = |d: u128| Duration::from_nanos(u64::try_from(d).unwrap_or(u64::MAX));
    if ns >= since_epoch {
        now + gap(ns - since_epoch)
    } else {
        now.checked_sub(gap(since_epoch - ns)).unwrap_or(now)
    }
}

/// Writes `text` to `name` in `dir` whole: to a file beside it, renamed, so
/// a following run never reads half of it.
fn signal(dir: &Path, name: &str, text: &str) -> anyhow::Result<()> {
    let partial = dir.join(format!(".{name}.partial"));
    std::fs::write(&partial, text)
        .with_context(|| format!("could not write {}", partial.display()))?;
    std::fs::rename(&partial, dir.join(name))
        .with_context(|| format!("could not write {}", dir.join(name).display()))
}

/// Waits for `name` in `dir`, at most [`FOLLOW_WAIT`]; its text.
async fn wait_for_signal(dir: &Path, name: &str) -> anyhow::Result<String> {
    let path = dir.join(name);
    let deadline = Instant::now() + FOLLOW_WAIT;
    loop {
        if let Ok(text) = std::fs::read_to_string(&path) {
            return Ok(text);
        }
        ensure!(
            Instant::now() < deadline,
            "the leading run wrote no {} in {} s",
            path.display(),
            FOLLOW_WAIT.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The engine's verified-token cache (ADR 0020 section 3, #156), as
/// the JWT crate's `verified_token_cache.rs` (crates/auth) sets it
/// (`DEFAULT_MAX_BYTES`, `ENTRY_OVERHEAD_BYTES`, `BYTES_PER_TOKEN_BYTE`,
/// `DEFAULT_MAX_LIFETIME_SECONDS`; that module is private to its crate).
/// The harness fills it to its bound and models its lifetime with these;
/// they must change with it.
pub mod token_cache {
    use std::time::Duration;

    /// The default bound on the weighed size of all entries: 32 MiB.
    pub const BOUND_BYTES: u64 = 32 * 1024 * 1024;
    /// What an entry weighs besides its token.
    pub const ENTRY_BYTES: u64 = 256;
    /// What an entry weighs per byte of its token.
    pub const BYTES_PER_TOKEN_BYTE: u64 = 4;
    /// How long an entry lives after the verification that inserted it
    /// (the token's `exp` is later for every generated session).
    pub const LIFETIME: Duration = Duration::from_secs(30);

    /// The weight of the entry of a token of `token_len` bytes.
    pub fn weight(token_len: usize) -> u64 {
        ENTRY_BYTES + BYTES_PER_TOKEN_BYTE * token_len as u64
    }
}

/// Stage sampling in the steps: one request in `one_in`, traced with a
/// trace id under `prefix`, its spans received on `listen`.
#[derive(Debug, Clone, Copy)]
pub struct StageSampling {
    pub one_in: u64,
    pub prefix: u64,
    pub listen: SocketAddr,
}

/// One open-loop run's settings: the workload's, with the overrides.
#[derive(Debug, Clone)]
pub struct Settings {
    pub sessions: u64,
    pub stated_rps: f64,
    pub steps: Steps,
    pub http: Http,
    pub idle_seconds: u64,
    pub engine_pid: Option<u32>,
    pub source_addresses: Vec<IpAddr>,
    pub check_roles: bool,
    /// The run's index in its profile, for fresh values ([`draw`]).
    pub run: u64,
    pub request_timeout: Duration,
    /// More nodes, besides the URL the run is given.
    pub node_urls: Vec<String>,
    /// Fill the verified-token cache to this many bytes of entries before
    /// the reading at zero connections.
    pub fill_token_cache_bytes: Option<u64>,
    /// Trace some requests of the steps and report their stages.
    pub stages: Option<StageSampling>,
    /// The first session's number: the run sends sessions
    /// `first_session` to `first_session + sessions - 1`.
    pub first_session: u64,
    /// Started together with another run ([`StartSync`]).
    pub sync: Option<StartSync>,
}

impl Settings {
    pub fn new(open_loop: &OpenLoop, overrides: &Overrides, run: u64) -> anyhow::Result<Self> {
        let sessions = overrides.sessions.unwrap_or(open_loop.sessions);
        ensure!(sessions > 0, "--sessions must be at least 1");
        let stated_rps = overrides
            .rate
            .unwrap_or(sessions as f64 * open_loop.rate_per_session);
        ensure!(
            stated_rps.is_finite() && stated_rps > 0.0,
            "the stated rate must be above 0"
        );
        let mut steps = open_loop.steps.clone();
        if !overrides.steps.is_empty() {
            steps.percents.clone_from(&overrides.steps);
        }
        if let Some(seconds) = overrides.step_seconds {
            steps.seconds = seconds;
        }
        steps.check()?;
        ensure!(
            run < draw::MAX_RUNS,
            "run {run}: fresh values repeat after {} runs",
            draw::MAX_RUNS
        );
        Ok(Self {
            sessions,
            stated_rps,
            steps,
            http: overrides.http.unwrap_or(open_loop.http),
            idle_seconds: overrides.idle_seconds.unwrap_or(open_loop.idle_seconds),
            engine_pid: overrides.engine_pid,
            source_addresses: overrides.source_addresses.clone(),
            check_roles: !overrides.skip_role_check,
            run,
            request_timeout: REQUEST_TIMEOUT,
            node_urls: overrides.node_urls.clone(),
            fill_token_cache_bytes: overrides
                .fill_token_cache
                .then_some(token_cache::BOUND_BYTES),
            stages: None,
            first_session: overrides.first_session,
            sync: match (&overrides.lead, &overrides.follow) {
                (Some(dir), None) => Some(StartSync::Lead(dir.clone())),
                (None, Some(dir)) => Some(StartSync::Follow(dir.clone())),
                (None, None) => None,
                (Some(_), Some(_)) => bail!("a run cannot both --lead and --follow"),
            },
        })
    }
}

/// One step of the schedule, its times from the start of the steps.
#[derive(Debug, Clone, PartialEq)]
pub struct StepPlan {
    pub percent: u32,
    /// The step's offered load, in requests per second.
    pub offered_rps: f64,
    /// Each session's mean rate in the step.
    pub per_session_rps: f64,
    pub start: Duration,
    pub end: Duration,
}

/// The steps back to back: step `k` offers `percents[k]` % of
/// `stated_rps`, shared evenly by the sessions.
pub fn plan(stated_rps: f64, sessions: u64, steps: &Steps) -> Vec<StepPlan> {
    let length = Duration::from_secs(steps.seconds);
    steps
        .percents
        .iter()
        .enumerate()
        .map(|(k, &percent)| {
            let offered_rps = stated_rps * f64::from(percent) / 100.0;
            StepPlan {
                percent,
                offered_rps,
                per_session_rps: offered_rps / sessions as f64,
                start: length * k as u32,
                end: length * (k as u32 + 1),
            }
        })
        .collect()
}

/// A session's own random numbers, fixed by the seed and its index.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64, session: u64) -> Self {
        Self(draw::mix(draw::mix(seed ^ 0x0be7_1009) ^ session))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        draw::mix(self.0)
    }

    /// A gap of a Poisson process of `rate` per second: exponential, mean
    /// `1 / rate`.
    pub fn gap(&mut self, rate: f64) -> Duration {
        let u = unit(self.next_u64());
        Duration::from_secs_f64(-(1.0 - u).ln() / rate)
    }

    /// An index below `n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

/// The scheduled starts, from `start` to before `end`, of a session
/// sending at `rate` per second.
pub fn arrivals(rng: &mut Rng, rate: f64, start: Duration, end: Duration) -> Vec<Duration> {
    let mut out = Vec::new();
    let mut t = start;
    loop {
        t += rng.gap(rate);
        if t >= end {
            return out;
        }
        out.push(t);
    }
}

/// How an answer counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// A `503`: the engine refused it to protect the others.
    Shed,
    Error(String),
}

/// What a response says of the engine's admission control (ADR 0020 section
/// 7, #164): read from every `503`, and from the `Server-Timing` of an
/// admitted request whose first stage is `admission_wait`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdmissionSeen {
    /// A `503` that carries `Retry-After`.
    pub retry_after: bool,
    /// A `503`'s reason header (`mokeql_brand::OVERLOAD_REASON_HEADER`).
    pub reason: Option<String>,
    /// `admission_wait` of `Server-Timing`, in ns.
    pub wait_ns: Option<u64>,
    /// A `503`'s `total` of `Server-Timing`: its time in the engine, in ns.
    pub total_ns: Option<u64>,
}

/// The `admission_wait` stage of `Server-Timing`, always first when there.
const ADMISSION_WAIT: &str = "admission_wait";

/// The reason of a `503` refused at the connection bound (ADR 0020 section
/// 4, #165): the engine closes that connection after it, and the record
/// counts it as **refused**, apart from admission control's sheds.
pub const CONNECTION_BOUND: &str = "connection_bound";

impl AdmissionSeen {
    pub fn of(status: StatusCode, headers: &HeaderMap) -> Self {
        let timing = headers
            .get("server-timing")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if status != StatusCode::SERVICE_UNAVAILABLE {
            return Self {
                wait_ns: timing
                    .strip_prefix(ADMISSION_WAIT)
                    .and_then(|rest| rest.strip_prefix(";dur="))
                    .and_then(milliseconds_ns),
                ..Self::default()
            };
        }
        let metric = |name: &str| {
            timing
                .split(", ")
                .find_map(|m| m.strip_prefix(name)?.strip_prefix(";dur="))
                .and_then(milliseconds_ns)
        };
        Self {
            retry_after: headers.contains_key(reqwest::header::RETRY_AFTER),
            reason: headers
                .get(mokeql_brand::OVERLOAD_REASON_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            wait_ns: metric(ADMISSION_WAIT),
            total_ns: metric("total"),
        }
    }
}

/// A `Server-Timing` duration, milliseconds with a fraction, up to a `,`, in ns.
fn milliseconds_ns(text: &str) -> Option<u64> {
    let ms: f64 = text.split(',').next()?.trim().parse().ok()?;
    (ms >= 0.0).then(|| (ms * 1e6).round() as u64)
}

/// A `503` is shed; anything else is judged as the closed loop judges it.
pub fn outcome(kind: Kind, status: StatusCode, body: &[u8]) -> Outcome {
    if status == StatusCode::SERVICE_UNAVAILABLE {
        return Outcome::Shed;
    }
    match response_error(kind, status, body) {
        None => Outcome::Ok,
        Some(error) => Outcome::Error(error),
    }
}

/// Where the engine is.
#[derive(Debug, Clone)]
struct Target {
    addr: SocketAddr,
    authority: String,
    /// The base URL's path, without its trailing `/`.
    prefix: String,
}

impl Target {
    async fn resolve(base_url: &str) -> anyhow::Result<Self> {
        let uri: http::Uri = base_url
            .parse()
            .with_context(|| format!("{base_url} is not a URL"))?;
        ensure!(
            uri.scheme_str() == Some("http"),
            "the open loop speaks plain HTTP, not {base_url}"
        );
        let authority = uri
            .authority()
            .with_context(|| format!("{base_url} has no host"))?;
        let port = authority.port_u16().unwrap_or(80);
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((authority.host(), port))
            .await
            .with_context(|| format!("could not resolve {}", authority.host()))?
            .collect();
        let addr = addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or(addrs.first())
            .copied()
            .with_context(|| format!("{} has no address", authority.host()))?;
        Ok(Self {
            addr,
            authority: authority.to_string(),
            prefix: uri.path().trim_end_matches('/').to_string(),
        })
    }
}

/// The local addresses connections are opened from, `needed` of them at
/// least: the ones given, none when one is enough, or `127.0.0.1` and up
/// towards a loopback engine.
pub fn source_addresses(
    target: IpAddr,
    needed: u64,
    given: &[IpAddr],
) -> anyhow::Result<Vec<IpAddr>> {
    if !given.is_empty() {
        ensure!(
            given.len() as u64 >= needed,
            "the sessions need {needed} source addresses; {} were given",
            given.len()
        );
        return Ok(given.to_vec());
    }
    if needed <= 1 {
        return Ok(Vec::new());
    }
    match target {
        IpAddr::V4(v4) if v4.is_loopback() && needed <= 254 => Ok((0..needed)
            .map(|k| IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1 + k as u8)))
            .collect()),
        _ => bail!(
            "the sessions need {needed} source addresses (each has the ephemeral ports of \
             ip_local_port_range); give them with --source-address"
        ),
    }
}

/// A session's connection: hyper's sending half (its driving half runs
/// in a task of its own, which lowers `open` when the connection ends).
enum Sender {
    H1(http1::SendRequest<Full<Bytes>>),
    H2(http2::SendRequest<Full<Bytes>>),
}

/// What every session task shares.
struct Ctx {
    /// The nodes; one alone without `--node-url`.
    targets: Vec<Target>,
    http: Http,
    shared: Shared,
    kinds: Vec<Kind>,
    paths: Vec<String>,
    /// Connections open now.
    open: Arc<AtomicU64>,
    timeout: Duration,
    /// The node of the next request of the steps, round robin.
    turn: AtomicU64,
    /// Requests of the steps sent so far: which are traced.
    sent: AtomicU64,
    sampling: Option<Sampling>,
    /// The normalized-query cache keys each node has been sent.
    seen: Vec<Mutex<HashSet<u64>>>,
}

/// What a session's request would find in a cache with no bound: the
/// node's normalized-query cache (keyed by role, operation, text and
/// variable values, ADR 0015) and its verified-token cache (keyed by the
/// token, an entry living [`token_cache::LIFETIME`] from its insert).
#[derive(Debug, Clone, Copy, Default)]
struct Ideal {
    tier1_hit: bool,
    token_hit: bool,
}

/// Hits an unbounded cache would have had, out of the requests counted.
#[derive(Debug, Clone, Copy, Default)]
struct Hits {
    requests: u64,
    tier1: u64,
    token: u64,
}

impl Hits {
    fn add(&mut self, ideal: Ideal) {
        self.requests += 1;
        self.tier1 += u64::from(ideal.tier1_hit);
        self.token += u64::from(ideal.token_hit);
    }

    fn report(self) -> Option<IdealHits> {
        (self.requests > 0).then(|| IdealHits {
            requests: self.requests,
            tier1_pct: round1(self.tier1 as f64 * 100.0 / self.requests as f64),
            verified_token_pct: round1(self.token as f64 * 100.0 / self.requests as f64),
        })
    }
}

/// A request ready to send, and what it would find in unbounded caches.
struct Prepared {
    request: http::Request<Full<Bytes>>,
    tier1_hit: bool,
    trace_id: Option<u128>,
}

impl Ctx {
    /// The node of the next request: in turn, over every request.
    fn node(&self) -> usize {
        if self.targets.len() == 1 {
            return 0;
        }
        (self.turn.fetch_add(1, Ordering::Relaxed) % self.targets.len() as u64) as usize
    }

    /// Notes that node `node` is sent `body` as role `role` for request
    /// `index`; `true` when it was sent the same before (a hit).
    fn tier1(&self, node: usize, role: usize, index: usize, body: &[u8]) -> bool {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (role, index, body).hash(&mut hasher);
        let key = hasher.finish();
        self.seen[node]
            .lock()
            .map(|mut seen| !seen.insert(key))
            .unwrap_or(false)
    }

    /// The next sending of request `index` as `session` to `node`, traced
    /// when it is a sampled request of the steps (`steps`).
    fn prepare(
        &self,
        index: usize,
        session: &Session,
        node: usize,
        steps: bool,
    ) -> Result<Prepared, String> {
        let (body, mut headers, _) = self.shared.next(index).map_err(|e| format!("{e:#}"))?;
        let tier1_hit = self.tier1(node, session.role, index, &body);
        let trace_id = match (steps, self.sampling) {
            (true, Some(sampling)) => {
                let n = self.sent.fetch_add(1, Ordering::Relaxed);
                sampling.trace_id(index, n)
            }
            _ => None,
        };
        if let Some(id) = trace_id
            && let Ok(value) = HeaderValue::try_from(traceparent(id, (id as u64) | 1))
        {
            headers.insert(HeaderName::from_static("traceparent"), value);
        }
        Ok(Prepared {
            request: self.request(index, body, headers, &session.bearer, node)?,
            tier1_hit,
            trace_id,
        })
    }

    async fn connect(&self, source: Option<IpAddr>, node: usize) -> Result<Sender, String> {
        let target = &self.targets[node];
        let socket = if target.addr.is_ipv4() {
            tokio::net::TcpSocket::new_v4()
        } else {
            tokio::net::TcpSocket::new_v6()
        }
        .map_err(|e| format!("{NO_SOCKET}: {e}"))?;
        if let Some(ip) = source {
            // A run right after one with as many connections finds most of
            // the address's ports in TIME_WAIT; without this, binding to
            // port 0 skips them and runs out (#135's first run: 1,881 of
            // 50,000 sessions failed so). It is not enough alone: `fleet`
            // also caps TIME_WAIT (`crate::time_wait`, #184).
            socket
                .set_reuseaddr(true)
                .map_err(|e| format!("{NO_REUSEADDR}: {e}"))?;
            socket
                .bind(SocketAddr::new(ip, 0))
                .map_err(|e| format!("{NO_BIND} {ip}: {e}"))?;
        }
        let stream = socket
            .connect(target.addr)
            .await
            .map_err(|e| format!("could not connect: {e}"))?;
        stream
            .set_nodelay(true)
            .map_err(|e| format!("could not set TCP_NODELAY: {e}"))?;
        let io = TokioIo::new(stream);
        let open = self.open.clone();
        let sender = match self.http {
            Http::Http1 => {
                let (sender, connection) = http1::handshake(io)
                    .await
                    .map_err(|e| format!("HTTP/1.1 handshake failed: {e}"))?;
                open.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let _ = connection.await;
                    open.fetch_sub(1, Ordering::Relaxed);
                });
                Sender::H1(sender)
            }
            Http::Http2 => {
                let (sender, connection) = http2::handshake(TokioExecutor::new(), io)
                    .await
                    .map_err(|e| format!("HTTP/2 handshake failed: {e}"))?;
                open.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let _ = connection.await;
                    open.fetch_sub(1, Ordering::Relaxed);
                });
                Sender::H2(sender)
            }
        };
        Ok(sender)
    }

    /// The HTTP request of request `index` to `node` with `body` and
    /// `headers`, as session `bearer`.
    fn request(
        &self,
        index: usize,
        body: Bytes,
        headers: HeaderMap,
        bearer: &HeaderValue,
        node: usize,
    ) -> Result<http::Request<Full<Bytes>>, String> {
        let target = &self.targets[node];
        let path = format!("{}{}", target.prefix, self.paths[index]);
        let uri = match self.http {
            Http::Http1 => path,
            Http::Http2 => format!("http://{}{path}", target.authority),
        };
        let mut request = http::Request::post(uri)
            .body(Full::new(body))
            .map_err(|e| format!("could not build the request: {e}"))?;
        *request.headers_mut() = headers;
        request.headers_mut().insert(AUTHORIZATION, bearer.clone());
        if self.http == Http::Http1 {
            let host = HeaderValue::try_from(target.authority.as_str())
                .map_err(|e| format!("bad host: {e}"))?;
            request.headers_mut().insert(HOST, host);
        }
        Ok(request)
    }

    /// The next sending of request `index`, as `session`, to `node`,
    /// untraced.
    fn next(
        &self,
        index: usize,
        session: &Session,
        node: usize,
    ) -> Result<http::Request<Full<Bytes>>, String> {
        self.prepare(index, session, node, false).map(|p| p.request)
    }

    /// Sends `request` on the session's connection to `node`, opening one
    /// first if it has none; `true` with it when a connection was opened.
    /// On a failure the connection is dropped, so the next sending opens
    /// another. A `200` notes the token as verified there.
    async fn send(
        &self,
        session: &mut Session,
        node: usize,
        request: http::Request<Full<Bytes>>,
    ) -> (Result<(StatusCode, Bytes, AdmissionSeen), String>, bool) {
        let mut opened = false;
        if session.senders[node].is_none() {
            match self.connect(session.source, node).await {
                Ok(sender) => {
                    session.senders[node] = Some(sender);
                    opened = true;
                }
                Err(error) => return (Err(error), false),
            }
        }
        let Some(sender) = session.senders[node].as_mut() else {
            return (Err("no connection".into()), opened);
        };
        let result = match tokio::time::timeout(self.timeout, exchange(sender, request)).await {
            Ok(result) => result,
            Err(_) => Err(format!("timed out after {} s", self.timeout.as_secs())),
        };
        match &result {
            Err(_) => session.senders[node] = None,
            Ok((status, _, _)) if *status == StatusCode::OK => session.verified(node),
            // Refused at the bound: the engine has closed the connection.
            Ok((_, _, seen)) if seen.reason.as_deref() == Some(CONNECTION_BOUND) => {
                session.senders[node] = None;
            }
            Ok(_) => {}
        }
        (result, opened)
    }
}

async fn exchange(
    sender: &mut Sender,
    request: http::Request<Full<Bytes>>,
) -> Result<(StatusCode, Bytes, AdmissionSeen), String> {
    let response = match sender {
        Sender::H1(s) => {
            s.ready()
                .await
                .map_err(|e| format!("the connection is closed: {e}"))?;
            s.send_request(request).await
        }
        Sender::H2(s) => {
            s.ready()
                .await
                .map_err(|e| format!("the connection is closed: {e}"))?;
            s.send_request(request).await
        }
    }
    .map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    let seen = AdmissionSeen::of(status, response.headers());
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|e| format!("reading the response failed: {e}"))?
        .to_bytes();
    Ok((status, body, seen))
}

/// One session: its token and role, where it connects from, its
/// connection to each node, when each node last inserted its token in its
/// verified-token cache, and its random numbers.
struct Session {
    bearer: HeaderValue,
    role: usize,
    source: Option<IpAddr>,
    senders: Vec<Option<Sender>>,
    token_inserted: Vec<Option<Instant>>,
    rng: Rng,
}

impl Session {
    /// Whether `node`'s verified-token cache holds this session's token
    /// now, had it no bound.
    fn token_hit(&self, node: usize) -> bool {
        self.token_inserted[node].is_some_and(|at| at.elapsed() < token_cache::LIFETIME)
    }

    /// `node` verified the token: a miss inserts it, a hit leaves the
    /// entry's insert time as it was (an entry's lifetime runs from it).
    fn verified(&mut self, node: usize) {
        if !self.token_hit(node) {
            self.token_inserted[node] = Some(Instant::now());
        }
    }

    fn connected(&self) -> bool {
        self.senders.iter().all(Option::is_some)
    }
}

/// How long into a step its requests are counted as settled: spec 02 H4
/// (g) asks for p99 back within H2's bound 5 s after the load drops.
pub const SETTLE: Duration = Duration::from_secs(5);

/// What one step (or the connect phase) recorded.
#[derive(Debug, Default)]
struct Record {
    scheduled: u64,
    ok: Vec<u64>,
    /// The successful requests scheduled [`SETTLE`] or more into the step.
    settled: Vec<u64>,
    /// How late the successful requests were sent, past their scheduled
    /// start, in ns ([`StepReport::send_lag_us`]).
    send_lag: Vec<u64>,
    shed: Vec<u64>,
    /// The `503`s' time in the engine, and that less their wait, in ns.
    shed_server: Vec<u64>,
    shed_answer: Vec<u64>,
    shed_without_retry_after: u64,
    shed_reasons: BTreeMap<String, u64>,
    /// The `admission_wait` of admitted requests that waited, in ns.
    waits: Vec<u64>,
    errors: u64,
    error_samples: Vec<String>,
    /// The load generator's own failures (#184), apart from `errors`.
    load_generator: LoadGeneratorErrors,
    /// Connections opened again after one failed.
    reconnects: u64,
    /// `503`s of [`CONNECTION_BOUND`]: connections refused at the bound.
    refused: u64,
    /// The successful requests that were traced.
    traced: Vec<TracedRequest>,
    /// Those whose token the verified-token cache cannot have held
    /// ([`StepStages::jwt_claims_must_miss_us`]).
    must_miss: HashSet<u128>,
    /// Requests sent traced, answered or not.
    sampled: u64,
    hits: Hits,
}

impl Record {
    /// Counts one answer; `true` when it was a success.
    fn add(
        &mut self,
        kind: Kind,
        result: Result<(StatusCode, Bytes, AdmissionSeen), String>,
        latency: Duration,
    ) -> bool {
        let ns = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
        let (outcome, seen) = match result {
            Ok((status, body, seen)) => (outcome(kind, status, &body), seen),
            Err(error) => (Outcome::Error(error), AdmissionSeen::default()),
        };
        match outcome {
            Outcome::Ok => {
                self.ok.push(ns);
                self.waits.extend(seen.wait_ns);
                return true;
            }
            Outcome::Shed => {
                if seen.reason.as_deref() == Some(CONNECTION_BOUND) {
                    self.refused += 1;
                    return false;
                }
                self.shed.push(ns);
                self.shed_without_retry_after += u64::from(!seen.retry_after);
                *self
                    .shed_reasons
                    .entry(seen.reason.unwrap_or_else(|| "none".into()))
                    .or_default() += 1;
                if let Some(total) = seen.total_ns {
                    self.shed_server.push(total);
                    self.shed_answer
                        .push(total.saturating_sub(seen.wait_ns.unwrap_or(0)));
                }
            }
            Outcome::Error(error) if is_load_generator_failure(&error) => {
                self.load_generator.add(error);
            }
            Outcome::Error(error) => {
                self.errors += 1;
                keep_error_sample(&mut self.error_samples, error);
            }
        }
        false
    }

    /// The errors with the load generator's own added in, and their
    /// samples: for the warm-up and the token cache's fill, whose reports
    /// have one count of errors and no measurement to keep apart.
    fn errors_and_load_generator(&self) -> (u64, Vec<String>) {
        let mut samples = self.error_samples.clone();
        for sample in &self.load_generator.samples {
            keep_error_sample(&mut samples, sample.clone());
        }
        (self.errors + self.load_generator.count, samples)
    }
}

/// One open-loop run's result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenLoopReport {
    pub sessions: u64,
    /// The first session's number ([`Settings::first_session`]).
    #[serde(default)]
    pub first_session: u64,
    pub http: Http,
    /// 100 % of the steps, in requests per second.
    pub stated_rps: f64,
    /// Each session's mean rate at 100 %.
    pub rate_per_session_at_100: f64,
    /// Sessions per role, in the workload's order (largest share first).
    pub roles: Vec<RoleSessions>,
    /// Each endpoint's share of the requests, in percent (every request
    /// of the workload is drawn alike).
    pub endpoints_pct: BTreeMap<String, f64>,
    /// The local addresses connections were opened from; empty: the
    /// system's choice.
    pub source_addresses: Vec<IpAddr>,
    /// How many the sessions need, one address having
    /// `ports_per_address` ephemeral ports.
    pub source_addresses_needed: u64,
    pub ports_per_address: u64,
    /// The harness's soft limit on open files, and the engine's, when
    /// `/proc` tells them.
    pub open_files_limit: Option<u64>,
    pub engine_open_files_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_check: Option<RoleCheck>,
    pub warmup: WarmupReport,
    pub connect: ConnectReport,
    /// spec 02 H3; with `--engine-pid` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryReport>,
    pub steps: Vec<StepReport>,
    /// Errors of the connect phase and the steps.
    pub errors: u64,
    /// Every node's base URL, when there is more than one: each session
    /// holds a connection to each, and requests go to them in turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    /// The verified-token cache filled before the reading at zero
    /// connections (`--fill-token-cache`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cache_fill: Option<TokenCacheFill>,
}

/// The verified-token cache filled to its bound: distinct valid tokens of
/// sessions past the run's, one request each, on node 0.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenCacheFill {
    /// The bound filled to, in bytes of weighed entries.
    pub bound_bytes: u64,
    /// Tokens sent, and what their entries weigh together.
    pub tokens: u64,
    pub weighed_bytes: u64,
    /// The sessions whose tokens they were: `first_session` and on.
    pub first_session: u64,
    pub ok: u64,
    pub errors: u64,
    pub error_samples: Vec<String>,
    pub elapsed_s: f64,
}

/// The hit ratios caches with no bound would have had over a step's
/// requests, counted by the harness from what it sent each node: the
/// normalized-query cache (role, operation, text and variable values) and
/// the verified-token cache (the token, each entry living
/// [`token_cache::LIFETIME`] from the miss that inserted it). The bounded
/// caches hit at most this often; the verified-token cache's own counts
/// are `StepReport::token_cache`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdealHits {
    pub requests: u64,
    pub tier1_pct: f64,
    pub verified_token_pct: f64,
}

impl OpenLoopReport {
    /// What makes the run fail: its errors, roles answering alike, and the
    /// load generator's own failures (#184), which are not the engine's but
    /// leave the run short of its sessions or its load.
    pub fn failures(&self) -> u64 {
        self.errors
            + self
                .role_check
                .as_ref()
                .map_or(0, |c| (c.identical_pairs.len() + c.errors.len()) as u64)
            + self.load_generator().count
    }

    /// The load generator's own failures (#184) at connect and in every
    /// step.
    pub fn load_generator(&self) -> LoadGeneratorErrors {
        let mut all = self.connect.load_generator.clone();
        for step in &self.steps {
            all.merge(&step.load_generator);
        }
        all
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleSessions {
    pub role: String,
    pub sessions: u64,
}

/// Whether the roles' rows differ: each role's first session sent every
/// request once with each drawn variable's first value.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleCheck {
    /// The session each role was checked as.
    pub sessions: BTreeMap<String, String>,
    /// Pairs of roles whose answers were the same for every request.
    pub identical_pairs: Vec<[String; 2]>,
    pub errors: Vec<String>,
    /// Roles none of the run's sessions has: not checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without_sessions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmupReport {
    pub requests: u64,
    /// Not counted in the run's errors, as the closed loop's warm-up.
    pub errors: u64,
    pub shed: u64,
    pub error_samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectReport {
    /// Sessions whose connection is open after their first request.
    pub connected: u64,
    /// Sessions whose connection or first request failed.
    pub errors: u64,
    pub shed: u64,
    /// Sessions whose first request was refused at the connection bound,
    /// and their connection closed.
    #[serde(default)]
    pub refused: u64,
    pub error_samples: Vec<String>,
    /// Sessions the load generator could not open a connection for on its
    /// own side (#184): not in `errors`. Absent in reports made before.
    #[serde(default, skip_serializing_if = "LoadGeneratorErrors::is_empty")]
    pub load_generator: LoadGeneratorErrors,
    pub elapsed_s: f64,
    /// Each first request, from connecting to its last byte.
    pub latency_us: Option<Latency>,
    /// Connections open after the idle wait.
    pub connections_open: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepReport {
    pub percent: u32,
    pub offered_rps: f64,
    pub seconds: u64,
    /// Requests scheduled in the step.
    pub scheduled: u64,
    /// Successful ones.
    pub requests: u64,
    pub errors: u64,
    pub error_samples: Vec<String>,
    /// Requests whose connection the load generator could not open on its
    /// own side (#184): not in `errors`. Absent in reports made before.
    #[serde(default, skip_serializing_if = "LoadGeneratorErrors::is_empty")]
    pub load_generator: LoadGeneratorErrors,
    /// `503`s of admission control.
    pub shed: u64,
    /// `503`s of the connection bound ([`CONNECTION_BOUND`]): requests of
    /// sessions refused a connection, each on a connection of its own.
    #[serde(default)]
    pub refused: u64,
    /// The successful requests, from their scheduled start.
    pub latency_us: Option<Latency>,
    /// The shed requests, from their scheduled start.
    pub shed_latency_us: Option<Latency>,
    /// The `503`s by their reason header (`none` without one).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shed_reasons: BTreeMap<String, u64>,
    /// The `503`s without `Retry-After` (spec 02 H4 (b)).
    #[serde(default)]
    pub shed_without_retry_after: u64,
    /// The `503`s' time in the engine: their `Server-Timing` `total`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shed_server_us: Option<Latency>,
    /// The same less each one's `admission_wait`: the time to answer once
    /// shed (H4 (c)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shed_answer_us: Option<Latency>,
    /// Successful requests that waited for an admission permit
    /// (`admission_wait` in `Server-Timing`), and their waits (H4 (a)).
    #[serde(default)]
    pub admitted_after_wait: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_wait_us: Option<Latency>,
    /// Successful requests per second of the step.
    pub goodput_rps: f64,
    /// Connections open at the step's end.
    pub connections_open: u64,
    pub reconnects: u64,
    /// The engine's RSS at the step's end, with `--engine-pid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss: Option<Reading>,
    /// The successful requests scheduled [`SETTLE`] or more into the step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_latency_us: Option<Latency>,
    /// The successful requests, from their scheduled start to when the load
    /// generator began sending them: its own lateness (a timer fired late on
    /// a busy core), or the session's previous request still out. Part of
    /// `latency_us`, and not the engine's (#181).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_lag_us: Option<Latency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ideal_hits: Option<IdealHits>,
    /// The stages of the step's traced requests, with stages on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stages: Option<StepStages>,
    /// The verified-token cache's counts in the step, from the nodes'
    /// `/metrics`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_cache: Option<crate::cache_stats::StepTokenCache>,
}

impl StepReport {
    /// The step's line in the open loop's summary on stderr: its latency
    /// from the scheduled start, the load generator's send lag beside it
    /// (part of that latency, #183), and how its requests were answered.
    pub fn summary(&self) -> String {
        let latency = self.latency_us.as_ref().map_or_else(
            || "no successful requests".to_string(),
            |l| format!("p50 {} us, p95 {} us, p99 {} us", l.p50, l.p95, l.p99),
        );
        let send_lag = self.send_lag_us.as_ref().map_or_else(
            || "no send lag".to_string(),
            |l| format!("send lag p50 {} us, p99 {} us", l.p50, l.p99),
        );
        let load_generator = if self.load_generator.is_empty() {
            String::new()
        } else {
            format!(
                "; the load generator could not open {} connections of its own (infrastructure, \
                 not the engine's)",
                self.load_generator.count
            )
        };
        format!(
            "step {} % ({} req/s offered): {latency}; {send_lag}; {} ok, {} errors, {} shed, \
             {} refused, goodput {} req/s, {} connections{load_generator}",
            self.percent,
            self.offered_rps,
            self.requests,
            self.errors,
            self.shed,
            self.refused,
            self.goodput_rps,
            self.connections_open
        )
    }
}

fn latency(samples: Vec<u64>) -> Option<Latency> {
    Summary::from_samples(samples).map(Latency::from)
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// How many connections fill the verified-token cache.
const FILL_CONNECTIONS: usize = 32;

/// Runs the workload's open loop against the engine at `base_url`, and the
/// other nodes of `settings.node_urls`.
pub async fn run(
    base_url: &str,
    workload: &Workload,
    settings: &Settings,
) -> anyhow::Result<OpenLoopReport> {
    let open_loop = workload
        .open_loop
        .as_ref()
        .context("the workload has no open_loop")?;
    let jwt = workload.jwt.as_ref().context("the workload has no jwt")?;
    let n = settings.sessions;
    let first = settings.first_session;
    let mut urls = vec![base_url.to_string()];
    urls.extend(settings.node_urls.iter().cloned());
    let nodes = urls.len();
    let connections = n * nodes as u64;

    let open_files_limit = memory::open_files_limit_of("self");
    memory::check_files("the harness", open_files_limit, connections)?;
    let engine_open_files_limit = settings
        .engine_pid
        .and_then(|pid| memory::open_files_limit_of(&pid.to_string()));
    memory::check_files("the engine", engine_open_files_limit, n)?;

    let mut targets = Vec::with_capacity(nodes);
    for url in &urls {
        targets.push(Target::resolve(url).await?);
    }
    let ports_per_address = memory::local_ports();
    let needed = memory::addresses_needed(connections, ports_per_address);
    let sources = source_addresses(targets[0].addr.ip(), needed, &settings.source_addresses)?;
    crate::say(&format!(
        "open loop: {n} sessions on {nodes} node(s) over {} source address(es) ({needed} needed), {:?}",
        sources.len().max(1),
        settings.http
    ));

    let receiver = match settings.stages {
        Some(stages) => Some(
            Receiver::start(
                stages.listen,
                Keep {
                    prefix: stages.prefix,
                },
            )
            .await?,
        ),
        None => None,
    };
    let ctx = Arc::new(Ctx {
        shared: Shared::new(workload, settings.run, base_url)?,
        kinds: workload
            .requests
            .iter()
            .map(crate::workload::Request::kind)
            .collect(),
        paths: workload
            .requests
            .iter()
            .map(|r| workload.endpoint_of(r).to_string())
            .collect(),
        targets,
        http: settings.http,
        open: Arc::new(AtomicU64::new(0)),
        timeout: settings.request_timeout,
        turn: AtomicU64::new(0),
        sent: AtomicU64::new(0),
        sampling: settings.stages.map(|s| Sampling {
            one_in: s.one_in,
            prefix: s.prefix,
        }),
        seen: (0..nodes).map(|_| Mutex::new(HashSet::new())).collect(),
    });
    let sessions = Sessions::new(open_loop, workload.seed);
    let started = Instant::now();
    let reading = |at: Instant| -> anyhow::Result<Option<Reading>> {
        settings
            .engine_pid
            .map(|pid| memory::read(pid, at.duration_since(started).as_secs_f64()))
            .transpose()
    };

    let role_check = if settings.check_roles {
        crate::say("checking that every role's answers differ");
        Some(check_roles(&ctx, workload, open_loop, &sessions, jwt, first..first + n).await?)
    } else {
        None
    };

    // A run that follows another (#183) sends no warm-up: the leading run
    // has warmed the node, and holds it at its bound by now.
    let follow = match &settings.sync {
        Some(StartSync::Follow(dir)) => Some(dir.as_path()),
        _ => None,
    };
    ensure!(
        follow.is_none() || settings.fill_token_cache_bytes.is_none(),
        "a run that follows another does not fill the verified-token cache"
    );
    let warmup = if follow.is_some() {
        WarmupReport {
            requests: 0,
            errors: 0,
            shed: 0,
            error_samples: Vec::new(),
        }
    } else {
        crate::say("warming up on one connection");
        let warmup = warm_up(&ctx, workload.warmup, &sessions, jwt, workload.seed, first).await?;
        wait_closed(&ctx.open).await;
        warmup
    };
    let token_cache_fill = match settings.fill_token_cache_bytes {
        Some(bound) => {
            crate::say(&format!(
                "filling the verified-token cache to {bound} bytes of entries"
            ));
            let fill =
                fill_token_cache(&ctx, &sessions, jwt, workload.seed, first + n, bound).await?;
            wait_closed(&ctx.open).await;
            Some(fill)
        }
        None => None,
    };
    let zero = reading(Instant::now())?;

    if let Some(dir) = follow {
        crate::say(&format!(
            "waiting for {}",
            dir.join(CONNECTED_FILE).display()
        ));
        wait_for_signal(dir, CONNECTED_FILE).await?;
    }
    crate::say(&format!("connecting {n} sessions, from session-{first}"));
    let (mut all, connect_record, connect_elapsed) = connect_all(
        &ctx,
        &sessions,
        jwt,
        workload.seed,
        first..first + n,
        &sources,
    )
    .await?;
    if let Some(StartSync::Lead(dir)) = &settings.sync {
        signal(dir, CONNECTED_FILE, "")?;
    }
    tokio::time::sleep(Duration::from_secs(settings.idle_seconds)).await;
    let idle = reading(Instant::now())?;
    let connect = ConnectReport {
        connected: all.iter().filter(|s| s.connected()).count() as u64,
        errors: connect_record.errors,
        shed: connect_record.shed.len() as u64,
        refused: connect_record.refused,
        error_samples: connect_record.error_samples,
        load_generator: connect_record.load_generator,
        elapsed_s: round1(connect_elapsed.as_secs_f64()),
        latency_us: latency(connect_record.ok),
        connections_open: ctx.open.load(Ordering::Relaxed),
    };
    let mut memory = match (settings.engine_pid, zero, idle) {
        (Some(pid), Some(zero), Some(idle)) => Some(MemoryReport::new(
            pid,
            settings.http,
            connect.connected,
            settings.idle_seconds,
            zero,
            idle,
        )),
        _ => None,
    };

    let plans = Arc::new(plan(settings.stated_rps, n, &settings.steps));
    let records: Arc<Vec<Mutex<Record>>> = Arc::new(
        plans
            .iter()
            .map(|_| Mutex::new(Record::default()))
            .collect(),
    );
    let metrics_client = crate::cache_stats::client();
    // A run that follows another leaves `/metrics` to it: the counters are
    // the node's, and its refused connections would not reach them.
    let metrics_urls = Arc::new(if follow.is_some() {
        Vec::new()
    } else {
        urls.clone()
    });
    let cache_start = node_metrics(&metrics_client, &metrics_urls).await;
    // Time to spawn every session task before the first is due: 100 ms,
    // and 1 ms more per 100 sessions (5 s at 500,000). A run that follows
    // another starts its steps at the same moment as the leading run.
    let t0 = match &settings.sync {
        Some(StartSync::Follow(dir)) => {
            let text = wait_for_signal(dir, START_FILE).await?;
            let ns: u128 = text
                .trim()
                .parse()
                .with_context(|| format!("{START_FILE}: not a time: {text}"))?;
            instant_of(ns, Instant::now(), std::time::SystemTime::now())
        }
        Some(StartSync::Lead(dir)) => {
            let t0 = Instant::now() + Duration::from_millis(100 + n / 100);
            let ns = wall_ns(t0, Instant::now(), std::time::SystemTime::now());
            signal(dir, START_FILE, &ns.to_string())?;
            t0
        }
        None => Instant::now() + Duration::from_millis(100 + n / 100),
    };
    let ends: Vec<_> = plans
        .iter()
        .map(|step| {
            let open = ctx.open.clone();
            let at = t0 + step.end;
            let (client, urls) = (metrics_client.clone(), metrics_urls.clone());
            let pid = settings.engine_pid;
            tokio::spawn(async move {
                tokio::time::sleep_until(at).await;
                let rss = pid.and_then(|pid| {
                    memory::read(pid, at.duration_since(started).as_secs_f64()).ok()
                });
                let connections_open = open.load(Ordering::Relaxed);
                let cache = node_metrics(&client, &urls).await;
                (connections_open, rss, cache)
            })
        })
        .collect();
    crate::say(&format!(
        "{} steps of {} s, {} % to {} % of {} req/s",
        plans.len(),
        settings.steps.seconds,
        plans.first().map_or(0, |p| p.percent),
        plans.last().map_or(0, |p| p.percent),
        settings.stated_rps
    ));
    let mut tasks = tokio::task::JoinSet::new();
    for session in all.drain(..) {
        let (ctx, plans, records) = (ctx.clone(), plans.clone(), records.clone());
        tasks.spawn(steps_of(ctx, session, plans, t0, records));
    }
    while let Some(done) = tasks.join_next().await {
        all.push(done.context("a session task failed")?);
    }
    let mut step_ends = Vec::new();
    for end in ends {
        step_ends.push(end.await.unwrap_or((0, None, None)));
    }

    tokio::time::sleep(Duration::from_secs(settings.idle_seconds)).await;
    if let (Some(memory), Some(after)) = (memory.as_mut(), reading(Instant::now())?) {
        memory.after_steps(after);
    }
    drop(all);

    let records: Vec<Record> = Arc::try_unwrap(records)
        .map_err(|_| anyhow::anyhow!("a session task outlived its run"))?
        .into_iter()
        .map(|record| record.into_inner().unwrap_or_default())
        .collect();
    let received = match receiver {
        Some(receiver) => {
            let sampled = records.iter().map(|r| r.sampled).sum();
            // The engine exports in batches; wait for the last ones.
            receiver
                .wait_for_roots(sampled, Duration::from_secs(3), Duration::from_secs(60))
                .await;
            Some(receiver.finish().await)
        }
        None => None,
    };
    let shapes: Vec<Shape> = workload.requests.iter().map(Shape::of).collect();
    let one_in = settings.stages.map_or(0, |s| s.one_in);
    let token_cache = crate::cache_stats::steps(cache_start, step_ends.iter().map(|end| end.2));
    let step_ends = step_ends
        .into_iter()
        .zip(token_cache)
        .map(|((open, rss, _), cache)| (open, rss, cache));
    let steps: Vec<StepReport> = plans
        .iter()
        .zip(records)
        .zip(step_ends)
        .map(|((step, record), (connections_open, rss, token_cache))| {
            let seconds = settings.steps.seconds;
            let stages = received.as_ref().map(|r| {
                step_stages(
                    &record.traced,
                    &record.must_miss,
                    &r.traces,
                    &shapes,
                    one_in,
                )
            });
            StepReport {
                percent: step.percent,
                offered_rps: round1(step.offered_rps),
                seconds,
                scheduled: record.scheduled,
                requests: record.ok.len() as u64,
                errors: record.errors,
                error_samples: record.error_samples,
                load_generator: record.load_generator,
                refused: record.refused,
                shed: record.shed.len() as u64,
                goodput_rps: round1(record.ok.len() as f64 / seconds as f64),
                latency_us: latency(record.ok),
                shed_latency_us: latency(record.shed),
                shed_reasons: record.shed_reasons,
                shed_without_retry_after: record.shed_without_retry_after,
                shed_server_us: latency(record.shed_server),
                shed_answer_us: latency(record.shed_answer),
                admitted_after_wait: record.waits.len() as u64,
                admission_wait_us: latency(record.waits),
                connections_open,
                reconnects: record.reconnects,
                rss,
                settled_latency_us: latency(record.settled),
                send_lag_us: latency(record.send_lag),
                ideal_hits: record.hits.report(),
                stages,
                token_cache,
            }
        })
        .collect();
    let errors = connect.errors + steps.iter().map(|s| s.errors).sum::<u64>();

    let mut per_role = vec![0_u64; open_loop.roles.len()];
    for i in first..first + n {
        per_role[sessions.role_index(i)] += 1;
    }
    let mut endpoints_pct: BTreeMap<String, f64> = BTreeMap::new();
    for path in &ctx.paths {
        *endpoints_pct.entry(path.clone()).or_default() += 100.0 / ctx.paths.len() as f64;
    }
    for share in endpoints_pct.values_mut() {
        *share = round1(*share);
    }
    Ok(OpenLoopReport {
        sessions: n,
        first_session: first,
        http: settings.http,
        stated_rps: settings.stated_rps,
        rate_per_session_at_100: settings.stated_rps / n as f64,
        roles: open_loop
            .roles
            .iter()
            .zip(per_role)
            .map(|(r, sessions)| RoleSessions {
                role: r.role.clone(),
                sessions,
            })
            .collect(),
        endpoints_pct,
        source_addresses: sources,
        source_addresses_needed: needed,
        ports_per_address,
        open_files_limit,
        engine_open_files_limit,
        role_check,
        warmup,
        connect,
        memory,
        steps,
        errors,
        nodes: if nodes > 1 { urls } else { Vec::new() },
        token_cache_fill,
    })
}

/// The nodes' `/metrics` readings added up ([`crate::cache_stats::read`]);
/// `None` with no node to read (a run that follows another).
async fn node_metrics(
    client: &reqwest::Client,
    urls: &[String],
) -> Option<crate::cache_stats::Reading> {
    if urls.is_empty() {
        return None;
    }
    crate::cache_stats::read(client, urls).await
}

/// Waits until no connection is open (at most 5 s), then a second more for
/// the engine to see them closed.
async fn wait_closed(open: &AtomicU64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while open.load(Ordering::Relaxed) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
}

fn session(
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    seed: u64,
    index: u64,
    source: Option<IpAddr>,
    nodes: usize,
) -> anyhow::Result<Session> {
    Ok(Session {
        bearer: sessions.bearer(jwt, index)?,
        role: sessions.role_index(index),
        source,
        senders: (0..nodes).map(|_| None).collect(),
        token_inserted: vec![None; nodes],
        rng: Rng::new(seed, index),
    })
}

/// For each role, its first session sends every request once, each drawn
/// variable at its first value; roles whose answers all match are listed.
async fn check_roles(
    ctx: &Ctx,
    workload: &Workload,
    open_loop: &OpenLoop,
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    ids: std::ops::Range<u64>,
) -> anyhow::Result<RoleCheck> {
    let mut check = RoleCheck::default();
    let mut answers: Vec<(String, Vec<Bytes>)> = Vec::new();
    for (k, role) in open_loop.roles.iter().enumerate() {
        let Some(index) = ids.clone().find(|&i| sessions.role_index(i) == k) else {
            check.without_sessions.push(role.role.clone());
            continue;
        };
        let mut s = session(sessions, jwt, workload.seed, index, None, ctx.targets.len())?;
        check
            .sessions
            .insert(role.role.clone(), format!("session-{index}"));
        let mut bodies = Vec::new();
        for (r, request) in workload.requests.iter().enumerate() {
            let first = Sending {
                user: None,
                choices: vec![Choice::Set(0); request.draw.len()],
            };
            let variables = draw::variables(request, &first);
            let body = load::body(request, variables.as_ref(), Form::Text)?;
            ctx.tier1(0, s.role, r, &body);
            let http_request = ctx
                .request(r, body, ctx.shared.headers(r), &s.bearer, 0)
                .map_err(anyhow::Error::msg)?;
            match ctx.send(&mut s, 0, http_request).await.0 {
                Ok((status, answer, _)) => match outcome(ctx.kinds[r], status, &answer) {
                    Outcome::Ok => bodies.push(answer),
                    Outcome::Shed => check
                        .errors
                        .push(format!("role {}, {}: shed", role.role, request.name)),
                    Outcome::Error(e) => check
                        .errors
                        .push(format!("role {}, {}: {e}", role.role, request.name)),
                },
                Err(e) => check
                    .errors
                    .push(format!("role {}, {}: {e}", role.role, request.name)),
            }
        }
        if bodies.len() == workload.requests.len() {
            answers.push((role.role.clone(), bodies));
        }
    }
    for (a, (role_a, bodies_a)) in answers.iter().enumerate() {
        for (role_b, bodies_b) in &answers[a + 1..] {
            if bodies_a == bodies_b {
                check.identical_pairs.push([role_a.clone(), role_b.clone()]);
            }
        }
    }
    Ok(check)
}

/// The workload's warm-up, closed loop on one connection to the first node
/// as session `first`, the requests in turn; the connection is closed
/// after.
async fn warm_up(
    ctx: &Ctx,
    phase: Phase,
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    seed: u64,
    first: u64,
) -> anyhow::Result<WarmupReport> {
    let mut s = session(sessions, jwt, seed, first, None, ctx.targets.len())?;
    let started = Instant::now();
    let mut record = Record::default();
    let mut sent = 0_u64;
    loop {
        let go = match phase {
            Phase::Seconds(seconds) => started.elapsed() < Duration::from_secs(seconds),
            Phase::Requests(n) => sent < n,
        };
        if !go {
            break;
        }
        let index = (sent % ctx.paths.len() as u64) as usize;
        sent += 1;
        let result = match ctx.next(index, &s, 0) {
            Ok(request) => ctx.send(&mut s, 0, request).await.0,
            Err(error) => Err(error),
        };
        record.add(ctx.kinds[index], result, Duration::ZERO);
    }
    let (errors, error_samples) = record.errors_and_load_generator();
    Ok(WarmupReport {
        requests: sent,
        errors,
        shed: record.shed.len() as u64,
        error_samples,
    })
}

/// Fills the first node's verified-token cache: the tokens of sessions
/// `first` and on, as many as their entries fit in `bound` bytes, each sent
/// once, over [`FILL_CONNECTIONS`] connections that are closed after.
async fn fill_token_cache(
    ctx: &Arc<Ctx>,
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    seed: u64,
    first: u64,
    bound: u64,
) -> anyhow::Result<TokenCacheFill> {
    let started = Instant::now();
    let mut bearers = Vec::new();
    let mut weighed = 0;
    let mut index = first;
    loop {
        let bearer = sessions.bearer(jwt, index)?;
        // The engine weighs the token without its `Bearer ` prefix.
        let weight = token_cache::weight(bearer.as_bytes().len().saturating_sub(7));
        if weighed + weight > bound {
            break;
        }
        weighed += weight;
        // With its own role, so the ideal tier 1 model keys its requests as
        // the engine does.
        bearers.push((bearer, sessions.role_index(index)));
        index += 1;
    }
    let fit = bearers.len();
    let record = Arc::new(Mutex::new(Record::default()));
    let per_connection = fit.div_ceil(FILL_CONNECTIONS).max(1);
    let mut tasks = tokio::task::JoinSet::new();
    for (k, part) in bearers.chunks(per_connection).enumerate() {
        let part = part.to_vec();
        let (ctx, record) = (ctx.clone(), record.clone());
        let mut s = session(
            sessions,
            jwt,
            seed,
            first + (k * per_connection) as u64,
            None,
            ctx.targets.len(),
        )?;
        tasks.spawn(async move {
            for (i, (bearer, role)) in part.into_iter().enumerate() {
                (s.bearer, s.role) = (bearer, role);
                let index = i % ctx.paths.len();
                let result = match ctx.next(index, &s, 0) {
                    Ok(request) => ctx.send(&mut s, 0, request).await.0,
                    Err(error) => Err(error),
                };
                if let Ok(mut record) = record.lock() {
                    record.add(ctx.kinds[index], result, Duration::ZERO);
                }
            }
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.context("a task filling the token cache failed")?;
    }
    let record = Arc::try_unwrap(record)
        .map_err(|_| anyhow::anyhow!("a fill task outlived its phase"))?
        .into_inner()
        .unwrap_or_default();
    let (errors, error_samples) = record.errors_and_load_generator();
    Ok(TokenCacheFill {
        bound_bytes: bound,
        tokens: fit as u64,
        weighed_bytes: weighed,
        first_session: first,
        ok: record.ok.len() as u64,
        errors,
        error_samples,
        elapsed_s: round1(started.elapsed().as_secs_f64()),
    })
}

/// Opens the connection to each node of every session of `ids`,
/// `CONNECT_AT_ONCE` sessions at a time, and sends its first request on
/// each.
async fn connect_all(
    ctx: &Arc<Ctx>,
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    seed: u64,
    ids: std::ops::Range<u64>,
    sources: &[IpAddr],
) -> anyhow::Result<(Vec<Session>, Record, Duration)> {
    let started = Instant::now();
    let permits = Arc::new(tokio::sync::Semaphore::new(CONNECT_AT_ONCE));
    let record = Arc::new(Mutex::new(Record::default()));
    let mut tasks = tokio::task::JoinSet::new();
    let n = ids.end.saturating_sub(ids.start);
    for index in ids {
        let source =
            (!sources.is_empty()).then(|| sources[(index % sources.len() as u64) as usize]);
        let mut s = session(sessions, jwt, seed, index, source, ctx.targets.len())?;
        let (ctx, permits, record) = (ctx.clone(), permits.clone(), record.clone());
        tasks.spawn(async move {
            let Ok(_permit) = permits.acquire().await else {
                return s;
            };
            for node in 0..ctx.targets.len() {
                let index = s.rng.below(ctx.paths.len());
                let sent = Instant::now();
                let result = match ctx.next(index, &s, node) {
                    Ok(request) => ctx.send(&mut s, node, request).await.0,
                    Err(error) => Err(error),
                };
                if let Ok(mut record) = record.lock() {
                    record.scheduled += 1;
                    record.add(ctx.kinds[index], result, sent.elapsed());
                }
            }
            s
        });
    }
    let mut all = Vec::with_capacity(usize::try_from(n).unwrap_or(0));
    while let Some(done) = tasks.join_next().await {
        all.push(done.context("a session task failed")?);
    }
    let record = Arc::try_unwrap(record)
        .map_err(|_| anyhow::anyhow!("a connect task outlived its phase"))?
        .into_inner()
        .unwrap_or_default();
    Ok((all, record, started.elapsed()))
}

/// One session through every step: each scheduled start drawn from its
/// exponential gaps, the request built for the next node in turn, then
/// sent at that time or, when the session's last one is still out, as
/// soon as it is answered, and timed from the scheduled start.
async fn steps_of(
    ctx: Arc<Ctx>,
    mut s: Session,
    plans: Arc<Vec<StepPlan>>,
    t0: Instant,
    records: Arc<Vec<Mutex<Record>>>,
) -> Session {
    for (k, step) in plans.iter().enumerate() {
        let begin = t0 + step.start;
        let end = t0 + step.end;
        let mut at = begin;
        loop {
            at += s.rng.gap(step.per_session_rps);
            if at >= end {
                break;
            }
            let index = s.rng.below(ctx.paths.len());
            let node = ctx.node();
            let prepared = ctx.prepare(index, &s, node, true);
            tokio::time::sleep_until(at).await;
            let send_lag = u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let token_hit = s.token_hit(node);
            let (result, opened, tier1_hit, trace_id) = match prepared {
                Ok(p) => {
                    let (result, opened) = ctx.send(&mut s, node, p.request).await;
                    (result, opened, p.tier1_hit, p.trace_id)
                }
                Err(error) => (Err(error), false, false, None),
            };
            let latency = at.elapsed();
            let ns = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
            let settled = at.duration_since(begin) >= SETTLE;
            if let Ok(mut record) = records[k].lock() {
                record.scheduled += 1;
                record.reconnects += u64::from(opened);
                record.sampled += u64::from(trace_id.is_some());
                record.hits.add(Ideal {
                    tier1_hit,
                    token_hit,
                });
                if record.add(ctx.kinds[index], result, latency) {
                    record.send_lag.push(send_lag);
                    if settled {
                        record.settled.push(ns);
                    }
                    if let Some(trace_id) = trace_id {
                        if !token_hit {
                            record.must_miss.insert(trace_id);
                        }
                        record.traced.push(TracedRequest {
                            trace_id,
                            request: index,
                            latency_ns: ns,
                        });
                    }
                }
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stub::{Mode, Stub};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn a_503_says_its_reason_retry_after_and_time_in_the_engine() {
        let seen = AdmissionSeen::of(
            StatusCode::SERVICE_UNAVAILABLE,
            &headers(&[
                ("retry-after", "1"),
                (mokeql_brand::OVERLOAD_REASON_HEADER, "wait_timeout"),
                (
                    "server-timing",
                    "admission_wait;dur=10.012, total;dur=10.040",
                ),
            ]),
        );
        assert_eq!(
            seen,
            AdmissionSeen {
                retry_after: true,
                reason: Some("wait_timeout".into()),
                wait_ns: Some(10_012_000),
                total_ns: Some(10_040_000),
            }
        );
        let bare = AdmissionSeen::of(StatusCode::SERVICE_UNAVAILABLE, &HeaderMap::new());
        assert_eq!(bare, AdmissionSeen::default());
    }

    #[test]
    fn an_admitted_request_says_how_long_it_waited() {
        let waited = AdmissionSeen::of(
            StatusCode::OK,
            &headers(&[(
                "server-timing",
                "admission_wait;dur=0.250, parse;dur=0.010, total;dur=2.000",
            )]),
        );
        assert_eq!(waited.wait_ns, Some(250_000));
        assert!(!waited.retry_after);
        let not = AdmissionSeen::of(
            StatusCode::OK,
            &headers(&[("server-timing", "parse;dur=0.010, total;dur=2.000")]),
        );
        assert_eq!(not, AdmissionSeen::default());
    }

    #[test]
    fn a_503_is_shed_and_not_an_error() {
        let shed = outcome(
            Kind::Graphql,
            StatusCode::SERVICE_UNAVAILABLE,
            br#"{"errors":[{"message":"overloaded"}]}"#,
        );
        assert_eq!(shed, Outcome::Shed);
        assert_eq!(
            outcome(Kind::Mcp, StatusCode::SERVICE_UNAVAILABLE, b""),
            Outcome::Shed
        );
        assert_eq!(
            outcome(Kind::Graphql, StatusCode::OK, br#"{"data":{}}"#),
            Outcome::Ok
        );
        for (status, body) in [
            (StatusCode::OK, &br#"{"errors":[{"message":"x"}]}"#[..]),
            (StatusCode::INTERNAL_SERVER_ERROR, b"boom"),
            (StatusCode::GATEWAY_TIMEOUT, b""),
            (StatusCode::TOO_MANY_REQUESTS, b""),
        ] {
            assert!(
                matches!(outcome(Kind::Graphql, status, body), Outcome::Error(_)),
                "{status}"
            );
        }
    }

    #[test]
    fn steps_are_percentages_of_the_stated_rate_back_to_back() {
        let steps = Steps {
            percents: vec![10, 50, 150],
            seconds: 60,
        };
        let plans = plan(5_000.0, 50_000, &steps);
        assert_eq!(
            plans,
            [
                StepPlan {
                    percent: 10,
                    offered_rps: 500.0,
                    per_session_rps: 0.01,
                    start: Duration::ZERO,
                    end: Duration::from_secs(60)
                },
                StepPlan {
                    percent: 50,
                    offered_rps: 2_500.0,
                    per_session_rps: 0.05,
                    start: Duration::from_secs(60),
                    end: Duration::from_secs(120)
                },
                StepPlan {
                    percent: 150,
                    offered_rps: 7_500.0,
                    per_session_rps: 0.15,
                    start: Duration::from_secs(120),
                    end: Duration::from_secs(180)
                },
            ]
        );
        let default = Steps::default();
        assert_eq!(default.percents.len(), 20);
        assert_eq!((default.percents[0], default.percents[19]), (10, 200));
        assert_eq!(default.seconds, 60);
    }

    #[test]
    fn overrides_replace_the_workload_s_steps_and_rate() {
        let open_loop: OpenLoop = serde_json::from_value(serde_json::json!({
            "sessions": 50_000, "rate_per_session": 0.1, "engine_cores": "all",
            "roles": [{"role": "r", "session_variables": {}}]
        }))
        .unwrap();
        let s = Settings::new(&open_loop, &Overrides::default(), 0).unwrap();
        assert_eq!((s.sessions, s.stated_rps), (50_000, 5_000.0));
        assert_eq!(s.steps, Steps::default());
        assert!(s.check_roles);
        let overrides = Overrides {
            sessions: Some(1_000),
            steps: vec![50, 100, 150],
            step_seconds: Some(10),
            http: Some(Http::Http2),
            ..Overrides::default()
        };
        let s = Settings::new(&open_loop, &overrides, 0).unwrap();
        assert_eq!((s.sessions, s.stated_rps), (1_000, 100.0));
        assert_eq!(
            s.steps,
            Steps {
                percents: vec![50, 100, 150],
                seconds: 10
            }
        );
        assert_eq!(s.http, Http::Http2);
        let with_rate = Overrides {
            rate: Some(250.0),
            ..overrides.clone()
        };
        assert!(
            (Settings::new(&open_loop, &with_rate, 0).unwrap().stated_rps - 250.0).abs() < 1e-9
        );
        assert_eq!(
            overrides.to_args(),
            [
                "--sessions",
                "1000",
                "--steps",
                "50,100,150",
                "--step-seconds",
                "10",
                "--http",
                "http2"
            ]
        );
        let zero = Overrides {
            steps: vec![0],
            ..Overrides::default()
        };
        assert!(Settings::new(&open_loop, &zero, 0).is_err());
    }

    /// Gaps are exponential: over many sessions the count per step matches
    /// the rate, and the gaps' spread is that of an exponential (standard
    /// deviation equal to the mean).
    #[test]
    fn arrivals_follow_the_rate_with_exponential_gaps() {
        let (rate, seconds) = (0.5, 100.0);
        let mut count = 0_usize;
        let mut gaps = Vec::new();
        for session in 0..400 {
            let mut rng = Rng::new(9, session);
            let times = arrivals(
                &mut rng,
                rate,
                Duration::ZERO,
                Duration::from_secs_f64(seconds),
            );
            assert!(times.windows(2).all(|w| w[0] <= w[1]));
            count += times.len();
            gaps.extend(
                times
                    .windows(2)
                    .map(|w| w[1].saturating_sub(w[0]).as_secs_f64()),
            );
        }
        let expected = 400.0 * rate * seconds; // 20,000
        assert!(
            (count as f64 - expected).abs() < 5.0 * expected.sqrt(),
            "{count}"
        );
        let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
        let sd = (gaps.iter().map(|g| (g - mean).powi(2)).sum::<f64>() / gaps.len() as f64).sqrt();
        assert!((mean - 2.0).abs() < 0.1, "{mean}");
        assert!((sd / mean - 1.0).abs() < 0.1, "{sd} {mean}");
        // The same seed and session give the same schedule.
        let a = arrivals(
            &mut Rng::new(9, 3),
            rate,
            Duration::ZERO,
            Duration::from_secs(60),
        );
        let b = arrivals(
            &mut Rng::new(9, 3),
            rate,
            Duration::ZERO,
            Duration::from_secs(60),
        );
        assert_eq!(a, b);
    }

    #[test]
    fn source_addresses_are_given_none_or_loopback_ones() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let remote: IpAddr = "10.0.0.5".parse().unwrap();
        assert!(source_addresses(lo, 1, &[]).unwrap().is_empty());
        assert_eq!(
            source_addresses(lo, 3, &[]).unwrap(),
            ["127.0.0.1", "127.0.0.2", "127.0.0.3"].map(|a| a.parse::<IpAddr>().unwrap())
        );
        let error = source_addresses(remote, 2, &[]).unwrap_err().to_string();
        assert!(error.contains("need 2 source addresses"), "{error}");
        let given: Vec<IpAddr> = vec!["10.0.0.9".parse().unwrap(), "10.0.0.10".parse().unwrap()];
        assert_eq!(source_addresses(remote, 2, &given).unwrap(), given);
        assert!(source_addresses(remote, 3, &given).is_err());
    }

    fn workload(sessions: u64, rate_per_session: f64) -> Workload {
        let w: Workload = serde_json::from_value(serde_json::json!({
            "name": "w",
            "endpoint": "/graphql",
            "seed": 3,
            "requests": [
                {"name": "a", "query": "query { a }"},
                {"name": "b", "query": "query B($n: Int!) { b(n: $n) }", "draw": {"n": {"values": [1, 2], "fresh": {"one_in": 10, "from": 1000}}}}
            ],
            "warmup": {"requests": 20},
            "measure": {"seconds": 1},
            "profiles": [{"name": "p", "concurrency": 1, "engine_cores": "one"}],
            "users": [{"name": "u", "role": "r"}],
            "jwt": {"hs256_key": "k", "claims_namespace": "claims"},
            "open_loop": {
                "sessions": sessions,
                "rate_per_session": rate_per_session,
                "engine_cores": "all",
                "idle_seconds": 0,
                "roles": [
                    {"role": "r1", "session_variables": {"x-mokeql-a": {"from": 1, "to": 9}}},
                    {"role": "r2", "session_variables": {"x-mokeql-b": {"values": ["x", "y"]}}}
                ]
            }
        }))
        .unwrap();
        w.check().unwrap();
        w
    }

    fn settings(w: &Workload, percents: Vec<u32>, seconds: u64) -> Settings {
        let overrides = Overrides {
            steps: percents,
            step_seconds: Some(seconds),
            skip_role_check: true,
            ..Overrides::default()
        };
        Settings::new(w.open_loop.as_ref().unwrap(), &overrides, 0).unwrap()
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// The stub stalls one request for 200 ms. The closed loop waits it out
    /// and sends nothing meanwhile, so one sample in 1,000 is slow and its
    /// p99 is not. The open loop keeps its schedule: every request due
    /// during the stall is late, timed from when it was due, so about one
    /// in ten of its 400 samples is slow and its p99 shows the stall.
    #[test]
    fn the_open_loop_s_tail_shows_a_stall_and_the_closed_loop_s_does_not() {
        let rt = runtime();
        let w = workload(1, 200.0);
        let open = rt.block_on(async {
            let stub = Stub::start(Mode::StallOnce { at: 150, ms: 200 }).await;
            run(&stub.url, &w, &settings(&w, vec![100], 2))
                .await
                .unwrap()
        });
        let step = &open.steps[0];
        assert_eq!((step.errors, step.shed), (0, 0), "{step:?}");
        assert!(step.requests > 300, "{step:?}");
        let open_p99 = step.latency_us.as_ref().unwrap().p99;
        assert!(open_p99 >= 100_000.0, "open-loop p99 {open_p99} us");

        let mut closed_workload = w;
        closed_workload.measure = Phase::Requests(1_000);
        let closed = rt.block_on(async {
            let stub = Stub::start(Mode::StallOnce { at: 150, ms: 200 }).await;
            let recorded = load::run(&stub.url, &closed_workload, 1, None, 0, None)
                .await
                .unwrap();
            assert!(stub.stalled(), "the stall fell in the closed loop's run");
            recorded
        });
        let all: Vec<u64> = closed.samples.concat();
        assert_eq!(all.len(), 1_000);
        assert!(
            all.iter().any(|&ns| ns >= 200_000_000),
            "the stall is in a sample"
        );
        let closed_p99 = Summary::from_samples(all).unwrap().p99;
        assert!(closed_p99 < 100_000_000, "closed-loop p99 {closed_p99} ns");
    }

    #[test]
    fn a_503_from_the_engine_is_counted_as_shed_with_its_own_latency() {
        let rt = runtime();
        let w = workload(4, 25.0);
        let report = rt.block_on(async {
            let stub = Stub::start(Mode::ShedEvery(3)).await;
            run(&stub.url, &w, &settings(&w, vec![100], 2))
                .await
                .unwrap()
        });
        let step = &report.steps[0];
        assert_eq!(step.errors, 0, "{step:?}");
        assert!(step.shed > 20, "{step:?}");
        assert!(step.requests > step.shed, "{step:?}");
        assert!(step.shed_latency_us.is_some());
        assert_eq!(step.scheduled, step.requests + step.shed);
        assert_eq!(report.failures(), 0);
    }

    /// Every field the report promises is there, per step.
    #[test]
    fn a_run_reports_each_step_and_its_sessions() {
        let rt = runtime();
        let w = workload(20, 5.0);
        let report = rt.block_on(async {
            let stub = Stub::start(Mode::Ok).await;
            run(&stub.url, &w, &settings(&w, vec![50, 100, 150], 1))
                .await
                .unwrap()
        });
        assert_eq!(report.sessions, 20);
        assert!((report.stated_rps - 100.0).abs() < 1e-9);
        assert_eq!(report.warmup.requests, 20);
        assert_eq!(report.connect.connected, 20);
        assert_eq!(report.connect.connections_open, 20);
        assert_eq!(report.roles.iter().map(|r| r.sessions).sum::<u64>(), 20);
        assert!((report.endpoints_pct["/graphql"] - 100.0).abs() < 1e-9);
        assert_eq!(report.errors, 0);
        assert!(report.memory.is_none(), "no pid, no memory");
        let offered: Vec<f64> = report.steps.iter().map(|s| s.offered_rps).collect();
        assert_eq!(offered, [50.0, 100.0, 150.0]);
        for step in &report.steps {
            assert_eq!(step.connections_open, 20, "{step:?}");
            assert_eq!(step.errors + step.shed + step.reconnects, 0, "{step:?}");
            assert!(step.requests > 0 && step.latency_us.is_some(), "{step:?}");
            assert!(step.goodput_rps > 0.0);
            // Each request is sent before it is answered: its lag is part of
            // its latency.
            let (lag, latency) = (step.send_lag_us.as_ref(), step.latency_us.as_ref());
            assert!(lag.unwrap().max <= latency.unwrap().max, "{step:?}");
        }
        let json = serde_json::to_value(&report).unwrap();
        for field in [
            "percent",
            "offered_rps",
            "latency_us",
            "errors",
            "shed",
            "shed_latency_us",
            "goodput_rps",
            "connections_open",
            "send_lag_us",
        ] {
            assert!(json["steps"][0].get(field).is_some(), "{field}");
        }
    }

    /// Two runs share their steps' start on the wall clock (#183): there and
    /// back gives the same instant, before or after now.
    #[test]
    fn a_start_on_the_wall_clock_comes_back_to_the_same_instant() {
        let (now, wall) = (Instant::now(), std::time::SystemTime::now());
        for at in [
            now + Duration::from_millis(755),
            now,
            now.checked_sub(Duration::from_millis(30)).unwrap(),
        ] {
            assert_eq!(instant_of(wall_ns(at, now, wall), now, wall), at);
        }
        let later = wall_ns(now + Duration::from_secs(2), now, wall);
        assert_eq!(later - wall_ns(now, now, wall), 2_000_000_000);
    }

    /// The summary on stderr gives every step's send lag beside its latency
    /// (#183), and its refused requests.
    #[test]
    fn a_step_s_summary_line_gives_its_send_lag() {
        let latency = |p50: f64, p99: f64| {
            serde_json::json!({
                "min": 1.0, "mean": p50, "p50": p50, "p95": p99, "p99": p99, "p99_9": p99,
                "max": p99,
            })
        };
        let mut json = serde_json::json!({
            "percent": 10, "offered_rps": 91.9, "seconds": 20, "scheduled": 1_900,
            "requests": 1_838, "errors": 0, "error_samples": [], "shed": 0, "refused": 62,
            "latency_us": latency(2_660.0, 5_310.0), "goodput_rps": 91.9,
            "connections_open": 65_536, "reconnects": 62,
            "send_lag_us": latency(950.0, 1_920.0),
        });
        let step: StepReport = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(
            step.summary(),
            "step 10 % (91.9 req/s offered): p50 2660 us, p95 5310 us, p99 5310 us; send lag \
             p50 950 us, p99 1920 us; 1838 ok, 0 errors, 0 shed, 62 refused, goodput 91.9 \
             req/s, 65536 connections"
        );
        json["send_lag_us"] = serde_json::Value::Null;
        let step: StepReport = serde_json::from_value(json).unwrap();
        assert!(
            step.summary().contains("; no send lag;"),
            "{}",
            step.summary()
        );
    }

    /// H6's refused sessions sent apart (#183): a run that follows another
    /// sends no warm-up, connects only once the leading run has, numbers its
    /// sessions after the leading run's, and starts its steps with it.
    /// Against a stub bound at the leading run's 4 sessions, every session
    /// of the following run is refused, at connect and in the steps, and
    /// none of the leading run's.
    #[test]
    fn a_run_that_follows_another_is_refused_past_its_bound_and_starts_with_it() {
        let rt = runtime();
        let w = workload(6, 5.0);
        let dir =
            std::env::temp_dir().join(format!("latency-harness-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let with = |sessions: u64, first: u64, sync: StartSync| Settings {
            sessions,
            stated_rps: sessions as f64 * 5.0,
            first_session: first,
            sync: Some(sync),
            ..settings(&w, vec![100], 2)
        };
        let lead = with(4, 0, StartSync::Lead(dir.clone()));
        let follow = with(2, 4, StartSync::Follow(dir.clone()));
        let (led, followed) = rt.block_on(async {
            let stub = Stub::start(Mode::Bound(4)).await;
            tokio::join!(run(&stub.url, &w, &lead), run(&stub.url, &w, &follow))
        });
        let (led, followed) = (led.unwrap(), followed.unwrap());
        let start: u128 = std::fs::read_to_string(dir.join(START_FILE))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(start > 0);
        assert!(dir.join(CONNECTED_FILE).is_file());
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!((led.first_session, led.warmup.requests), (0, 20));
        assert_eq!((led.connect.connected, led.connect.refused), (4, 0));
        let step = &led.steps[0];
        assert!(step.requests > 0, "{step:?}");
        assert_eq!(
            (step.refused, step.errors, step.shed),
            (0, 0, 0),
            "{step:?}"
        );

        assert_eq!((followed.first_session, followed.warmup.requests), (4, 0));
        assert_eq!(
            (followed.connect.connected, followed.connect.refused),
            (0, 2)
        );
        assert_eq!(followed.connect.errors, 0);
        let step = &followed.steps[0];
        assert!(step.refused > 0, "{step:?}");
        assert_eq!(step.refused, step.scheduled, "{step:?}");
        assert_eq!(
            (step.requests, step.errors, step.shed),
            (0, 0, 0),
            "{step:?}"
        );
        assert!(step.token_cache.is_none(), "it reads no /metrics");
    }

    /// #184: a connection the load generator could not bind a source port
    /// for (TIME_WAIT left from the run before) or make a socket for never
    /// reached the engine. It is the load generator's own failure, counted
    /// apart from the errors; a refused or reset connection, a timeout and
    /// the bound's `503` stay the engine's side.
    #[test]
    fn a_bind_failure_is_the_load_generator_s_and_a_refused_session_is_still_the_engine_s() {
        let bind = "could not bind 127.0.0.1: Address already in use (os error 98)";
        let socket = "could not make a socket: Too many open files (os error 24)";
        let engine_side = [
            "could not connect: Connection refused (os error 111)",
            "HTTP/1.1 handshake failed: connection closed before message completed",
            "timed out after 30 s",
        ];
        let mut record = Record::default();
        for error in [bind, socket] {
            assert!(is_load_generator_failure(error), "{error}");
            assert!(!record.add(Kind::Graphql, Err(error.into()), Duration::ZERO));
        }
        for error in engine_side {
            assert!(!is_load_generator_failure(error), "{error}");
            assert!(!record.add(Kind::Graphql, Err(error.into()), Duration::ZERO));
        }
        let bound = AdmissionSeen {
            reason: Some(CONNECTION_BOUND.into()),
            ..AdmissionSeen::default()
        };
        let refused = Ok((StatusCode::SERVICE_UNAVAILABLE, Bytes::new(), bound));
        assert!(!record.add(Kind::Graphql, refused, Duration::ZERO));

        assert_eq!(record.load_generator.count, 2);
        assert_eq!(record.load_generator.samples, [bind, socket]);
        assert_eq!((record.errors, record.refused), (3, 1));
        assert_eq!(record.error_samples, engine_side);
        // The warm-up and the token cache's fill keep one count of errors.
        let (all, samples) = record.errors_and_load_generator();
        assert_eq!(all, 5);
        assert!(samples.iter().any(|s| s == bind), "{samples:?}");
    }

    /// #184, through a whole run: sessions whose source address their
    /// socket cannot bind (an IPv6 address for IPv4 sockets: as certain to
    /// fail on every machine as a port still in TIME_WAIT is on a busy one)
    /// reach the engine with none of their requests. Every session at
    /// connect and every request of the step is the load generator's
    /// failure, none an error of the engine's, and the run fails on them.
    #[test]
    fn sessions_that_cannot_bind_a_source_port_are_the_load_generator_s_failure() {
        let rt = runtime();
        let w = workload(3, 10.0);
        let unbindable = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        let report = rt.block_on(async {
            let stub = Stub::start(Mode::Ok).await;
            let settings = Settings {
                source_addresses: vec![unbindable],
                ..settings(&w, vec![100], 1)
            };
            run(&stub.url, &w, &settings).await.unwrap()
        });
        assert_eq!(report.warmup.errors, 0, "the warm-up binds no address");
        assert_eq!(report.connect.connected, 0);
        assert_eq!(report.connect.errors, 0, "{:?}", report.connect);
        assert_eq!(report.connect.load_generator.count, 3);
        let step = &report.steps[0];
        assert!(step.scheduled > 0, "{step:?}");
        assert_eq!(
            (step.requests, step.errors, step.shed, step.refused),
            (0, 0, 0, 0),
            "{step:?}"
        );
        assert_eq!(step.load_generator.count, step.scheduled, "{step:?}");
        assert!(step.summary().contains("infrastructure, not the engine's"));
        assert_eq!(report.errors, 0);
        let all = report.load_generator();
        assert_eq!(all.count, 3 + step.scheduled);
        assert!(
            all.samples[0].starts_with(&format!("could not bind {unbindable}: ")),
            "{all:?}"
        );
        assert_eq!(report.failures(), all.count);
        // A report made before #184 reads with none.
        let mut json = serde_json::to_value(&report).unwrap();
        json["connect"]
            .as_object_mut()
            .unwrap()
            .remove("load_generator");
        let old: ConnectReport = serde_json::from_value(json["connect"].clone()).unwrap();
        assert!(old.load_generator.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_s_memory_is_read_from_proc() {
        let reading = memory::read(std::process::id(), 0.0).unwrap();
        assert!(reading.rss_bytes > 1024 * 1024);
        assert!(reading.tcp.is_some());
        assert!(memory::open_files_limit_of("self").is_some());
    }
}
