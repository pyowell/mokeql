//! Private fixtures for the on-demand Linux measurements. All times are
//! client-observed except the engine's own signal-to-publication log.
#![allow(clippy::print_stderr)]

use super::*;
use latency_harness::{
    load, metadata,
    report::{Latency, Machine, RunReport},
    stack::{Running, pinned},
    stats::Summary,
    workload::{Stack, Workload},
};
use std::collections::BTreeMap;
use std::path::Path;
use synthetic_supergraph::{
    ModelKind, Permissions, Shape, generate, model_kind, role_name, select_many_root_field,
};

fn head() -> std::ffi::OsString {
    std::env::var_os("MOKEQL_HEAD_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_mokeql").into())
}

fn rss(engine: &Engine, file: &str, key: &str) -> u64 {
    let path = format!("/proc/{}/{file}", engine.pid.as_raw_pid());
    let text = fs::read_to_string(path).unwrap();
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .unwrap();
    value.split_whitespace().next().unwrap().parse().unwrap()
}

fn resident(engine: &Engine) -> u64 {
    rss(engine, "smaps_rollup", "Rss:")
}

fn reload_times(engine: &Engine) -> Vec<u64> {
    engine
        .log()
        .lines()
        .filter(|s| s.starts_with("published metadata generation "))
        .map(|s| s.split_whitespace().nth(5).unwrap().parse().unwrap())
        .collect()
}

async fn report_memory(engine: &Engine) {
    let peak = rss(engine, "status", "VmHWM:");
    sleep(Duration::from_secs(5)).await;
    eprintln!(
        "peak_kib={peak} idle_5s_kib={} reload_us={:?}",
        resident(engine),
        reload_times(engine)
    );
}

type Samples = BTreeMap<&'static str, Vec<u64>>;

fn summarize(phase: &str, mut samples: Samples) {
    assert_eq!(samples.len(), 5);
    samples.insert("mix", samples.values().flatten().copied().collect());
    for (name, values) in samples {
        let count = values.len();
        let latency = Latency::from(Summary::from_samples(values).unwrap());
        eprintln!(
            "{phase} {name} count={count} latency_us={}",
            serde_json::to_string(&latency).unwrap()
        );
    }
}

// Stop the clock at the last response byte, before JSON validation.
async fn timed_json(socket: &mut Http, request: Request<Body>) -> (Value, u64) {
    let (response, elapsed) = socket.timed(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    (
        serde_json::from_slice(response.body()).unwrap(),
        u64::try_from(elapsed.as_nanos()).unwrap(),
    )
}

async fn mixed_round(socket: &mut Http, engine: &Engine, samples: &mut Samples) {
    for (name, request, field) in [
        ("graphql", graphql(NOTES), "/data/notes/0/id"),
        (
            "explain",
            post_json("/v1/explain", &json!({"query":NOTES})),
            "/explain",
        ),
        ("jsonapi", get("/v1/rest/default/Notes"), "/data/0"),
        ("list", mcp("tools/list", json!({})), "/result/tools/0/name"),
        (
            "call",
            call("query_notes"),
            "/result/structuredContent/rows/0/id",
        ),
    ] {
        let (response, elapsed) = timed_json(socket, request).await;
        samples.entry(name).or_default().push(elapsed);
        assert!(
            response.pointer(field).is_some_and(|v| !v.is_null()),
            "{field}: {response}"
        );
    }
    // Probe listener availability separately from the five timed paths.
    let health = reqwest::get(format!("http://{}/health", engine.address))
        .await
        .inspect_err(|_| engine.running())
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
}

pub(super) async fn mixed() {
    eprintln!(
        "machine={}",
        serde_json::to_string(&Machine::detect()).unwrap()
    );
    let mut graph = graph();
    let gate = connector(&mut graph).await;
    let (engine, _) = Engine::launch(Command::new(head()), &graph, &noauth("editor")).await;
    let mut socket = engine.connect().await;
    mixed_round(&mut socket, &engine, &mut Samples::new()).await;
    eprintln!("warm_kib={}", resident(&engine));
    let mut before = Samples::new();
    for _ in 0..200 {
        mixed_round(&mut socket, &engine, &mut before).await;
    }
    summarize("before", before);
    let mut during = Samples::new();
    let finished = AtomicBool::new(false);
    tokio::join!(
        async {
            while !finished.load(Ordering::Relaxed) {
                mixed_round(&mut socket, &engine, &mut during).await;
            }
        },
        async {
            for n in 2..=33 {
                configure(&mut graph, &json!({"compactThreshold": 5 + n % 2}));
                engine.reload(&graph, n).await;
            }
            finished.store(true, Ordering::Relaxed);
        }
    );
    summarize("during", during);
    let mut after = Samples::new();
    for _ in 0..200 {
        mixed_round(&mut socket, &engine, &mut after).await;
    }
    summarize("after", after);
    report_memory(&engine).await;

    // Exceed the normalized cache's weight bound with distinct large
    // texts, then retain a real reader while further versions come and go.
    for i in 0..48 {
        let text = format!("query Burst{i} {}{{ __typename }}", " ".repeat(48 * 1024));
        let reply = answer(&mut socket, graphql(&text)).await;
        assert!(reply["data"]["__typename"].is_string(), "{reply}");
    }
    gate.hold.store(true, Ordering::Relaxed);
    let held = tokio::spawn(async move { answer(&mut socket, graphql(ARTICLES)).await });
    timeout(WAIT, gate.entered.notified()).await.unwrap();
    for n in 34..=49 {
        engine.reload(&graph, n).await;
    }
    sleep(Duration::from_secs(5)).await;
    eprintln!("idle_workers_with_reader_kib={}", resident(&engine));
    gate.release.notify_one();
    let reply = held.await.unwrap();
    assert!(reply["data"]["articles"][0]["id"].is_string(), "{reply}");
    report_memory(&engine).await;
    assert_eq!(
        engine.metric("mokeql_metadata_reload_failures_total").await,
        0
    );
}

fn workload(requests: &Value, warmup: &Value, measure: &Value) -> Workload {
    let plan: Workload = serde_json::from_value(json!({
        "name":"metadata_reload", "endpoint":"/graphql", "order":"shuffled",
        "requests":requests, "warmup":warmup, "measure":measure,
        "profiles":[{"name":"c1","concurrency":1,"engine_cores":"all"}],
    }))
    .unwrap();
    plan.check().unwrap();
    plan
}

async fn run(engine: &Engine, plan: &Workload, index: u64) -> RunReport {
    let url = format!("http://{}", engine.address);
    let data = load::run(&url, plan, 1, None, index, None)
        .await
        .inspect_err(|_| engine.running())
        .unwrap();
    engine.running();
    let report = RunReport::new(plan, data);
    assert_eq!(report.errors, 0, "{:?}", report.error_samples);
    assert!(report.requests > 0);
    report
}

// On the eight-core benchmark machine CPUs 6 and 7 are reserved for
// latency-harness and the in-process connector. Give stock and candidate
// the same CPUs, including the cold reference timer.
const PRESET_CPUS: &str = "0-5";

// Link the private timer against stock's own release libraries, so only
// parse, resolve and build_state count towards ADR 0017's denominator.
fn stock_build(files: &tempfile::TempDir) -> u128 {
    let timer = std::env::var_os("MOKEQL_STOCK_BUILD_BIN").expect("set MOKEQL_STOCK_BUILD_BIN");
    let output = pinned(PRESET_CPUS, Path::new(&timer))
        .env_clear()
        .current_dir(files.path())
        .output()
        .expect("infrastructure failure starting stock timer");
    check_signal(output.status);
    assert!(
        output.status.success(),
        "stock build failed: {}",
        output.status
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .find_map(|s| s.strip_prefix("stock_build_us="))
        .unwrap()
        .parse()
        .unwrap()
}

// Use engine_serves' filtered first/last actor query. Stock sees exactly
// the preset. Only the candidate additionally has a v1 McpConfig.
pub(super) async fn preset(permissions: Permissions) -> (Permissions, Vec<u128>, u128) {
    eprintln!(
        "machine={}",
        serde_json::to_string(&Machine::detect()).unwrap()
    );
    let stock = std::env::var_os("MOKEQL_STOCK_BIN").expect("set MOKEQL_STOCK_BIN");
    let shape = Shape::new(500, 10).unwrap().with_permissions(permissions);
    let connector = in_process::start_connector().await;
    let mut graph = generate(&shape, &format!("http://{connector}"));
    let auth = noauth(&role_name(9));
    let last = (0..500)
        .rev()
        .find(|&index| model_kind(index) == ModelKind::Actor)
        .unwrap();
    let query = format!(
        "query {{ first: {} {{ id movieId movie {{ id rating }} }} \
                   last: {} {{ id movieId movie {{ id rating }} crossMovie {{ id }} }} }}",
        select_many_root_field(0),
        select_many_root_field(last)
    );
    let mut cold = Vec::new();
    let mut expected = Value::Null;
    let mut build_times = Vec::new();
    let mut warm = Vec::new();
    for _ in 0..3 {
        let (baseline, elapsed) =
            Engine::launch(pinned(PRESET_CPUS, Path::new(&stock)), &graph, &auth).await;
        cold.push(elapsed.as_micros());
        expected = answer(&mut baseline.connect().await, graphql(&query)).await;
        warm.push(resident(&baseline));
        assert!(expected.get("errors").is_none(), "{expected}");
        for alias in ["first", "last"] {
            assert!(
                expected["data"][alias][0]["movie"].is_object(),
                "{expected}"
            );
        }
        build_times.push(stock_build(&baseline.files));
    }
    build_times.sort_unstable();
    warm.sort_unstable();
    cold.sort_unstable();
    eprintln!(
        "{permissions} stock_build_us={build_times:?} stock_to_listen_us={cold:?} stock_warm_kib={warm:?}"
    );
    let (engine, _) = Engine::launch(pinned(PRESET_CPUS, Path::new(&head())), &graph, &auth).await;
    let mut socket = engine.connect().await;
    assert_eq!(answer(&mut socket, graphql(&query)).await, expected);
    eprintln!("warm_kib={}", resident(&engine));
    configure(&mut graph, &json!({"compactThreshold":1}));
    engine.replace(graph.to_string());
    let mut observed = Vec::new();
    for (i, phase) in ["before", "during", "after"].into_iter().enumerate() {
        let seconds = if i == 1 {
            // Cover all three builds even with a slow worker. Keep the
            // budget independent of this traffic window.
            2 + (build_times[2].max(cold[2]) * 6).div_ceil(1_000_000)
        } else {
            2
        };
        let plan = workload(
            &json!([{"name":"filtered","query":query}]),
            &json!({"requests":1}),
            &json!({"seconds":seconds}),
        );
        let measure = async {
            let report = run(&engine, &plan, i as u64).await;
            let end = Instant::now();
            eprintln!(
                "{permissions} {phase} {}",
                serde_json::to_string(&report).unwrap()
            );
            (
                end.checked_sub(Duration::from_secs_f64(report.elapsed_s))
                    .unwrap(),
                end,
            )
        };
        if i == 1 {
            let ((start, end), (first, last)) = tokio::join!(measure, async {
                sleep(Duration::from_millis(200)).await;
                let first = Instant::now();
                for n in 2..=4 {
                    let sent = Instant::now();
                    engine.publish(n).await;
                    observed.push(sent.elapsed().as_micros());
                }
                (first, Instant::now())
            });
            eprintln!("{permissions} hup_to_observed_us={observed:?}");
            assert!(
                start < first && last < end,
                "reload outside measured phase, first after start = {:?}, last before end = {:?}",
                first.checked_duration_since(start),
                end.checked_duration_since(last)
            );
        } else {
            measure.await;
        }
    }
    assert_eq!(answer(&mut socket, graphql(&query)).await, expected);
    report_memory(&engine).await;
    assert_eq!(reload_times(&engine).len(), 3);
    assert_eq!(observed.len(), 3);
    let limit = match permissions {
        Permissions::Light => 1_000_000,
        Permissions::Heavy => build_times[1] * 110 / 100,
    };
    (permissions, observed, limit)
}

// The harness's closed loop supports POST. Time GET and 101 through the
// full response on the same setup, using the same percentile calculation.
async fn other_paths(engine: &Engine) -> Value {
    let mut socket = engine.connect().await;
    let mut rest = Vec::new();
    let mut upgrades = Vec::new();
    for i in 0..1100 {
        let request = get("/v1/rest/default/Albums?page%5Blimit%5D=1");
        let (body, elapsed) = timed_json(&mut socket, request).await;
        assert!(body["data"][0].is_object());
        if i >= 100 {
            rest.push(elapsed);
        }
        let (mut ws, elapsed) = timed_upgrade(engine).await;
        if i >= 100 {
            upgrades.push(u64::try_from(elapsed.as_nanos()).unwrap());
        }
        init(&mut ws).await;
        let result = ws.stream.close(None).await;
        check_transport(&ws.child, result);
    }
    json!({
        "jsonapi":Latency::from(Summary::from_samples(rest).unwrap()),
        "upgrade":Latency::from(Summary::from_samples(upgrades).unwrap()),
    })
}

pub(super) async fn compare() {
    eprintln!(
        "machine={}",
        serde_json::to_string(&Machine::detect()).unwrap()
    );
    let main = std::env::var_os("MOKEQL_MAIN_BIN").expect("set MOKEQL_MAIN_BIN");
    let head = head();
    // Use the harness's actual Postgres stack, metadata, and album twins.
    let mut twins: Value = serde_json::from_str(include_str!(
        "../../../latency-harness/workloads/mcp_twins.json"
    ))
    .unwrap();
    let stack: Stack = serde_json::from_value(twins["stack"].take()).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let logs =
        tempfile::tempdir().expect("infrastructure failure creating comparison log directory");
    // The harness's synchronous readiness probe runs its own runtime.
    let mut running = Running::new(&root, logs.path());
    let compose = stack.compose.unwrap();
    let _services = tokio::task::spawn_blocking(move || {
        running
            .compose_up(&compose, "2-7")
            .expect("infrastructure failure starting Postgres");
        running
    })
    .await
    .unwrap();
    let inputs = stack
        .engine
        .metadata
        .iter()
        .map(|path| serde_json::from_slice(&fs::read(root.join(path)).unwrap()).unwrap())
        .collect::<Vec<Value>>();
    let graph = metadata::compose(&inputs).unwrap();
    let auth =
        serde_json::from_slice(&fs::read(root.join(stack.engine.authn_config)).unwrap()).unwrap();
    twins["requests"][0]["name"] = json!("graphql");
    twins["requests"][1]["name"] = json!("call");
    let query = &twins["requests"][0]["query"];
    let plan = workload(
        &json!([
            twins["requests"][0], twins["requests"][1],
            {"name":"persisted", "query":query, "send":"persisted", "pair_of":"graphql"},
            {"name":"explain", "query":query, "endpoint":"/v1/explain"},
            {"name":"list", "endpoint":"/mcp","body":rpc("tools/list",json!({})),
             "headers":{"MCP-Protocol-Version":VERSION, "Mcp-Method":"tools/list"}}
        ]),
        &json!({"seconds":2}),
        &json!({"seconds":8}),
    );
    for round in 0..20 {
        let mut arms = [("main", &main), ("head", &head), ("control", &main)];
        // Alternate each pair and balance which comparison comes first.
        if round % 4 >= 2 {
            arms.swap(1, 2);
        }
        if round % 2 == 1 {
            arms.reverse();
        }
        for (arm, binary) in arms {
            let command = pinned("0", Path::new(binary));
            let (engine, _) = Engine::launch(command, &graph, &auth).await;
            let report = run(&engine, &plan, round).await;
            assert!(
                report
                    .per_request
                    .values()
                    .all(|r| r.requests > 0 && r.registrations == 0)
            );
            let extra = other_paths(&engine).await;
            eprintln!(
                "{}",
                json!({"round":round + 1, "arm":arm, "run":report, "extra":extra})
            );
        }
    }
}
