//! A zero-database connector behind the real GraphQL and NDC clients.
use std::net::SocketAddr;
use std::time::Duration;

use axum::{
    Router,
    extract::ConnectInfo,
    http::{Method, Version},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;

const ROW_SET: &str = r#"[{"rows":[{"id":"fixture"}]}]"#;
const QUERY: &str = "{ notes { id } }";
const FIXTURE_URL: &str = "http://127.0.0.1:1";
const NDC_RESPONSE_LIMIT: usize = 1024;
const REQUEST_BODY_LIMIT: usize = 4096;
const TEST_TIMEOUT: Duration = Duration::from_secs(15);
const SHORT_IDLE: Duration = Duration::from_secs(30);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{address}")
}

fn engine_for(url: &str) -> engine::EngineState {
    let fixture = include_str!("mokeql_names/metadata.json");
    assert!(
        fixture.contains(FIXTURE_URL),
        "connector fixture URL changed"
    );
    let (metadata, auth) = engine::resolve_metadata(
        &fixture.replace(FIXTURE_URL, url),
        r#"{"version":"v3","definition":{"mode":{"noAuth":{"role":"user","sessionVariables":{}}}}}"#,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_string(),
        NDC_RESPONSE_LIMIT,
    )
    .unwrap()
}

async fn query(url: &str) {
    let response = reqwest::Client::new()
        .post(format!("{url}/graphql"))
        .json(&json!({"query": QUERY}))
        .send()
        .await
        .unwrap();
    let timing = response.headers()["server-timing"]
        .to_str()
        .unwrap()
        .to_owned();
    let body: Value = response.json().await.unwrap();
    assert_eq!(body, json!({"data":{"notes":[{"id":"fixture"}]}}));
    for stage in [
        "build_ndc_request",
        "send_request",
        "read_response_body",
        "deserialize_response",
    ] {
        assert!(timing.contains(&format!("{stage};dur=")), "{timing}");
    }
}

async fn http1_engine() -> String {
    let connector = serve(Router::new().route(
        "/query",
        post(|version: Version, _body: bytes::Bytes| async move {
            assert_eq!(version, Version::HTTP_11);
            ROW_SET
        }),
    ))
    .await;
    serve(engine::get_base_routes(
        engine_for(&connector),
        REQUEST_BODY_LIMIT,
    ))
    .await
}

#[tokio::test]
async fn http1_returns_canned_rows_and_reports_the_transport_stages() {
    timeout(TEST_TIMEOUT, async { query(&http1_engine().await).await })
        .await
        .expect("HTTP/1.1 query timed out");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn zero_database_workload_completes_at_c1_and_c8() {
    timeout(TEST_TIMEOUT, async {
        let engine = http1_engine().await;
        query(&engine).await;
        zero_database_reference(&engine).await;
    })
    .await
    .expect("zero-database workload timed out");
}

// The harness is a Linux dev dependency. No wall-clock threshold in CI.
#[cfg(target_os = "linux")]
async fn zero_database_reference(engine: &str) {
    use latency_harness::{load, report::RunReport, workload::Workload};
    // This stack lives in the test runtime. Standalone bench workloads
    // instead describe a stack that the harness can launch itself.
    let workload: Workload = serde_json::from_value(json!({
        "name": "connector-zero-db",
        "endpoint": "/graphql",
        "requests": [{"name": "notes", "query": QUERY}],
        "warmup": {"requests": 32},
        "measure": {"requests": 256},
        "profiles": [
            {"name": "one-core-c1", "concurrency": 1, "engine_cores": "one"},
            {"name": "one-core-c8", "concurrency": 8, "engine_cores": "one"}
        ]
    }))
    .unwrap();
    workload.check().unwrap();
    for profile in &workload.profiles {
        let recorded = load::run(engine, &workload, profile.concurrency, None, 0, None)
            .await
            .unwrap();
        let report = RunReport::new(&workload, recorded);
        assert_eq!(report.errors, 0, "{:?}", report.error_samples);
        let latency = report.latency_us.unwrap();
        latency_harness::say(&format!(
            "{} zero DB p50 {} µs p99 {} µs",
            profile.name, latency.p50, latency.p99
        ));
    }
}

#[tokio::test]
async fn prewarmed_http1_connection_survives_a_short_idle_and_expires_after_the_timeout() {
    check_pool(Version::HTTP_11).await;
}

#[tokio::test]
async fn prewarmed_http2_connection_survives_a_short_idle_and_expires_after_the_timeout() {
    check_pool(Version::HTTP_2).await;
}

// Only pause between requests. Auto-advancing while TCP is in progress
// could expire the pool before the next checkout.
async fn idle(duration: Duration) {
    tokio::time::pause();
    tokio::time::advance(duration).await;
    tokio::time::resume();
}

async fn prewarm(version: Version) -> (String, tokio::sync::mpsc::Receiver<(SocketAddr, Version)>) {
    let (observed, peers) = tokio::sync::mpsc::channel(3);
    let handler = move |ConnectInfo(peer): ConnectInfo<SocketAddr>,
                        wire: Version,
                        method: Method,
                        _body: bytes::Bytes| {
        let observed = observed.clone();
        async move {
            observed.try_send((peer, wire)).unwrap();
            if method == Method::GET {
                r#"{"version":"0.1.0","capabilities":{"query":{},"mutation":{}}}"#
            } else {
                ROW_SET
            }
        }
    };
    let connector = serve(
        Router::new()
            .route("/capabilities", get(handler.clone()))
            .route("/query", post(handler)),
    )
    .await;
    let mut state = engine_for(&connector);
    if version == Version::HTTP_2 {
        // Prior knowledge is safe only for this known h2c stub.
        state.http_context.client = reqwest::Client::builder()
            .pool_max_idle_per_host(engine_types::ConnectorLimits::DEFAULT.max_concurrency)
            .http2_prior_knowledge()
            .build()
            .unwrap();
    }
    // Only the experiment prewarms. Drain the body before the first query.
    state
        .http_context
        .client
        .get(format!("{connector}/capabilities"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let engine = serve(engine::get_base_routes(state, REQUEST_BODY_LIMIT)).await;
    (engine, peers)
}

async fn check_pool(version: Version) {
    // Each I/O phase gets its own deadline. A timeout spanning idle() would
    // also count the simulated time and expire before the next request.
    let (engine, mut peers) = timeout(TEST_TIMEOUT, prewarm(version))
        .await
        .expect("connector prewarm timed out");
    let (prewarmed, protocol) = peers.try_recv().unwrap();
    assert_eq!(protocol, version);
    idle(SHORT_IDLE).await;
    timeout(TEST_TIMEOUT, query(&engine))
        .await
        .expect("query after short idle timed out");
    assert_eq!(peers.try_recv().unwrap(), (prewarmed, version));
    idle(POOL_IDLE_TIMEOUT + Duration::from_secs(1)).await;
    timeout(TEST_TIMEOUT, query(&engine))
        .await
        .expect("query after pool expiry timed out");
    let (fresh, protocol) = peers.try_recv().unwrap();
    assert_eq!(protocol, version);
    assert_ne!(fresh, prewarmed);
}
