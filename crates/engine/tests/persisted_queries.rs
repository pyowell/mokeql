//! Persisted queries on `/graphql` (ADR 0019, ticket #90), through the engine's own router and
//! the custom connector, both served from this process.
//!
//! - A request sent by id gets the same response, byte for byte, as the same request sent as
//!   text, with the same `Server-Timing` stage names; full text is unchanged by the build.
//! - The protocol: an unknown id is `PersistedQueryNotFound` with status 200; text that does not
//!   hash to its id is a 400 and is not stored; version 2 is a 400; a body with neither `query`
//!   nor the extension is a 422; text that fails validation is not stored.
//! - A trace of a request sent by id carries the text, as the text request's does.
//! - A pre-parse plugin gets the full text of a request sent by id alone.
//!
//! The tracer provider is global to the process, so the tests share one and take turns.

mod in_process;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{Json, Router, routing::post};
use in_process::{Collector, noauth_config, serve, start_connector, start_engine_with};
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tier1_cache::persisted::Digest;

/// The reference shape of the budget: one model and one same-connector relationship.
const QUERY: &str = "query Movies { MovieMany { title rating Actors { name } } }";

/// With a variable, sent with two values.
const QUERY_WITH_VARIABLES: &str =
    "query MoviesLimit($n: Int) { MovieMany(limit: $n) { title Actors { name } } }";

/// Fails validation.
const INVALID: &str = "query Invalid { NoSuchField }";

const NOT_FOUND: &str = r#"{"errors":[{"message":"PersistedQueryNotFound","extensions":{"code":"PERSISTED_QUERY_NOT_FOUND"}}]}"#;

/// The answer to one request: status, `Server-Timing` metric names, body bytes.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    stages: Vec<String>,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("the body should be JSON")
    }
}

struct Engine {
    address: SocketAddr,
    client: reqwest::Client,
}

impl Engine {
    async fn start(objects: &[Value]) -> Self {
        let connector = start_connector().await;
        let address =
            start_engine_with(&format!("http://{connector}"), &noauth_config(), objects).await;
        Self {
            address,
            client: reqwest::Client::new(),
        }
    }

    async fn post(&self, body: &Value) -> Answer {
        let response = self
            .client
            .post(format!("http://{}/graphql", self.address))
            .json(body)
            .send()
            .await
            .expect("the request should be sent");
        let status = response.status();
        let stages = response
            .headers()
            .get("server-timing")
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(',')
                    .map(|metric| metric.split(';').next().unwrap_or("").trim().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let body = response.bytes().await.expect("a body").to_vec();
        Answer {
            status,
            stages,
            body,
        }
    }
}

/// A body: the text (if any), the variables (if any), the id (if any).
fn body(text: Option<&str>, variables: Option<&Value>, id: Option<&str>) -> Value {
    let mut body = serde_json::Map::new();
    if let Some(text) = text {
        body.insert("query".into(), text.into());
    }
    if let Some(variables) = variables {
        body.insert("variables".into(), variables.clone());
    }
    if let Some(id) = id {
        body.insert(
            "extensions".into(),
            json!({ "persistedQuery": { "version": 1, "sha256Hash": id } }),
        );
    }
    Value::Object(body)
}

fn id(text: &str) -> String {
    Digest::of(text).to_hex()
}

/// Ticket #90's "Done when": each request sent as text and by id gets the same bytes. Each text
/// is sent by id alone first (not found), then with its text (registers), then by id alone: a
/// hit, or for new variable values a miss of the id-form entry that takes the stored text.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_sent_by_id_gets_the_text_requests_bytes() {
    let _turn = TURN.lock().await;
    let engine = Engine::start(&[]).await;
    let cases = [
        (QUERY, None),
        (QUERY_WITH_VARIABLES, Some(json!({ "n": 1 }))),
        (QUERY_WITH_VARIABLES, Some(json!({ "n": 3 }))),
    ];
    let mut registered = std::collections::BTreeSet::new();
    for (text, variables) in &cases {
        let variables = variables.as_ref();
        let as_text = engine.post(&body(Some(text), variables, None)).await;
        assert_eq!(as_text.status, StatusCode::OK);
        assert!(
            as_text.json().get("errors").is_none(),
            "{:?}",
            as_text.json()
        );
        let again = engine.post(&body(Some(text), variables, None)).await;
        assert_eq!(again.body, as_text.body, "text, twice");

        if registered.insert(*text) {
            let unknown = engine.post(&body(None, variables, Some(&id(text)))).await;
            assert_eq!(unknown.status, StatusCode::OK);
            assert_eq!(String::from_utf8_lossy(&unknown.body), NOT_FOUND);
            let registering = engine
                .post(&body(Some(text), variables, Some(&id(text))))
                .await;
            assert_eq!(registering.status, StatusCode::OK);
            assert_eq!(registering.body, as_text.body, "{text}: id and text");
        }
        // By id alone: a hit, or a miss of the id-form entry for new values; then a hit.
        for sending in ["miss or hit", "hit"] {
            let by_id = engine.post(&body(None, variables, Some(&id(text)))).await;
            assert_eq!(by_id.status, StatusCode::OK, "{sending}");
            assert_eq!(
                by_id.body,
                as_text.body,
                "{text} {variables:?}, {sending}: {}",
                String::from_utf8_lossy(&by_id.body)
            );
            assert_eq!(
                by_id.stages, again.stages,
                "{sending}: Server-Timing stages"
            );
        }
    }
    // Upper-case hex names the same id.
    let upper = engine
        .post(&body(None, None, Some(&id(QUERY).to_uppercase())))
        .await;
    assert_eq!(
        upper.body,
        engine.post(&body(Some(QUERY), None, None)).await.body
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_protocols_answers() {
    let _turn = TURN.lock().await;
    let engine = Engine::start(&[]).await;

    // Text that does not hash to its id: 400, and nothing is stored.
    let wrong = engine
        .post(&body(
            Some(QUERY),
            None,
            Some(&id("query Other { MovieMany { title } }")),
        ))
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        wrong.json(),
        json!({"errors": [{"message": "provided sha does not match query"}]})
    );
    let other = engine
        .post(&body(
            None,
            None,
            Some(&id("query Other { MovieMany { title } }")),
        ))
        .await;
    assert_eq!(String::from_utf8_lossy(&other.body), NOT_FOUND);

    // Version 2: 400.
    let version_2 = engine
        .post(&json!({ "query": QUERY, "extensions": { "persistedQuery": { "version": 2, "sha256Hash": id(QUERY) } } }))
        .await;
    assert_eq!(version_2.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        version_2.json(),
        json!({"errors": [{"message": "Unsupported persisted query version"}]})
    );

    // Neither field: 422, naming `query`, as before.
    let neither = engine.post(&json!({ "variables": {} })).await;
    assert_eq!(neither.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        String::from_utf8_lossy(&neither.body).contains("missing field `query`"),
        "{}",
        String::from_utf8_lossy(&neither.body)
    );

    // A hash that is not hex: an unknown id.
    let not_hex = engine.post(&body(None, None, Some("not-hex"))).await;
    assert_eq!(not_hex.status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&not_hex.body), NOT_FOUND);

    // Text that fails validation: its GraphQL error as text, and not stored.
    let as_text = engine.post(&body(Some(INVALID), None, None)).await;
    let registering = engine
        .post(&body(Some(INVALID), None, Some(&id(INVALID))))
        .await;
    assert_eq!(registering.body, as_text.body);
    assert!(registering.json().get("errors").is_some());
    let by_id = engine.post(&body(None, None, Some(&id(INVALID)))).await;
    assert_eq!(String::from_utf8_lossy(&by_id.body), NOT_FOUND);

    // Other extension members are ignored, as before.
    let with_other = engine
        .post(&json!({ "query": QUERY, "extensions": { "clientLibrary": { "name": "x" } } }))
        .await;
    assert_eq!(
        with_other.body,
        engine.post(&body(Some(QUERY), None, None)).await.body
    );
}

/// A trace of a request sent by id alone carries its text in `request.graphql_query`, on the
/// `execute_query` span, as the text request's trace does.
#[tokio::test(flavor = "multi_thread")]
async fn a_trace_of_a_request_by_id_carries_its_text() {
    let _turn = TURN.lock().await;
    let spans = collector();
    let engine = Engine::start(&[]).await;
    engine
        .post(&body(Some(QUERY), None, Some(&id(QUERY))))
        .await;
    for sending in ["miss", "hit"] {
        if sending == "hit" {
            engine.post(&body(None, None, Some(&id(QUERY)))).await;
        }
        spans.clear();
        let by_id = engine.post(&body(None, None, Some(&id(QUERY)))).await;
        assert_eq!(by_id.status, StatusCode::OK);
        let deadline = Instant::now() + Duration::from_secs(10);
        let attributes = loop {
            let found = spans
                .spans()
                .into_iter()
                .find(|s| s.name == "execute_query");
            if let Some(span) = found {
                break span.attributes;
            }
            assert!(Instant::now() < deadline, "no execute_query span");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let value = |key: &str| {
            attributes
                .iter()
                .find(|kv| kv.key.as_str() == key)
                .map(|kv| kv.value.as_str().into_owned())
        };
        assert_eq!(value("request.graphql_query").as_deref(), Some(QUERY));
        assert_eq!(value("session.role").as_deref(), Some("admin"));
        let queries = attributes
            .iter()
            .filter(|kv| kv.key.as_str() == "request.graphql_query")
            .count();
        assert_eq!(queries, 1, "{sending}: the text once");
    }
}

/// ADR 0019, "Pre-parse plugins": a plugin configured to receive the query gets the full text
/// of a request sent by id alone, and the request then runs as that text.
#[tokio::test(flavor = "multi_thread")]
async fn a_pre_parse_plugin_gets_the_text_of_a_request_by_id() {
    let _turn = TURN.lock().await;
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let plugin = {
        let seen = Arc::clone(&seen);
        serve(Router::new().route(
            "/",
            post(move |Json(request): Json<Value>| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(request);
                    StatusCode::NO_CONTENT
                }
            }),
        ))
        .await
    };
    let hook = json!({
        "kind": "LifecyclePluginHook",
        "version": "v1",
        "definition": {
            "name": "pre-parse-sees-text",
            "url": { "value": format!("http://{plugin}/") },
            "pre": "parse",
            "config": { "request": { "headers": {}, "session": {}, "rawRequest": { "query": {}, "variables": {} } } }
        }
    });
    let engine = Engine::start(&[hook]).await;

    // Not held yet: answered before any plugin runs.
    let unknown = engine.post(&body(None, None, Some(&id(QUERY)))).await;
    assert_eq!(String::from_utf8_lossy(&unknown.body), NOT_FOUND);
    assert!(seen.lock().unwrap().is_empty(), "a plugin ran");

    let as_text = engine.post(&body(Some(QUERY), None, None)).await;
    let registering = engine
        .post(&body(Some(QUERY), None, Some(&id(QUERY))))
        .await;
    assert_eq!(registering.body, as_text.body);
    seen.lock().unwrap().clear();

    let by_id = engine.post(&body(None, None, Some(&id(QUERY)))).await;
    assert_eq!(by_id.status, StatusCode::OK);
    assert_eq!(by_id.body, as_text.body);
    let seen = seen.lock().unwrap();
    let [request] = seen.as_slice() else {
        panic!("one plugin call expected, got {seen:?}");
    };
    assert_eq!(request["rawRequest"]["query"], QUERY, "{request}");
}

/// Pre-response plugins decode the request as a `RawRequest` too: one sent by
/// id alone reaches them as its text, after the engine answered it by id.
#[tokio::test]
async fn a_pre_response_plugin_gets_the_text_of_a_request_by_id() {
    let _turn = TURN.lock().await;
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let plugin = {
        let seen = Arc::clone(&seen);
        serve(Router::new().route(
            "/",
            post(move |Json(request): Json<Value>| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(request);
                    StatusCode::NO_CONTENT
                }
            }),
        ))
        .await
    };
    let hook = json!({
        "kind": "LifecyclePluginHook",
        "version": "v1",
        "definition": {
            "name": "pre-response-sees-text",
            "url": { "value": format!("http://{plugin}/") },
            "pre": "response",
            "config": {
                "request": { "headers": {}, "session": {}, "rawRequest": { "query": {}, "variables": {} }, "rawResponse": {} },
                "mode": { "type": "synchronous" }
            }
        }
    });
    let engine = Engine::start(&[hook]).await;

    let as_text = engine.post(&body(Some(QUERY), None, None)).await;
    let registering = engine
        .post(&body(Some(QUERY), None, Some(&id(QUERY))))
        .await;
    assert_eq!(registering.body, as_text.body);
    seen.lock().unwrap().clear();

    let by_id = engine.post(&body(None, None, Some(&id(QUERY)))).await;
    assert_eq!(by_id.status, StatusCode::OK);
    assert_eq!(by_id.body, as_text.body);
    let seen = seen.lock().unwrap();
    let [request] = seen.as_slice() else {
        panic!("one plugin call expected, got {seen:?}");
    };
    assert_eq!(request["rawRequest"]["query"], QUERY, "{request}");
}

/// The tests take turns: they share the global tracer provider and its collector.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The collector of the process's tracer provider, which samples every span.
fn collector() -> Collector {
    static COLLECTOR: OnceLock<Collector> = OnceLock::new();
    COLLECTOR
        .get_or_init(|| {
            let collector = Collector::default();
            opentelemetry::global::set_tracer_provider(
                SdkTracerProvider::builder()
                    .with_sampler(Sampler::AlwaysOn)
                    .with_span_processor(collector.clone())
                    .build(),
            );
            collector
        })
        .clone()
}
