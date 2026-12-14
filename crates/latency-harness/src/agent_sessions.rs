//! Read-only MCP sessions. Think times are logical, HTTP latencies are real.

use std::collections::BTreeMap;

use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::workload::{Jwt, Stack, User};

mod probe;
pub use probe::Probe;

const MAX_INPUT: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    assumptions: Vec<String>,
    seed: u64,
    sessions: u32,
    users: Vec<User>,
    jwt: Jwt,
    requests: BTreeMap<String, Request>,
    steps: Vec<Step>,
    graphql_config: std::path::PathBuf,
    stack: Stack,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    at_s: u32,
    request: String,
    percent: Option<u8>,
}

#[derive(Deserialize)]
#[serde(tag = "method", deny_unknown_fields)]
enum Request {
    #[serde(rename = "server/discover")]
    Discover,
    #[serde(rename = "tools/list")]
    Tools,
    #[serde(rename = "resources/list")]
    Resources,
    #[serde(rename = "resources/read")]
    Read { uri: String },
    #[serde(rename = "tools/call")]
    Call {
        name: String,
        arguments: serde_json::Map<String, Value>,
        twin: String,
    },
}

impl Request {
    fn wire(&self) -> (&'static str, Value) {
        let (method, mut params) = self.rpc();
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}
        });
        (method, params)
    }

    fn is_tool(&self) -> bool {
        matches!(self, Self::Call { .. })
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Read { uri } => Some(uri),
            Self::Call { name, .. } => Some(name),
            _ => None,
        }
    }

    fn rpc(&self) -> (&'static str, Value) {
        match self {
            Self::Discover => ("server/discover", json!({})),
            Self::Tools => ("tools/list", json!({})),
            Self::Resources => ("resources/list", json!({})),
            Self::Read { uri } => ("resources/read", json!({"uri":uri})),
            Self::Call {
                name, arguments, ..
            } => ("tools/call", json!({"name":name,"arguments":arguments})),
        }
    }
}

impl Replay {
    fn parse(input: &str) -> anyhow::Result<Self> {
        ensure!(input.len() <= MAX_INPUT, "workload exceeds 64 KiB");
        let replay: Self = serde_json::from_str(input)?;
        ensure!(
            !replay.assumptions.is_empty(),
            "state the session assumptions"
        );
        ensure!(
            (1..=16).contains(&replay.users.len()),
            "expected 1..=16 users"
        );
        ensure!(
            (1..=32).contains(&replay.requests.len()),
            "expected 1..=32 requests"
        );
        ensure!(
            (1..=64).contains(&replay.steps.len()) && (1..=1024).contains(&replay.sessions),
            "expected 1..=64 steps and 1..=1024 sessions"
        );
        // Labels are safe grouping keys only when they map one-to-one to
        // (role, every variable) and (method, parameters), ignoring JSON object order.
        for (i, user) in replay.users.iter().enumerate() {
            ensure!(
                !user.role.is_empty()
                    && user.session_variables.keys().all(|key| key
                        .starts_with(mokeql_brand::NAME_PREFIX)
                        && key == &key.to_ascii_lowercase()
                        && !matches!(
                            key.as_str(),
                            mokeql_brand::ROLE_SESSION_VARIABLE
                                | mokeql_brand::JWT_ALLOWED_ROLES_CLAIM
                                | mokeql_brand::JWT_DEFAULT_ROLE_CLAIM
                        )),
                "invalid role or session variable"
            );
            ensure!(
                !replay.users[..i]
                    .iter()
                    .any(|u| u.role == user.role && u.session_variables == user.session_variables),
                "duplicate role and variables"
            );
        }
        let mut seen = Vec::new();
        for request in replay.requests.values() {
            if let Request::Call { name, twin, .. } = request {
                ensure!(
                    ["get_", "query_", "aggregate_"]
                        .iter()
                        .any(|p| name.starts_with(p))
                        && twin.trim_start().starts_with("query "),
                    "expected a read tool with a query twin"
                );
            }
            let rpc = request.rpc();
            ensure!(!seen.contains(&rpc), "repeat a request by its label");
            seen.push(rpc);
        }
        let mut previous = 0;
        for step in &replay.steps {
            ensure!(
                step.at_s >= previous && step.percent.is_none_or(|p| (1..=100).contains(&p)),
                "expected chronological steps with percentages in 1..=100"
            );
            ensure!(
                replay.requests.contains_key(&step.request),
                "unknown request {}",
                step.request
            );
            previous = step.at_s;
        }
        Ok(replay)
    }

    fn session(&self, index: u32) -> (usize, User, impl Iterator<Item = &Step>) {
        let seed = self.seed ^ (u64::from(index) << 32);
        let profile = usize::try_from(crate::draw::mix(seed) % self.users.len() as u64)
            .expect("bounded by the profile count");
        let mut user = self.users[profile].clone();
        user.name = format!("{}-{index}", user.name);
        let steps = self
            .steps
            .iter()
            .enumerate()
            .filter_map(move |(slot, step)| {
                let draw = crate::draw::mix(seed ^ (slot as u64 + 1));
                (draw % 100 < u64::from(step.percent.unwrap_or(100))).then_some(step)
            });
        (profile, user, steps)
    }
}

const WINDOWS: [u32; 3] = [5, 30, 60];

#[derive(Default)]
struct Counts {
    requests: u32,
    last: Option<(u32, u32)>,
    windows: [WindowCounts; WINDOWS.len()],
}

#[derive(Default)]
struct WindowCounts {
    filled_at: u32,
    repeats: u32,
    hits: u32,
    saved_ns: u64,
}

#[derive(serde::Serialize)]
struct Window {
    seconds: u32,
    repeats: u32,
    repeat_ratio: f64,
    hits: u32,
    saved_ns: u64,
}

impl Counts {
    fn record(&mut self, session: u32, at: u32, avoidable_ns: u64) {
        self.requests += 1;
        for (window, seconds) in self.windows.iter_mut().zip(WINDOWS) {
            if let Some((previous, last)) = self.last
                && previous == session
                && at - last < seconds
            {
                window.repeats += 1;
                if at - window.filled_at < seconds {
                    window.hits += 1;
                    window.saved_ns += avoidable_ns;
                    continue;
                }
            }
            window.filled_at = at;
        }
        self.last = Some((session, at));
    }

    fn windows(&self, eligible: bool) -> [Window; WINDOWS.len()] {
        std::array::from_fn(|i| {
            let window = &self.windows[i];
            Window {
                seconds: WINDOWS[i],
                repeats: window.repeats,
                repeat_ratio: f64::from(window.repeats) / f64::from(self.requests),
                hits: if eligible { window.hits } else { 0 },
                saved_ns: if eligible { window.saved_ns } else { 0 },
            }
        })
    }
}

// docs/adr/0017/as-built/142-decoded-call-cache.md, steady mcp_decode p50 at one-core-c1.
// That c1 run was disturbed. The c8 p50 was 4.4 µs, so this assumed
// floor may understate projected savings by about 5% on this workload.
const HIT_FLOOR_NS: u64 = 23_300;

#[derive(Clone, Copy)]
struct Miss {
    connector_ns: u64,
    engine_ns: u64,
    avoidable_ns: u64,
}

impl Miss {
    fn read(header: &str, tool: bool) -> anyhow::Result<Self> {
        // tracing-util emits milliseconds with exactly three decimal places.
        let ns = |stage: &str| -> anyhow::Result<u64> {
            let value = header
                .split(',')
                .filter_map(|part| part.trim().split_once(";dur="))
                .find_map(|(name, value)| (name == stage).then_some(value))
                .with_context(|| format!("missing Server-Timing stage {stage}"))?;
            let (ms, us) = value.split_once('.').context("invalid duration")?;
            ensure!(
                us.len() == 3 && us.bytes().all(|c| c.is_ascii_digit()),
                "invalid duration"
            );
            Ok(u64::from(ms.parse::<u32>()?) * 1_000_000 + us.parse::<u64>()? * 1000)
        };
        let total = ns("total")?;
        let (connector_ns, avoidable_ns) = if tool {
            let connector = ns("send_request")? + ns("read_response_body")?;
            let auth = ns("authentication_middleware")?;
            ensure!(
                connector + auth <= total,
                "overlapping or inconsistent stages"
            );
            (connector, total.saturating_sub(auth + HIT_FLOOR_NS))
        } else {
            (0, 0)
        };
        Ok(Self {
            connector_ns,
            engine_ns: total - connector_ns,
            avoidable_ns,
        })
    }
}

#[derive(Default)]
struct KeyStats {
    counts: Counts,
    samples: Vec<u64>,
    engine_ns: u64,
    connector_ns: u64,
    elapsed_ns: u64,
}

#[derive(Default)]
struct Report<'a> {
    keys: BTreeMap<(usize, &'a str), KeyStats>,
}

impl<'a> Report<'a> {
    fn record(
        &mut self,
        profile: usize,
        label: &'a str,
        session: u32,
        at: u32,
        elapsed_ns: u64,
        miss: Miss,
    ) {
        let key = self.keys.entry((profile, label)).or_default();
        key.samples.push(elapsed_ns);
        key.counts.record(session, at, miss.avoidable_ns);
        key.engine_ns += miss.engine_ns;
        key.connector_ns += miss.connector_ns;
        key.elapsed_ns += elapsed_ns;
    }

    fn finish(self, replay: &Replay) -> Value {
        let summarize = |samples| {
            crate::stats::Summary::from_samples(samples).map(crate::report::Latency::from)
        };
        let mut roles = BTreeMap::<_, BTreeMap<_, Vec<u64>>>::new();
        let keys: Vec<_> = self
            .keys
            .into_iter()
            .map(|((profile, label), key)| {
                let user = &replay.users[profile];
                roles.entry(&user.role).or_default().entry(label).or_default().extend(key.samples);
                let (method, params) = replay.requests[label].rpc();
                json!({
                    "role":user.role, "session_variables":user.session_variables,
                    "request":label, "method":method, "params":params,
                    "requests":key.counts.requests, "windows":key.counts.windows(replay.requests[label].is_tool()),
                    "miss_totals_ns":{"server_engine":key.engine_ns, "connector":key.connector_ns,
                        "engine_overhead":key.elapsed_ns - key.connector_ns,
                        "end_to_end":key.elapsed_ns}
                })
            })
            .collect();
        let mut paths = BTreeMap::<_, Vec<u64>>::new();
        let mut by_role = json!({});
        for (role, requests) in roles {
            for (label, samples) in requests {
                paths.entry(label).or_default().extend_from_slice(&samples);
                by_role[role][label] = json!(summarize(samples));
            }
        }
        let mut all = Vec::new();
        let mut latency = json!({});
        for (label, samples) in paths {
            all.extend_from_slice(&samples);
            latency[label] = json!(summarize(samples));
        }
        json!({"latency_us":latency, "by_role_us":by_role, "overall_us":summarize(all), "keys":keys})
    }
}

struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    async fn body(response: &mut reqwest::Response) -> anyhow::Result<Vec<u8>> {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                body.len() + chunk.len() <= 1024 * 1024,
                "reply exceeds 1 MiB"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn send(
        &self,
        request: &Request,
        token: &str,
        id: u32,
    ) -> anyhow::Result<(u64, Miss, Vec<u8>)> {
        let (method, params) = request.wire();
        let mut post = self
            .http
            .post(format!("{}/mcp", self.base))
            .bearer_auth(token)
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", method)
            .json(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}));
        if let Some(name) = request.name() {
            post = post.header("Mcp-Name", name);
        }
        let start = std::time::Instant::now();
        let mut response = post.send().await?;
        let body = Self::body(&mut response).await?;
        let elapsed = u64::try_from(start.elapsed().as_nanos())?;
        if let Some(error) =
            crate::load::response_error(crate::workload::Kind::Mcp, response.status(), &body)
        {
            anyhow::bail!("{error}");
        }
        let header = response
            .headers()
            .get("server-timing")
            .context("missing Server-Timing")?
            .to_str()?;
        let cost = Miss::read(header, request.is_tool())?;
        ensure!(
            cost.connector_ns <= elapsed,
            "connector time exceeds end-to-end latency"
        );
        Ok((elapsed, cost, body))
    }

    async fn warm(&self, replay: &Replay) -> anyhow::Result<()> {
        for user in &replay.users {
            let token = crate::draw::token(&replay.jwt, user)?;
            for (label, request) in &replay.requests {
                let (_, _, body) = self
                    .send(request, &token, 0)
                    .await
                    .with_context(|| format!("warming {label}"))?;
                if let Request::Call { twin, .. } = request {
                    let mut response = self
                        .http
                        .post(format!("{}/graphql", self.base))
                        .bearer_auth(&token)
                        .json(&json!({"query": twin}))
                        .send()
                        .await?;
                    let status = response.status();
                    let graphql = Self::body(&mut response).await?;
                    if let Some(error) = crate::load::response_error(
                        crate::workload::Kind::Graphql,
                        status,
                        &graphql,
                    ) {
                        anyhow::bail!("{label} twin: {error}");
                    }
                    let data: Value = serde_json::from_slice(&graphql)?;
                    let mcp: Value = serde_json::from_slice(&body)?;
                    let only = |value: &Value| {
                        value
                            .as_object()
                            .filter(|o| o.len() == 1)
                            .and_then(|o| o.values().next())
                            .cloned()
                    };
                    let expected = only(&data["data"]);
                    ensure!(
                        expected.is_some() && expected == only(&mcp["result"]["structuredContent"]),
                        "{label} differs from its GraphQL twin for {}",
                        user.role
                    );
                }
            }
        }
        Ok(())
    }
}

impl Client {
    fn new(replay: &Replay) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?,
            base: format!("http://localhost:{}", replay.stack.engine.port),
        })
    }
}

impl Replay {
    async fn run(&self) -> anyhow::Result<Value> {
        let client = Client::new(self)?;
        client.warm(self).await?;
        let mut report = Report::default();
        let mut id = 0;
        for index in 0..self.sessions {
            let (profile, user, steps) = self.session(index);
            let token = crate::draw::token(&self.jwt, &user)?;
            for step in steps {
                id += 1;
                let label = step.request.as_str();
                let (elapsed, miss, _) = client
                    .send(&self.requests[label], &token, id)
                    .await
                    .with_context(|| format!("session {index}, {label}"))?;
                report.record(profile, label, index, step.at_s, elapsed, miss);
            }
        }
        Ok(report.finish(self))
    }
}

/// Start Chinook once and alternate variant order. Flush each run before
/// starting the next, so repeats never multiply the live sample set.
pub fn bench(args: &crate::bench::BenchArgs) -> anyhow::Result<()> {
    bench_with_probe(args, None)
}

/// With a probe, rotate variants through every position on fresh engines.
pub fn bench_with_probe(
    args: &crate::bench::BenchArgs,
    probe: Option<(Probe, usize)>,
) -> anyhow::Result<()> {
    use crate::report::Machine;
    use crate::stack::{Cpus, Running};
    use std::fs;
    use std::io::{BufWriter, Read, Write};

    ensure!((1..=64).contains(&args.repeat), "expected 1..=64 rounds");
    let mut input = String::new();
    fs::File::open(&args.workload)?
        .take(MAX_INPUT as u64 + 1)
        .read_to_string(&mut input)?;
    let replay = Replay::parse(&input)?;
    let root = std::path::absolute(&args.root)?;
    let logs = std::path::absolute(&args.out)?.with_extension("logs");
    fs::create_dir_all(&logs)?;
    let machine = Machine::detect();
    let stamp = crate::report::Stamp::detect();
    let cpus = Cpus::new(machine.cpus)?;
    // This subcommand drives the client on the calling thread. Reserve
    // core zero for the engine just as bench's pinned child client does.
    let affinity = std::process::Command::new("taskset")
        .args(["-pc", &cpus.others, &std::process::id().to_string()])
        .output()?;
    ensure!(
        affinity.status.success(),
        "could not pin replay client: {}",
        String::from_utf8_lossy(&affinity.stderr)
    );
    let stack = &replay.stack;
    ensure!(
        stack.processes.is_empty() && stack.engine.synthetic.is_none(),
        "expected a compose stack with file metadata"
    );
    let read = |path: &std::path::PathBuf| -> anyhow::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(root.join(path))?)?)
    };
    let inputs = stack
        .engine
        .metadata
        .iter()
        .map(read)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut metadata = crate::metadata::compose(&inputs)?;
    metadata["supergraph"] = read(&replay.graphql_config)?["supergraph"].take();
    if let Some((mode, _)) = probe {
        mode.configure(&mut metadata)?;
    }
    let path = logs.join("metadata.json");
    fs::write(&path, serde_json::to_vec(&metadata)?)?;
    let mut running = Running::new(&root, &logs);
    if let Some(compose) = &stack.compose {
        running.compose_up(compose, &cpus.others)?;
    } else {
        ensure!(probe.is_some(), "expected compose");
    }
    let mut variants: Vec<_> = args
        .variants
        .iter()
        .map(|v| (v.name.as_str(), std::path::Path::new(&v.bin_dir)))
        .collect();
    if variants.is_empty() {
        variants.push(("default", &args.bin_dir));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut out = BufWriter::new(fs::File::create(&args.out)?);
    write!(out, "[")?;
    for round in 1..=args.repeat {
        for (position, &(variant, dir)) in variants.iter().enumerate() {
            crate::say(&format!("agent sessions: round {round}, {variant}"));
            running.start_engine(
                "replay",
                &stack.engine,
                &path,
                &std::path::absolute(dir)?,
                &cpus.engine_one,
            )?;
            let mut entry = json!({"harness":crate::HARNESS, "stamp":stamp,
                "round":round, "variant":variant, "machine":machine, "seed":replay.seed});
            if let Some((mode, clients)) = probe {
                entry["probe"] = json!(mode);
                entry["clients"] = json!(clients);
                entry["position"] = json!(position + 1);
                entry["report"] = runtime.block_on(mode.run(&replay, clients))?;
            } else {
                entry["sessions"] = json!(replay.sessions);
                entry["hit_floor_ns"] = json!(HIT_FLOOR_NS);
                entry["report"] = runtime.block_on(replay.run())?;
            }
            running.stop("replay");
            if round != 1 || variant != variants[0].0 {
                write!(out, ",")?;
            }
            serde_json::to_writer(&mut out, &entry)?;
            out.flush()?;
        }
        variants.reverse();
        if probe.is_some() && round % 2 == 0 {
            variants.rotate_left(1);
        }
    }
    writeln!(out, "]")?;
    out.flush()?;
    // Match bench's stdout without accumulating all rounds in memory.
    std::io::copy(
        &mut fs::File::open(&args.out)?,
        &mut std::io::stdout().lock(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn seed_reproduces_the_session_and_its_optional_follow_ups() {
        let mut replay = Replay::parse(WORKLOAD).unwrap();
        // Pin the measured schedule in docs/adr/0008/as-built/235-cache-justification.md.
        let mut requests = 0;
        let mut calls = 0;
        for index in 0..replay.sessions {
            let (_, _, steps) = replay.session(index);
            for step in steps {
                requests += 1;
                if replay.requests[&step.request].is_tool() {
                    calls += 1;
                }
            }
        }
        assert_eq!((requests, calls), (1_656, 786));
        let schedule = |r: &Replay| {
            (0..8)
                .map(|i| {
                    let (_, user, steps) = r.session(i);
                    (
                        user.name,
                        steps
                            .map(|s| (s.at_s, s.request.clone()))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let first = schedule(&replay);
        assert_eq!(first, schedule(&replay));
        assert_ne!(first[0].0, first[1].0);
        for (_, steps) in &first {
            assert_eq!(steps[0], (0, "discover".to_owned()));
            assert!(steps.contains(&(18, "count".to_owned())));
        }
        replay.seed += 1;
        assert_ne!(first, schedule(&replay));
    }

    #[test]
    fn hits_do_not_refresh_the_ttl_or_cross_sessions() {
        let mut counts = Counts::default();
        for at in [0, 4, 8, 38, 60, 68] {
            counts.record(0, at, 1000);
        }
        counts.record(1, 0, 1000);
        let windows = counts.windows(true);
        // 4 and 8 are both recent. Only 4 hits a 5 s entry filled at 0.
        // Equality expires. Even a 60 s entry misses at 60, then hits at 68.
        assert_eq!(windows.each_ref().map(|w| w.repeats), [2, 4, 5]);
        assert_eq!(windows.each_ref().map(|w| w.hits), [1, 3, 4]);
        assert_eq!(windows.each_ref().map(|w| w.saved_ns), [1000, 3000, 4000]);
        assert!((windows[0].repeat_ratio - 2.0 / 7.0).abs() < 1e-9);
    }

    #[test]
    fn splits_misses_and_keeps_auth_and_transport_on_a_hit() {
        let header = "authentication_middleware;dur=0.021, send_request;dur=1.200, read_response_body;dur=0.005, total;dur=1.500";
        let cost = Miss::read(header, true).unwrap();
        assert_eq!(cost.connector_ns, 1_205_000);
        assert_eq!(cost.engine_ns, 295_000);
        assert_eq!(cost.avoidable_ns, 1_455_700);
        assert!(Miss::read("total;dur=1.500", true).is_err());
        assert_eq!(
            Miss::read("total;dur=0.040", false).unwrap().avoidable_ns,
            0
        );
    }

    #[test]
    fn report_keeps_roles_tenants_and_pages_apart() {
        let replay = Replay::parse(WORKLOAD).unwrap();
        let mut report = Report::default();
        for (profile, request) in [
            (0, "first"),
            (1, "first"),
            (2, "first"),
            (0, "next"),
            (0, "first"),
        ] {
            report.record(
                profile,
                request,
                0,
                1,
                2_000_000,
                Miss {
                    connector_ns: 900_000,
                    engine_ns: 100_000,
                    avoidable_ns: 950_000,
                },
            );
        }
        let result = report.finish(&replay);
        let keys = result["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 4);
        let repeated = keys.iter().find(|k| k["requests"] == 2).unwrap();
        assert_eq!(repeated["role"], "admin");
        assert_eq!(repeated["session_variables"]["x-mokeql-tenant"], "a");
        assert_eq!(repeated["params"]["arguments"]["offset"], 0);
        assert_eq!(repeated["windows"][0]["saved_ns"], 950_000);
        assert_eq!(result["latency_us"]["first"]["p99"], 2000.0);
    }

    #[test]
    fn a_reopened_card_is_a_repeat_but_cannot_hit_a_result_cache() {
        let replay = Replay::parse(WORKLOAD).unwrap();
        let mut report = Report::default();
        for at in [2, 6] {
            report.record(
                0,
                "card",
                0,
                at,
                100_000,
                Miss::read("total;dur=0.040", false).unwrap(),
            );
        }
        let result = report.finish(&replay);
        let window = &result["keys"][0]["windows"][0];
        assert_eq!(window["repeats"], 1);
        assert_eq!(window["hits"], 0);
        assert_eq!(window["saved_ns"], 0);
    }

    #[test]
    fn replay_files_exist_and_the_fixture_accepts_the_workload_jwts() {
        let replay = Replay::parse(WORKLOAD).unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let stack = replay.stack;
        for path in stack
            .engine
            .metadata
            .iter()
            .chain([&replay.graphql_config, &stack.compose.unwrap().file])
        {
            assert!(root.join(path).is_file(), "{path:?}");
        }
        let config: Value =
            serde_json::from_slice(&std::fs::read(root.join(stack.engine.authn_config)).unwrap())
                .unwrap();
        let jwt = &config["definition"]["mode"]["jwt"];
        assert_eq!(jwt["key"]["fixed"]["algorithm"], "HS256");
        assert_eq!(jwt["key"]["fixed"]["key"]["value"], replay.jwt.hs256_key);
        assert_eq!(
            jwt["claimsConfig"]["namespace"]["location"],
            format!("/{}", replay.jwt.claims_namespace)
        );
    }

    #[test]
    fn percentiles_slice_by_role_and_pool_all_individual_samples() {
        let replay = Replay::parse(WORKLOAD).unwrap();
        let mut report = Report::default();
        for (profile, elapsed) in [(0, 2_000_000), (1, 3_000_000), (2, 5_000_000)] {
            report.record(
                profile,
                "lookup",
                0,
                1,
                elapsed,
                Miss {
                    connector_ns: 900_000,
                    engine_ns: 100_000,
                    avoidable_ns: 950_000,
                },
            );
        }
        let result = report.finish(&replay);
        assert_eq!(result["by_role_us"]["admin"]["lookup"]["p99"], 3000.0);
        assert_eq!(result["by_role_us"]["user"]["lookup"]["p50"], 5000.0);
        assert_eq!(result["overall_us"]["p50"], 3000.0);
        assert_eq!(
            result["keys"][0]["miss_totals_ns"]["engine_overhead"],
            1_100_000
        );
    }

    const WORKLOAD: &str = include_str!("../workloads/replay/mcp_agent_sessions.json");

    #[test]
    fn reads_the_invoice_replay_and_refuses_ambiguous_or_unbounded_inputs() {
        let replay = Replay::parse(WORKLOAD).unwrap();
        assert_eq!(
            replay.requests["lookup"].name(),
            Some("get_invoice_by_invoice_id")
        );
        for (path, bad) in [
            ("/sessions", json!(500_000)),
            ("/steps/1/at_s", json!(150)),
            ("/steps/0/request", json!("unknown")),
            ("/requests/lookup/name", json!("write_invoice")),
            ("/users/0/session_variables", json!({"x-other":1})),
        ] {
            let mut input: Value = serde_json::from_str(WORKLOAD).unwrap();
            *input.pointer_mut(path).unwrap() = bad;
            assert!(Replay::parse(&input.to_string()).is_err(), "{path}");
        }
    }
}
