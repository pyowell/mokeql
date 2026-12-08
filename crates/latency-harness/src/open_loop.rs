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
//!    read at each step's end.
//! 6. **Idle again** for `idle_seconds`, RSS read a last time (H3's leak
//!    check), and the connections closed.
//!
//! A `503` is **shed**, counted with its latency apart and not as an error;
//! a timeout, a reset connection, any other status, or a `200` with
//! `errors` is an error, as in the closed loop.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rates, counts and durations far below the limits of the casts"
)]

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HOST, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::draw::{self, Choice, Sending};
use crate::load::{self, Form, Shared, keep_error_sample, response_error};
use crate::memory::{self, MemoryReport, Reading};
use crate::report::Latency;
use crate::sessions::{Sessions, unit};
use crate::stats::Summary;
use crate::workload::{Http, Kind, OpenLoop, Phase, Steps, Workload};

/// How many sessions connect at once. Few, so the requests in flight
/// while they connect leave little memory behind in the idle reading (64
/// requests in flight weigh about 0.1 KiB per session at 50,000 sessions).
const CONNECT_AT_ONCE: usize = 64;

/// How long one request may take before it is an error.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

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
        args
    }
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
    target: Target,
    http: Http,
    shared: Shared,
    kinds: Vec<Kind>,
    paths: Vec<String>,
    /// Connections open now.
    open: Arc<AtomicU64>,
    timeout: Duration,
}

impl Ctx {
    async fn connect(&self, source: Option<IpAddr>) -> Result<Sender, String> {
        let socket = if self.target.addr.is_ipv4() {
            tokio::net::TcpSocket::new_v4()
        } else {
            tokio::net::TcpSocket::new_v6()
        }
        .map_err(|e| format!("could not make a socket: {e}"))?;
        if let Some(ip) = source {
            socket
                .bind(SocketAddr::new(ip, 0))
                .map_err(|e| format!("could not bind {ip}: {e}"))?;
        }
        let stream = socket
            .connect(self.target.addr)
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

    /// The HTTP request of request `index` with `body` and `headers`, as
    /// session `bearer`.
    fn request(
        &self,
        index: usize,
        body: Bytes,
        headers: HeaderMap,
        bearer: &HeaderValue,
    ) -> Result<http::Request<Full<Bytes>>, String> {
        let path = format!("{}{}", self.target.prefix, self.paths[index]);
        let uri = match self.http {
            Http::Http1 => path,
            Http::Http2 => format!("http://{}{path}", self.target.authority),
        };
        let mut request = http::Request::post(uri)
            .body(Full::new(body))
            .map_err(|e| format!("could not build the request: {e}"))?;
        *request.headers_mut() = headers;
        request.headers_mut().insert(AUTHORIZATION, bearer.clone());
        if self.http == Http::Http1 {
            let host = HeaderValue::try_from(self.target.authority.as_str())
                .map_err(|e| format!("bad host: {e}"))?;
            request.headers_mut().insert(HOST, host);
        }
        Ok(request)
    }

    /// The next sending of request `index`, as `session`.
    fn next(&self, index: usize, session: &Session) -> Result<http::Request<Full<Bytes>>, String> {
        let (body, headers, _) = self.shared.next(index).map_err(|e| format!("{e:#}"))?;
        self.request(index, body, headers, &session.bearer)
    }

    /// Sends `request` on the session's connection, opening one first if it
    /// has none; `true` with it when a connection was opened. On a failure
    /// the connection is dropped, so the next sending opens another.
    async fn send(
        &self,
        session: &mut Session,
        request: http::Request<Full<Bytes>>,
    ) -> (Result<(StatusCode, Bytes), String>, bool) {
        let mut opened = false;
        if session.sender.is_none() {
            match self.connect(session.source).await {
                Ok(sender) => {
                    session.sender = Some(sender);
                    opened = true;
                }
                Err(error) => return (Err(error), false),
            }
        }
        let Some(sender) = session.sender.as_mut() else {
            return (Err("no connection".into()), opened);
        };
        let result = match tokio::time::timeout(self.timeout, exchange(sender, request)).await {
            Ok(result) => result,
            Err(_) => Err(format!("timed out after {} s", self.timeout.as_secs())),
        };
        if result.is_err() {
            session.sender = None;
        }
        (result, opened)
    }
}

async fn exchange(
    sender: &mut Sender,
    request: http::Request<Full<Bytes>>,
) -> Result<(StatusCode, Bytes), String> {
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
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|e| format!("reading the response failed: {e}"))?
        .to_bytes();
    Ok((status, body))
}

/// One session: its token, where it connects from, its connection and its
/// random numbers.
struct Session {
    bearer: HeaderValue,
    source: Option<IpAddr>,
    sender: Option<Sender>,
    rng: Rng,
}

/// What one step (or the connect phase) recorded.
#[derive(Debug, Default)]
struct Record {
    scheduled: u64,
    ok: Vec<u64>,
    shed: Vec<u64>,
    errors: u64,
    error_samples: Vec<String>,
    /// Connections opened again after one failed.
    reconnects: u64,
}

impl Record {
    fn add(&mut self, kind: Kind, result: Result<(StatusCode, Bytes), String>, latency: Duration) {
        let ns = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
        let outcome = match result {
            Ok((status, body)) => outcome(kind, status, &body),
            Err(error) => Outcome::Error(error),
        };
        match outcome {
            Outcome::Ok => self.ok.push(ns),
            Outcome::Shed => self.shed.push(ns),
            Outcome::Error(error) => {
                self.errors += 1;
                keep_error_sample(&mut self.error_samples, error);
            }
        }
    }
}

/// One open-loop run's result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenLoopReport {
    pub sessions: u64,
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
}

impl OpenLoopReport {
    /// What makes the run fail: its errors, and roles answering alike.
    pub fn failures(&self) -> u64 {
        self.errors
            + self
                .role_check
                .as_ref()
                .map_or(0, |c| (c.identical_pairs.len() + c.errors.len()) as u64)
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
    pub error_samples: Vec<String>,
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
    /// `503`s.
    pub shed: u64,
    /// The successful requests, from their scheduled start.
    pub latency_us: Option<Latency>,
    /// The shed requests, from their scheduled start.
    pub shed_latency_us: Option<Latency>,
    /// Successful requests per second of the step.
    pub goodput_rps: f64,
    /// Connections open at the step's end.
    pub connections_open: u64,
    pub reconnects: u64,
    /// The engine's RSS at the step's end, with `--engine-pid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss: Option<Reading>,
}

fn latency(samples: Vec<u64>) -> Option<Latency> {
    Summary::from_samples(samples).map(Latency::from)
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Runs the workload's open loop against the engine at `base_url`.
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

    let open_files_limit = memory::open_files_limit_of("self");
    memory::check_files("the harness", open_files_limit, n)?;
    let engine_open_files_limit = settings
        .engine_pid
        .and_then(|pid| memory::open_files_limit_of(&pid.to_string()));
    memory::check_files("the engine", engine_open_files_limit, n)?;

    let target = Target::resolve(base_url).await?;
    let ports_per_address = memory::local_ports();
    let needed = memory::addresses_needed(n, ports_per_address);
    let sources = source_addresses(target.addr.ip(), needed, &settings.source_addresses)?;
    crate::say(&format!(
        "open loop: {n} sessions over {} source address(es) ({needed} needed), {:?}",
        sources.len().max(1),
        settings.http
    ));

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
        target,
        http: settings.http,
        open: Arc::new(AtomicU64::new(0)),
        timeout: settings.request_timeout,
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
        Some(check_roles(&ctx, workload, open_loop, &sessions, jwt, n).await?)
    } else {
        None
    };

    crate::say("warming up on one connection");
    let warmup = warm_up(&ctx, workload.warmup, &sessions, jwt, workload.seed).await?;
    wait_closed(&ctx.open).await;
    let zero = reading(Instant::now())?;

    crate::say(&format!("connecting {n} sessions"));
    let (mut all, connect_record, connect_elapsed) =
        connect_all(&ctx, &sessions, jwt, workload.seed, n, &sources).await?;
    tokio::time::sleep(Duration::from_secs(settings.idle_seconds)).await;
    let idle = reading(Instant::now())?;
    let connect = ConnectReport {
        connected: all.iter().filter(|s| s.sender.is_some()).count() as u64,
        errors: connect_record.errors,
        shed: connect_record.shed.len() as u64,
        error_samples: connect_record.error_samples,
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
    // Time to spawn every session task before the first is due: 100 ms,
    // and 1 ms more per 100 sessions (5 s at 500,000).
    let t0 = Instant::now() + Duration::from_millis(100 + n / 100);
    let ends: Vec<_> = plans
        .iter()
        .map(|step| {
            let open = ctx.open.clone();
            let at = t0 + step.end;
            let pid = settings.engine_pid;
            tokio::spawn(async move {
                tokio::time::sleep_until(at).await;
                let rss = pid.and_then(|pid| {
                    memory::read(pid, at.duration_since(started).as_secs_f64()).ok()
                });
                (open.load(Ordering::Relaxed), rss)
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
        step_ends.push(end.await.unwrap_or((0, None)));
    }

    tokio::time::sleep(Duration::from_secs(settings.idle_seconds)).await;
    if let (Some(memory), Some(after)) = (memory.as_mut(), reading(Instant::now())?) {
        memory.after_steps(after);
    }
    drop(all);

    let records =
        Arc::try_unwrap(records).map_err(|_| anyhow::anyhow!("a session task outlived its run"))?;
    let steps: Vec<StepReport> = plans
        .iter()
        .zip(records)
        .zip(step_ends)
        .map(|((step, record), (connections_open, rss))| {
            let record = record.into_inner().unwrap_or_default();
            let seconds = settings.steps.seconds;
            StepReport {
                percent: step.percent,
                offered_rps: round1(step.offered_rps),
                seconds,
                scheduled: record.scheduled,
                requests: record.ok.len() as u64,
                errors: record.errors,
                error_samples: record.error_samples,
                shed: record.shed.len() as u64,
                goodput_rps: round1(record.ok.len() as f64 / seconds as f64),
                latency_us: latency(record.ok),
                shed_latency_us: latency(record.shed),
                connections_open,
                reconnects: record.reconnects,
                rss,
            }
        })
        .collect();
    let errors = connect.errors + steps.iter().map(|s| s.errors).sum::<u64>();

    let mut per_role = vec![0_u64; open_loop.roles.len()];
    for i in 0..n {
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
    })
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
) -> anyhow::Result<Session> {
    Ok(Session {
        bearer: sessions.bearer(jwt, index)?,
        source,
        sender: None,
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
    n: u64,
) -> anyhow::Result<RoleCheck> {
    let mut check = RoleCheck::default();
    let mut answers: Vec<(String, Vec<Bytes>)> = Vec::new();
    for (k, role) in open_loop.roles.iter().enumerate() {
        let Some(index) = (0..n).find(|&i| sessions.role_index(i) == k) else {
            check.without_sessions.push(role.role.clone());
            continue;
        };
        let mut s = session(sessions, jwt, workload.seed, index, None)?;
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
            let http_request = ctx
                .request(r, body, ctx.shared.headers(r), &s.bearer)
                .map_err(anyhow::Error::msg)?;
            match ctx.send(&mut s, http_request).await.0 {
                Ok((status, answer)) => match outcome(ctx.kinds[r], status, &answer) {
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

/// The workload's warm-up, closed loop on one connection as session 0,
/// the requests in turn; the connection is closed after.
async fn warm_up(
    ctx: &Ctx,
    phase: Phase,
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    seed: u64,
) -> anyhow::Result<WarmupReport> {
    let mut s = session(sessions, jwt, seed, 0, None)?;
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
        let result = match ctx.next(index, &s) {
            Ok(request) => ctx.send(&mut s, request).await.0,
            Err(error) => Err(error),
        };
        record.add(ctx.kinds[index], result, Duration::ZERO);
    }
    Ok(WarmupReport {
        requests: sent,
        errors: record.errors,
        shed: record.shed.len() as u64,
        error_samples: record.error_samples,
    })
}

/// Opens every session's connection, `CONNECT_AT_ONCE` at a time, and
/// sends its first request.
async fn connect_all(
    ctx: &Arc<Ctx>,
    sessions: &Sessions,
    jwt: &crate::workload::Jwt,
    seed: u64,
    n: u64,
    sources: &[IpAddr],
) -> anyhow::Result<(Vec<Session>, Record, Duration)> {
    let started = Instant::now();
    let permits = Arc::new(tokio::sync::Semaphore::new(CONNECT_AT_ONCE));
    let record = Arc::new(Mutex::new(Record::default()));
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..n {
        let source =
            (!sources.is_empty()).then(|| sources[(index % sources.len() as u64) as usize]);
        let mut s = session(sessions, jwt, seed, index, source)?;
        let (ctx, permits, record) = (ctx.clone(), permits.clone(), record.clone());
        tasks.spawn(async move {
            let Ok(_permit) = permits.acquire().await else {
                return s;
            };
            let index = s.rng.below(ctx.paths.len());
            let sent = Instant::now();
            let result = match ctx.next(index, &s) {
                Ok(request) => ctx.send(&mut s, request).await.0,
                Err(error) => Err(error),
            };
            if let Ok(mut record) = record.lock() {
                record.scheduled += 1;
                record.add(ctx.kinds[index], result, sent.elapsed());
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
/// exponential gaps, the request built, then sent at that time or, when
/// the last one is still out, as soon as it is answered, and timed from
/// the scheduled start.
async fn steps_of(
    ctx: Arc<Ctx>,
    mut s: Session,
    plans: Arc<Vec<StepPlan>>,
    t0: Instant,
    records: Arc<Vec<Mutex<Record>>>,
) -> Session {
    for (k, step) in plans.iter().enumerate() {
        let end = t0 + step.end;
        let mut at = t0 + step.start;
        loop {
            at += s.rng.gap(step.per_session_rps);
            if at >= end {
                break;
            }
            let index = s.rng.below(ctx.paths.len());
            let request = ctx.next(index, &s);
            tokio::time::sleep_until(at).await;
            let (result, opened) = match request {
                Ok(request) => ctx.send(&mut s, request).await,
                Err(error) => (Err(error), false),
            };
            let latency = at.elapsed();
            if let Ok(mut record) = records[k].lock() {
                record.scheduled += 1;
                record.reconnects += u64::from(opened);
                record.add(ctx.kinds[index], result, latency);
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stub::{Mode, Stub};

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
        ] {
            assert!(json["steps"][0].get(field).is_some(), "{field}");
        }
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
