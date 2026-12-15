//! Opt-in G6 exercise. See the ADR 0031 verification note.
//! Compiled only into the Linux private-preview test binary to share G5's
//! reviewed release, operator credentials, PKI and synthetic issuer adapter.
use super::*;
use latency_harness::{
    load,
    stack::pinned,
    stats::{Summary, median},
    workload::Workload,
};
use reqwest::Client;
use std::{
    fmt::Write as _,
    os::unix::process::ExitStatusExt as _,
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject as _};

// Defaults for Paul to confirm. Run on an isolated sandbox.
const PUBLIC_URL: &str = "http://127.0.0.1:8080";
const PRIVATE_URL: &str = "https://127.0.0.1:9443";
const QUERY: &str = "query G6Probe { notes { id } }";
const VERSION: &str = "2026-07-28";
const SAMPLES: usize = 5000;
const WARMUPS: usize = 1000;
const GATEWAYS: usize = 50;
const PAIRS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(12);
const ORDERS: [&str; 6] = ["abc", "cba", "bca", "acb", "cab", "bac"];
const PATHS: [&str; 2] = ["graphql", "mcp"];

#[test]
fn tables_compare_unrounded_round_medians_and_keep_preview_passes_separate() {
    let reading = |ns| Summary::from_samples(vec![ns, ns * 2]).unwrap();
    let pass = |values: [u64; 3], private| Pass {
        ordinary: ['a', 'b', 'c']
            .into_iter()
            .zip(values.map(|ns| [reading(ns), reading(2 * ns)]))
            .collect(),
        preview: [reading(private), reading(2 * private)],
    };
    let mut passes = [
        pass([100_100, 101_200, 99_000], 1_234_000),
        pass([102_100, 103_200, 101_000], 4_321_000),
    ];
    let output = tables(&passes);
    assert!(output.contains(
        "| `/graphql` | a | 100 / 200 | 102 / 204 | 101 (100–102) | 202 (200–204) | — |"
    ));
    assert!(output.contains("| 102 (101–103) | 204 (202–206) | +1.09% / +1.09% |"));
    assert!(output.contains("| 200 (198–202) | 400 (396–404) | -1.09% / -1.09% |"));
    assert!(output.contains("| `/mcp` | 2.468 / 4.936 | 8.642 / 17.284 |"));

    // An outlier in each pass distinguishes the median over all rounds
    // from taking the midpoint of the two pass medians.
    for p in &mut passes {
        p.ordinary.extend_from_within(..);
        p.ordinary.extend(pass([400_000; 3], 1).ordinary);
    }
    assert!(tables(&passes).contains("| 102 (100–400) | 204 (200–800) | — |"));
}

#[tokio::test]
#[ignore = "requires the two release binaries on an isolated Linux sandbox"]
#[allow(clippy::print_stdout, reason = "opt-in benchmark output")]
async fn verify_preview_deployment_and_cost() {
    println!(
        "G6 orders={} warmups={WARMUPS} samples_per_path={SAMPLES} gateways={GATEWAYS} pairs={PAIRS} timeout={TIMEOUT:?}",
        ORDERS.join(",")
    );
    let passes = [measure(1).await, measure(2).await];
    println!("{}", tables(&passes));
}

struct Pass {
    ordinary: Vec<(char, [Summary; 2])>,
    preview: [Summary; 2],
}

async fn measure(pass: usize) -> Pass {
    let dir = tempfile::tempdir().unwrap();
    let graph = synthetic_graph().await;
    let peer = deploy(dir.path(), &graph);
    let work = workload();
    let mut ordinary = Vec::new();
    for (round, order) in ORDERS.into_iter().enumerate() {
        assert!(order.len() == 3 && "abc".chars().all(|arm| order.contains(arm)));
        for arm in order.chars() {
            let mut engine = start(dir.path(), arm).await;
            let result = load::run(PUBLIC_URL, &work, 1, None, 0, None)
                .await
                .unwrap();
            engine.check();
            engine.check_listeners(arm);
            assert_eq!(result.errors, [0, 0]);
            let label = format!("pass={pass} round={} arm={arm}", round + 1);
            ordinary.push((
                arm,
                report(&label, result.samples.try_into().unwrap(), SAMPLES),
            ));
            check_isolation(dir.path(), &peer, arm).await;
            drop(engine);
        }
    }
    let samples = measure_previews(dir.path(), &peer, &graph).await;
    let preview = report(
        &format!("pass={pass} preview"),
        samples,
        GATEWAYS * (PAIRS - 1),
    );
    Pass { ordinary, preview }
}

#[allow(clippy::print_stdout, reason = "opt-in benchmark output")]
fn report(label: &str, samples: [Vec<u64>; 2], count: usize) -> [Summary; 2] {
    let readings = samples.map(|values| {
        assert_eq!(values.len(), count);
        Summary::from_samples(values).unwrap()
    });
    let [g, m] = readings;
    println!(
        "G6 {label} n={count} graphql_ns={}/{} mcp_ns={}/{}",
        g.p50, g.p99, m.p50, m.p99
    );
    readings
}

// Keep nanoseconds through the median and the comparison.
#[allow(
    clippy::cast_precision_loss,
    reason = "request times in nanoseconds fit in 53 bits"
)]
fn tables(passes: &[Pass; 2]) -> String {
    let micros = |ns: f64| format!("{:.0}", ns / 1000.0);
    let mut out = String::from(
        "| Path | Setup | First p50 / p99 | Repeat p50 / p99 | p50 (range) | p99 (range) | vs a, p50 / p99 |\n|---|---|---:|---:|---:|---:|---:|\n",
    );
    for (index, path) in PATHS.into_iter().enumerate() {
        let mut baseline = [0.0; 2];
        for arm in ['a', 'b', 'c'] {
            write!(out, "| `/{path}` | {arm} |").unwrap();
            let mut all = [Vec::new(), Vec::new()];
            for pass in passes {
                let mut round = [Vec::new(), Vec::new()];
                for (_, readings) in pass.ordinary.iter().filter(|(a, _)| *a == arm) {
                    let s = readings[index];
                    round[0].push(s.p50 as f64);
                    round[1].push(s.p99 as f64);
                }
                let [p50, p99] = round.each_ref().map(|v| micros(median(v).unwrap()));
                write!(out, " {p50} / {p99} |").unwrap();
                for (values, more) in all.iter_mut().zip(round) {
                    values.extend(more);
                }
            }
            let medians = all.map(|values| {
                let mid = median(&values).unwrap();
                let min = values.iter().copied().reduce(f64::min).unwrap();
                let max = values.iter().copied().reduce(f64::max).unwrap();
                write!(out, " {} ({}–{}) |", micros(mid), micros(min), micros(max)).unwrap();
                mid
            });
            if arm == 'a' {
                baseline = medians;
                out.push_str(" — |\n");
            } else {
                let change = |i: usize| (medians[i] / baseline[i] - 1.0) * 100.0;
                writeln!(out, " {:+.2}% / {:+.2}% |", change(0), change(1)).unwrap();
            }
        }
    }
    out.push_str(
        "\n| Private request | First p50 / p99 (ms) | Repeat p50 / p99 (ms) |\n|---|---:|---:|\n",
    );
    for (index, path) in PATHS.into_iter().enumerate() {
        write!(out, "| `/{path}` |").unwrap();
        for pass in passes {
            let s = pass.preview[index];
            write!(
                out,
                " {:.3} / {:.3} |",
                s.p50 as f64 / 1e6,
                s.p99 as f64 / 1e6
            )
            .unwrap();
        }
        out.push('\n');
    }
    out
}

async fn synthetic_graph() -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut graph = rows(false, listener.local_addr().unwrap());
    // Identical Notes definitions, with Articles only for the operator.
    for permission in graph["subgraphs"][0]["objects"][5]["definition"]["permissions"]
        .as_array_mut()
        .unwrap()
    {
        permission["output"]["allowedFields"] = json!(["id"]);
    }
    let app = Router::new().route(
        "/query",
        post(|Json(body): Json<Value>| async move {
            let predicate = &body["query"]["predicate"];
            let rows = if predicate["type"] == "and" {
                let terms = &predicate["expressions"];
                assert_eq!(terms[0]["value"]["value"], json!(["7", "9"]));
                assert_eq!(terms[1]["value"]["value"], json!(["9", "12"]));
                json!([{"id":"9"}])
            } else {
                assert_eq!(predicate["value"]["value"], json!(["7", "9"]));
                json!([{"id":"7"},{"id":"9"}])
            };
            Json(json!([{"rows":rows}]))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    graph
}

fn workload() -> Workload {
    let auth = format!("Bearer {}", bearer("mokeql:read", &json!(PUBLIC)));
    let work: Workload = serde_json::from_value(json!({
        "name":"ordinary", "endpoint":"/graphql",
        "profiles":[{"name":"one","concurrency":1,"engine_cores":"one"}],
        "warmup":{"requests":WARMUPS},"measure":{"requests":2*SAMPLES},
        "requests":[
            {"name":"graphql","query":QUERY,"headers":{"authorization":auth}},
            {"name":"mcp","endpoint":"/mcp","headers":{
                "authorization":auth,"mcp-method":"tools/list","mcp-protocol-version":VERSION,
                "accept":"application/json, text/event-stream"
            },"body":{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{
                "io.modelcontextprotocol/protocolVersion":VERSION,
                "io.modelcontextprotocol/clientCapabilities":{}
            }}}}
        ]
    }))
    .unwrap();
    work.check().unwrap();
    work
}

struct Peer {
    client: Client,
    fingerprint: [u8; 32],
    token: String,
}

fn deploy(dir: &Path, graph: &Value) -> Peer {
    use std::os::unix::fs::OpenOptionsExt as _;
    for name in ["journal", "checkpoint"] {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join(name))
            .unwrap();
    }
    stage_release(dir, graph.clone(), None);
    fs::write(dir.join("auth"), policy().to_string()).unwrap();
    transport_tests::pki(dir);
    let leaf = CertificateDer::from_pem_file(dir.join("valid.pem")).unwrap();
    let fingerprint = Sha256::digest(leaf.as_ref());
    reviewed_grants(dir);
    // The production process stays idle until the negative probes. Never
    // send a lookup off-box. Successful reads use G5's loopback fixture.
    let lookup = json!({"expectedTenant":"north","resource":RESOURCE,
        "roleScopes":{"reviewer":["mokeql:read"],"analyst":["mokeql:read"]},
        "endpoint":{"url":"https://issuer.invalid/lookup","bearerToken":{"valueFromEnv":"MOKEQL_G6_LOOKUP"}}
    });
    fs::write(dir.join("lookup"), lookup.to_string()).unwrap();
    let config = json!({
        "issuer":"issuer","reviewer":{"issuer":"issuer","subject":"independent"},
        "tls":{"chain":"server.pem","key":"server.key","clientCa":"root.pem","crl":"crl.pem"},
        "certificates":{(format!("{fingerprint:x}")):"operator"},
        "grants":"grants","grantPin":"pin","lookup":"lookup",
        "journal":dir.join("journal"),"checkpoint":dir.join("checkpoint"),
        "readOnly":{"models":["default:Notes"],"releaseDigest":fs::read_to_string(dir.join("release")).unwrap()}
    });
    fs::write(dir.join("preview"), config.to_string()).unwrap();
    let client = trusted(dir)
        .identity(
            reqwest::Identity::from_pem(
                &[
                    fs::read(dir.join("valid.pem")).unwrap(),
                    fs::read(dir.join("valid.key")).unwrap(),
                ]
                .concat(),
            )
            .unwrap(),
        )
        .build()
        .unwrap();
    Peer {
        client,
        fingerprint: fingerprint.into(),
        token: bearer("mokeql:read mokeql:preview", &json!(RESOURCE)),
    }
}

fn trusted(dir: &Path) -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_built_in_root_certs(false)
        .no_gzip()
        .no_zstd()
        .timeout(TIMEOUT)
        .add_root_certificate(
            reqwest::Certificate::from_pem(&fs::read(dir.join("root.pem")).unwrap()).unwrap(),
        )
}

struct Engine(Child);

impl Engine {
    // /proc/net includes the connector and the client. Match socket inodes
    // to this child before counting TCP_LISTEN (0A) on either IP family.
    fn check_listeners(&self, arm: char) {
        let sockets: Vec<_> = fs::read_dir(format!("/proc/{}/fd", self.0.id()))
            .unwrap()
            .map(|entry| fs::read_link(entry.unwrap().path()))
            .filter_map(|link| match link {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                other => Some(other.unwrap()),
            })
            .collect();
        let mut listeners = Vec::new();
        for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
            for line in fs::read_to_string(table).unwrap().lines().skip(1) {
                let fields: Vec<_> = line.split_whitespace().collect();
                if fields[3] == "0A" && sockets.contains(&format!("socket:[{}]", fields[9]).into())
                {
                    listeners.push(fields[1].to_owned());
                }
            }
        }
        listeners.sort();
        let loopback = u32::from_ne_bytes([127, 0, 0, 1]);
        let mut expected = vec![format!("{loopback:08X}:{:04X}", 8080)];
        if arm == 'c' {
            expected.push(format!("{loopback:08X}:{:04X}", 9443));
        }
        assert_eq!(listeners, expected, "unexpected listeners for {arm}");
    }

    fn check(&mut self) {
        if let Some(status) = self
            .0
            .try_wait()
            .expect("infrastructure failure inspecting engine")
        {
            if let Some(signal) = status.signal() {
                panic!("infrastructure failure: engine ended on signal {signal}");
            }
            panic!("engine exited unexpectedly: {status}");
        }
    }
}

impl Drop for Engine {
    #[allow(
        clippy::print_stderr,
        reason = "diagnose a transport failure during unwinding"
    )]
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.check();
        } else if let Ok(Some(status)) = self.0.try_wait()
            && let Some(signal) = status.signal()
        {
            eprintln!("infrastructure failure: engine ended on signal {signal}");
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start(dir: &Path, arm: char) -> Engine {
    let exe = std::env::current_exe().unwrap();
    let release = exe.parent().unwrap().parent().unwrap();
    let bin = release.join(if arm == 'a' { "../ordinary" } else { "mokeql" });
    let help = Command::new(&bin)
        .arg("--help")
        .output()
        .expect("infrastructure failure launching binary");
    if let Some(signal) = help.status.signal() {
        panic!("infrastructure failure: help ended on signal {signal}");
    }
    assert!(help.status.success());
    assert_eq!(
        String::from_utf8(help.stdout)
            .unwrap()
            .lines()
            .any(|line| line.split_whitespace().next() == Some("preview")),
        arm != 'a',
        "wrong binary for arm {arm}"
    );
    let log = dir.join("engine.log");
    let output = fs::File::create(&log).unwrap();
    let mut command = pinned("0", &bin);
    command
        .current_dir(dir)
        .env_clear()
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            "--metadata-path",
            "graph.json",
            "--authn-config-path",
            "auth",
        ])
        .env("MOKEQL_APPROVED_RELEASE_FILE", "release")
        .stdout(output.try_clone().unwrap())
        .stderr(output);
    if arm == 'c' {
        command
            .env("MOKEQL_PREVIEW_CONFIG", "preview")
            .env("MOKEQL_G6_LOOKUP", "synthetic-lookup");
    }
    let mut engine = Engine(
        command
            .spawn()
            .expect("infrastructure failure launching engine"),
    );
    let client = trusted(dir).build().unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        engine.check();
        let log = fs::read_to_string(&log).unwrap();
        if (arm != 'c' || log.contains("private preview listener ready"))
            && client
                .get(format!("{PUBLIC_URL}/health"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
        {
            assert!(arm == 'c' || !log.contains("preview"));
            return engine;
        }
        assert!(Instant::now() < deadline, "listener did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn private_post(client: &Client, url: &str, path: &str, token: &str) -> reqwest::RequestBuilder {
    let post = client.post(format!("{url}/{path}")).bearer_auth(token);
    if path == "graphql" {
        post.json(&json!({"target":"reader","query":QUERY}))
    } else {
        post.header("mcp-protocol-version", VERSION)
            .header("mcp-method", "tools/list")
            .json(&json!({"target":"reader","method":"tools/list"}))
    }
}

async fn check_public(plain: &Client, url: &str, peer: &Peer) {
    for path in ["graphql", "mcp"] {
        let replay = private_post(plain, url, path, &peer.token)
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), 400);
    }
    // A target may cause rejection, but must never select the private result.
    // A normal request must still succeed on this exact generation.
    let ordinary = bearer("mokeql:read", &json!(PUBLIC));
    // Replay with an otherwise valid public body too. The next request
    // changes only the bearer and must succeed on both frontends.
    for (token, with_target, replay) in [
        (&peer.token, false, true),
        (&ordinary, false, false),
        (&ordinary, true, false),
    ] {
        let mut query = json!({"query":QUERY});
        let mut list = workload().requests[1].body.take().unwrap();
        if with_target {
            query["target"] = json!("reader");
            list["target"] = json!("reader");
        }
        let response = plain
            .post(format!("{url}/graphql"))
            .bearer_auth(token)
            .json(&query)
            .send()
            .await
            .unwrap();
        if replay {
            assert_eq!(response.status(), 400);
        } else if response.status().is_success() {
            let value: Value = response.json().await.unwrap();
            assert_eq!(value["data"]["notes"], json!([{"id":"7"},{"id":"9"}]));
        } else {
            assert!(with_target && response.status().is_client_error());
        }
        let response = plain
            .post(format!("{url}/mcp"))
            .bearer_auth(token)
            .header("mcp-protocol-version", VERSION)
            .header("mcp-method", "tools/list")
            .header("accept", "application/json, text/event-stream")
            .json(&list)
            .send()
            .await
            .unwrap();
        if replay {
            assert_eq!(response.status(), 400);
        } else if response.status().is_success() {
            let value: Value = response.json().await.unwrap();
            if value.get("error").is_some() {
                assert!(with_target && value.get("result").is_none());
            } else {
                let tools = value["result"]["tools"].as_array().unwrap();
                assert!(tools.iter().any(|t| t["name"] == "query_articles"));
                assert!(!tools.iter().any(|t| t["name"] == "query_reports"));
            }
        } else {
            assert!(with_target && response.status().is_client_error());
        }
    }
    let metrics = plain
        .get(format!("{url}/metrics"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!metrics.contains("mokeql_preview"));
    for marker in [
        "reviewer",
        "analyst",
        "operator",
        "reader",
        "G6Probe",
        &peer.token,
    ] {
        assert!(!metrics.contains(marker));
    }
}

async fn check_isolation(dir: &Path, peer: &Peer, arm: char) {
    let journal = || fs::read_to_string(dir.join("journal")).unwrap();
    let before = journal();
    let no_scope = bearer("mokeql:read", &json!(RESOURCE));
    let plain = trusted(dir).build().unwrap();
    check_public(&plain, PUBLIC_URL, peer).await;
    assert_eq!(journal(), before);

    if arm == 'c' {
        let missing_cert = private_post(&plain, PRIVATE_URL, "graphql", &peer.token)
            .send()
            .await;
        assert!(missing_cert.is_err());

        for path in ["graphql", "mcp"] {
            let denied = private_post(&peer.client, PRIVATE_URL, path, &no_scope)
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), 403);
            assert!(denied.bytes().await.unwrap().is_empty());
        }
        let records = journal();
        let added = records.strip_prefix(&before).unwrap();
        assert_eq!(added.lines().count(), 2);
        assert!(!added.contains(&no_scope) && !added.contains("G6Probe"));
        for line in added.lines() {
            let record: Value = serde_json::from_str(line).unwrap();
            assert_eq!(record["phase"], "refusal");
            assert_eq!(record["reason"], "policy");
            assert!(record["operator"].is_null());
            assert!(record["requested_target"].is_null());
        }
    } else {
        assert_eq!(
            tokio::net::TcpStream::connect("127.0.0.1:9443")
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::ConnectionRefused
        );
    }

    let log = fs::read_to_string(dir.join("engine.log")).unwrap();
    for marker in [
        "G6Probe",
        "operator",
        "reader",
        "synthetic-lookup",
        &no_scope,
        "reviewer",
        "analyst",
        &peer.token,
    ] {
        assert!(!log.contains(marker));
    }
}

// One warm-up pair and four measured pairs exhaust each fresh gateway's
// ten admissions. Never change the rate limit or time a refusal as a read.
async fn measure_previews(dir: &Path, peer: &Peer, graph: &Value) -> [Vec<u64>; 2] {
    let tls = transport::Tls {
        chain: dir.join("server.pem"),
        key: dir.join("server.key"),
        client_ca: dir.join("root.pem"),
        crl: dir.join("crl.pem"),
    };
    let mut samples = [Vec::new(), Vec::new()];
    for batch in 0..GATEWAYS {
        let (fixture, state) = enroll(graph.clone(), peer.fingerprint).await;
        let socket = transport::Listener::bind("127.0.0.1:0".parse().unwrap(), &tls).unwrap();
        let url = format!("https://{}", socket.address());
        let task = tokio::spawn(socket.serve(std::sync::Arc::new(fixture.gateway)));
        for pair in 0..PAIRS {
            for (index, path) in PATHS.into_iter().enumerate() {
                let request = private_post(&peer.client, &url, path, &peer.token)
                    .build()
                    .unwrap();
                let start = Instant::now();
                let response = peer.client.execute(request).await.unwrap();
                let status = response.status();
                let private = response
                    .headers()
                    .get("cache-control")
                    .is_some_and(|h| h == "private, no-store")
                    && !response.headers().contains_key("etag");
                let body = response.bytes().await.unwrap();
                let elapsed = u64::try_from(start.elapsed().as_nanos()).unwrap();
                assert_eq!(status, 200);
                assert!(private);
                let result: Value = serde_json::from_slice(&body).unwrap();
                if path == "graphql" {
                    assert_eq!(result, json!({"data":{"notes":[{"id":"9"}]}}));
                } else {
                    assert_eq!(result["tools"].as_array().unwrap().len(), 1);
                    assert_eq!(result["tools"][0]["name"], "query_notes");
                }
                if pair > 0 {
                    samples[index].push(elapsed);
                }
            }
        }
        let records = lines(&fixture.preview);
        assert_eq!(records.len(), 50);
        assert_eq!(
            records.iter().filter(|r| r["outcome"] == "success").count(),
            10
        );
        let log = fs::read_to_string(fixture.preview.path()).unwrap();
        for marker in [
            "G6Probe",
            "trusted-reader",
            "trusted-operator",
            "query_notes",
            "x-mokeql-projects",
            r#""id":"9""#,
            &peer.token,
        ] {
            assert!(!log.contains(marker));
        }
        let access = lines(&fixture.access);
        assert_eq!(access.len(), 10);
        assert!(
            access
                .iter()
                .all(|r| r["principal"]["subject"] == "operator")
        );

        if batch == 0 {
            // After ten successful previews, probe the very same generation
            // over its public HTTP routes, including the default metrics.
            let public = crate::get_base_routes(state.clone(), 8192).merge(crate::get_mcp_route(
                state,
                &[],
                8192,
            ));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let app = public.into_make_service_with_connect_info::<std::net::SocketAddr>();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            check_public(&peer.client, &base, peer).await;
            assert_eq!(fs::read_to_string(fixture.preview.path()).unwrap(), log);
            server.abort();
        }
        task.abort();
    }
    samples
}
