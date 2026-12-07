//! The leak test of request coalescing: two requests whose connector requests differ never
//! share a flight, and a request that joins one is answered as if it had run alone
//! (`docs/adr/0018-request-coalescing-at-the-connector-client.md`, "The leak test").
//!
//! Everything runs in this process, offline: an auth webhook, the custom connector behind a
//! recording gate, and two engines on the same metadata, one with coalescing off (the
//! reference) and one with it on.
//!
//! - **The metadata** (`coalesce_leak/metadata.json` and the custom connector's link) reads
//!   session variables three ways: a predicate (the `user` role sees the actors of movie
//!   `x-mokeql-user-id`), an argument preset (`ActorsByMovie`'s `movie_id`), and the link's
//!   argument preset that forwards the client's `cookie` header (`MoviesByActorName`). The auth
//!   config maps `x-mokeql-tenant` to the `tenant` baggage entry. A second link, `custom_b`,
//!   serves the same connector under another URL, so that `actor.MovieB` is a remote join.
//! - **The gate** records every connector request (path, headers, body) and, while a pair is
//!   in flight, holds the first read until both requests have led or joined a flight.
//! - **Pairs.** 2,000 cases from a fixed seed. Each case picks two requests from the corpus
//!   with sessions that differ in at least one of: the role, the user id (its value or
//!   presence), the forwarded cookie, the baggage-mapped tenant. A quarter of the cases are
//!   identical but for their trace context; a sixth send the same query as two users of the
//!   `reader` role, whose filter ignores the user.
//! - **The property.** Each request is first sent alone with coalescing off; the gate records
//!   its wire requests and the engine its response. Then the pair is sent together with
//!   coalescing on. The connector must receive exactly the reference wire requests of both,
//!   with each call the two have in common at the same step received once: so joined implies
//!   the same wire request, and the same wire request implies joined. Each response must equal
//!   its reference.
//! - **The test can catch a leak.** The key is then weakened one part at a time
//!   ([`coalesce::ndc::weaken`]): the body, `baggage`, the URL together with
//!   `x-mokeql-connector-name` (each link has its own name, so in this engine a URL never
//!   differs alone), and the write epoch. Each weakened key must fail the property.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use coalesce::ndc::{KeyPart, NdcFlights, is_trace_identity, weaken};
use custom_connector::state::AppState;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use serde_json::{Value, json};

/// Cases of the property.
const CASES: usize = 2_000;
/// The seed the cases are drawn from.
const SEED: u64 = 84;
/// Cases run on this many independent stacks at once (each its own gate and engines, so no two
/// cases can join each other's flights).
const WORKERS: usize = 8;

// ---------------------------------------------------------------------------------------------
// The corpus

/// One GraphQL request of the corpus, by role: the `user` role's `ActorsByMovie` takes its
/// argument from the session, so it is sent without one.
struct Query {
    name: &'static str,
    text: fn(&str) -> &'static str,
}

const CORPUS: &[Query] = &[
    Query {
        name: "actors",
        text: |_| "query { ActorMany(order_by: {actor_id: Asc}) { actor_id name movie_id } }",
    },
    Query {
        name: "actors_with_movie",
        text: |_| "query { ActorMany(order_by: {actor_id: Asc}) { actor_id Movie { title } } }",
    },
    Query {
        name: "actors_with_remote_movie",
        text: |_| "query { ActorMany(order_by: {actor_id: Asc}) { actor_id MovieB { title } } }",
    },
    Query {
        name: "movies",
        text: |_| "query { MovieMany(order_by: {movie_id: Asc}) { movie_id title } }",
    },
    Query {
        name: "movies_b",
        text: |_| "query { MovieBMany(order_by: {movie_id: Asc}) { movie_id title } }",
    },
    Query {
        name: "movies_with_actors",
        text: |_| "query { MovieMany(order_by: {movie_id: Asc}) { title Actors { name } } }",
    },
    Query {
        name: "actors_by_movie",
        text: |role| {
            if role == "user" {
                "query { ActorsByMovieMany(order_by: {actor_id: Asc}) { actor_id name } }"
            } else {
                "query { ActorsByMovieMany(args: {movie_id: 1}, order_by: {actor_id: Asc}) { actor_id name } }"
            }
        },
    },
    Query {
        name: "movies_by_actor_name",
        text: |_| "query { MoviesByActorNameMany(args: {actor_name_filter: {first_name: \"Leonardo\", surname: \"DiCaprio\"}}) { movie_id title } }",
    },
    Query {
        name: "actor_by_id",
        text: |_| "query { ActorById(actor_id: 1) { actor_id name } }",
    },
];

const ROLES: [&str; 3] = ["admin", "user", "reader"];
const USERS: [Option<&str>; 3] = [Some("1"), Some("2"), None];
const TENANTS: [Option<&str>; 3] = [Some("t1"), Some("t2"), None];
const COOKIES: [Option<&str>; 3] = [Some("session=a"), Some("session=b"), None];

/// One client request: a corpus query under one session, with an optional trace context.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Request {
    query: usize,
    role: &'static str,
    user: Option<&'static str>,
    tenant: Option<&'static str>,
    cookie: Option<&'static str>,
    traceparent: Option<String>,
}

impl Request {
    /// The request without its trace context: what its reference is keyed on.
    fn session_key(&self) -> Self {
        Self {
            traceparent: None,
            ..self.clone()
        }
    }
}

fn random_request(rng: &mut StdRng) -> Request {
    Request {
        query: rng.random_range(0..CORPUS.len()),
        role: ROLES[rng.random_range(0..ROLES.len())],
        user: USERS[rng.random_range(0..USERS.len())],
        tenant: TENANTS[rng.random_range(0..TENANTS.len())],
        cookie: COOKIES[rng.random_range(0..COOKIES.len())],
        traceparent: None,
    }
}

fn traceparent(rng: &mut StdRng) -> String {
    format!(
        "00-{:032x}-{:016x}-01",
        rng.random_range(1..u128::MAX),
        rng.random_range(1..u64::MAX)
    )
}

/// The second request of a case: one session dimension (or more) changed, the query kept or
/// changed.
fn varied(rng: &mut StdRng, first: &Request) -> Request {
    let mut second = first.clone();
    if rng.random_range(0..2) == 0 {
        second.query = rng.random_range(0..CORPUS.len());
    }
    loop {
        match rng.random_range(0..4) {
            0 => second.role = ROLES[rng.random_range(0..ROLES.len())],
            1 => second.user = USERS[rng.random_range(0..USERS.len())],
            2 => second.tenant = TENANTS[rng.random_range(0..TENANTS.len())],
            _ => second.cookie = COOKIES[rng.random_range(0..COOKIES.len())],
        }
        let differs = second.role != first.role
            || second.user != first.user
            || second.tenant != first.tenant
            || second.cookie != first.cookie;
        if differs {
            return second;
        }
    }
}

/// The cases: a quarter identical but for the trace context, a sixth the same query as two
/// users of `reader`, the rest differing in their session.
fn cases() -> Vec<(Request, Request)> {
    let mut rng = StdRng::seed_from_u64(SEED);
    (0..CASES)
        .map(|_| {
            let first = random_request(&mut rng);
            let kind = rng.random_range(0..12);
            if kind < 3 {
                let mut a = first.clone();
                let mut b = first;
                a.traceparent = Some(traceparent(&mut rng));
                b.traceparent = Some(traceparent(&mut rng));
                (a, b)
            } else if kind < 5 {
                let mut a = first;
                a.role = "reader";
                let mut b = a.clone();
                a.user = Some("1");
                b.user = Some("2");
                (a, b)
            } else {
                let second = varied(&mut rng, &first);
                (first, second)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The gate

/// A connector request as the connector received it, trace identity removed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct WireRequest {
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

/// The custom connector behind a gate that records and can hold every `/query` request.
struct Gate {
    state: Mutex<AppState>,
    flights: Arc<NdcFlights>,
    hold_until: AtomicU64,
    captured: tokio::sync::Notify,
    calls: Mutex<Vec<WireRequest>>,
}

impl Gate {
    fn new() -> Arc<Self> {
        let mut state = custom_connector::state::init_app_state().expect("connector state");
        state.enable_relationship_support = true;
        Arc::new(Self {
            state: Mutex::new(state),
            flights: Arc::default(),
            hold_until: AtomicU64::new(0),
            captured: tokio::sync::Notify::new(),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn decisions(&self) -> u64 {
        let counts = self.flights.counts();
        counts.led + counts.joined
    }

    // Each stack runs one pair at a time. Holding its first response until
    // both lookups have happened guarantees overlap even on a busy runner.
    fn hold_pair(&self) {
        self.hold_until
            .store(self.decisions() + 2, Ordering::Release);
    }

    fn release(&self) {
        self.hold_until.store(0, Ordering::Release);
    }

    fn take_calls(&self) -> Vec<WireRequest> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

async fn gate_query(
    State(gate): State<Arc<Gate>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    gate.calls.lock().unwrap().push(WireRequest {
        path: uri.path().to_owned(),
        headers: headers
            .iter()
            .filter(|(name, _)| !is_trace_identity(name))
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect(),
        body: String::from_utf8_lossy(&body).into_owned(),
    });
    let request: ndc_models::QueryRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    // Answered from the data as it is when the request arrives, as a database reads it.
    let response = {
        let state = gate.state.lock().unwrap();
        custom_connector::query::execute_query_request(&state, &request)
            .map(axum::Json)
            .into_response()
    };
    gate.captured.notify_waiters();
    while gate.decisions() < gate.hold_until.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    response
}

/// `/mutation`: the custom connector does not keep its writes, so the gate applies
/// `update_actor_name_by_id` to its own state first, so that a later read sees it.
async fn gate_mutation(State(gate): State<Arc<Gate>>, body: Bytes) -> Response {
    let request: ndc_models::MutationRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let mut state = gate.state.lock().unwrap();
    for operation in &request.operations {
        let ndc_models::MutationOperation::Procedure {
            name, arguments, ..
        } = operation;
        if name.as_str() == "update_actor_name_by_id"
            && let (Some(id), Some(new_name)) = (
                arguments.get("id").and_then(Value::as_i64),
                arguments.get("name").and_then(Value::as_str),
            )
            && let Some(row) = i32::try_from(id)
                .ok()
                .and_then(|id| state.actors.get_mut(&id))
        {
            row.insert("name".into(), json!(new_name));
        }
    }
    custom_connector::mutation::execute_mutation_request(&state, &request)
        .map(axum::Json)
        .into_response()
}

// ---------------------------------------------------------------------------------------------
// The stack

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    address
}

/// The auth webhook: the session is whatever the `x-test-*` headers say.
async fn webhook(headers: HeaderMap) -> axum::Json<Value> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let mut session = serde_json::Map::new();
    session.insert(
        "x-mokeql-role".into(),
        json!(header("x-test-role").unwrap_or_else(|| "admin".into())),
    );
    if let Some(user) = header("x-test-user") {
        session.insert("x-mokeql-user-id".into(), json!(user));
    }
    if let Some(tenant) = header("x-test-tenant") {
        session.insert("x-mokeql-tenant".into(), json!(tenant));
    }
    axum::Json(Value::Object(session))
}

fn auth_config(webhook: SocketAddr) -> String {
    json!({
        "version": "v4",
        "definition": {
            "mode": {
                "webhook": {
                    "method": "GET",
                    "url": { "value": format!("http://{webhook}/validate") },
                    "customHeadersConfig": {
                        "headers": {
                            "forward": ["x-test-role", "x-test-user", "x-test-tenant"],
                            "additional": {}
                        }
                    }
                }
            },
            "sessionVariableToTraceAttributeMap": [
                { "sessionVariable": "x-mokeql-tenant", "traceAttribute": "tenant" }
            ]
        }
    })
    .to_string()
}

/// The leak test's metadata with the custom connector's link, pointed at the gate, and a
/// second link to the same connector under another URL.
fn metadata(gate: SocketAddr) -> String {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let read = |file: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(tests.join(file)).expect("read metadata"))
            .expect("metadata is JSON")
    };
    let mut common = read("execute/common_metadata/custom_connector_v02_schema.json");
    let own = read("coalesce_leak/metadata.json");
    let mut subgraphs = Vec::new();
    for subgraph in common["subgraphs"].as_array_mut().expect("subgraphs") {
        let mut second_links = Vec::new();
        for object in subgraph["objects"].as_array_mut().into_iter().flatten() {
            if object["kind"] == "DataConnectorLink" && object["definition"]["name"] == "custom" {
                object["definition"]["url"] =
                    json!({ "singleUrl": { "value": format!("http://{gate}/a") } });
                let mut second = object.clone();
                second["definition"]["name"] = json!("custom_b");
                second["definition"]["url"] =
                    json!({ "singleUrl": { "value": format!("http://{gate}/b") } });
                second_links.push(second);
            }
        }
        subgraph["objects"]
            .as_array_mut()
            .expect("objects")
            .extend(second_links);
        subgraphs.push(subgraph.clone());
    }
    subgraphs.extend(
        own["subgraphs"]
            .as_array()
            .expect("subgraphs")
            .iter()
            .cloned(),
    );
    json!({ "version": own["version"], "subgraphs": subgraphs }).to_string()
}

async fn start_engine(
    metadata: &str,
    auth_config: &str,
    flights: Option<Arc<NdcFlights>>,
) -> SocketAddr {
    let (resolved_metadata, auth_config) = engine::resolve_metadata(
        metadata,
        auth_config,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("resolve the metadata");
    let mut state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        resolved_metadata,
        "x-mokeql-auth-mode".to_owned(),
        30 * 1024 * 1024,
    )
    .expect("build the engine state");
    state.http_context.ndc_flights = flights;
    serve(engine::get_base_routes(state, 10 * 1024 * 1024)).await
}

/// One independent stack: a gate, the reference engine and the coalescing engine.
struct Stack {
    gate: Arc<Gate>,
    reference: SocketAddr,
    coalescing: SocketAddr,
    client: reqwest::Client,
    references: Mutex<HashMap<Request, Reference>>,
}

impl Stack {
    async fn start(webhook: SocketAddr) -> Self {
        let gate = Gate::new();
        let app = Router::new()
            .route("/a/query", post(gate_query))
            .route("/b/query", post(gate_query))
            .route("/a/mutation", post(gate_mutation))
            .route("/b/mutation", post(gate_mutation))
            .with_state(gate.clone());
        let gate_address = serve(app).await;
        let metadata = metadata(gate_address);
        let auth_config = auth_config(webhook);
        Self {
            reference: start_engine(&metadata, &auth_config, None).await,
            coalescing: start_engine(&metadata, &auth_config, Some(gate.flights.clone())).await,
            gate,
            client: reqwest::Client::new(),
            references: Mutex::new(HashMap::new()),
        }
    }

    async fn send(&self, engine: SocketAddr, request: &Request, text: &str) -> Value {
        let mut builder = self
            .client
            .post(format!("http://{engine}/graphql"))
            .header("x-test-role", request.role)
            .json(&json!({ "query": text }));
        if let Some(user) = request.user {
            builder = builder.header("x-test-user", user);
        }
        if let Some(tenant) = request.tenant {
            builder = builder.header("x-test-tenant", tenant);
        }
        if let Some(cookie) = request.cookie {
            builder = builder.header("cookie", cookie);
        }
        if let Some(traceparent) = &request.traceparent {
            builder = builder.header("traceparent", traceparent);
        }
        let response = builder.send().await.expect("the engine should answer");
        response.json().await.expect("a JSON response")
    }

    /// The request sent alone with coalescing off: its wire requests and its response.
    async fn reference(&self, request: &Request) -> Reference {
        let key = request.session_key();
        if let Some(reference) = self.references.lock().unwrap().get(&key) {
            return reference.clone();
        }
        self.gate.take_calls();
        let text = (CORPUS[request.query].text)(request.role);
        let response = self.send(self.reference, request, text).await;
        let reference = Reference {
            calls: self.gate.take_calls(),
            response,
        };
        self.references
            .lock()
            .unwrap()
            .insert(key, reference.clone());
        reference
    }

    /// The pair sent together with coalescing on: the wire requests and both responses.
    async fn pair(&self, a: &Request, b: &Request) -> (Vec<WireRequest>, Value, Value) {
        self.gate.hold_pair();
        self.gate.take_calls();
        let text_a = (CORPUS[a.query].text)(a.role);
        let text_b = (CORPUS[b.query].text)(b.role);
        // Some sessions fail authorization before they reach the connector.
        // As soon as either request finishes there is no more overlap to arrange.
        let send = async |request, text| {
            let response = self.send(self.coalescing, request, text).await;
            self.gate.release();
            response
        };
        let (response_a, response_b) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(send(a, text_a), send(b, text_b))
        })
        .await
        .expect("both requests should finish");
        (self.gate.take_calls(), response_a, response_b)
    }
}

/// `call` with its remote-join variable sets sorted: two calls equal this way ask the same.
fn normalized(call: &WireRequest) -> WireRequest {
    let mut body: Value = serde_json::from_str(&call.body).unwrap_or(Value::Null);
    if let Some(variables) = body.get_mut("variables").and_then(Value::as_array_mut) {
        variables.sort_by_key(Value::to_string);
    }
    WireRequest {
        path: call.path.clone(),
        headers: call
            .headers
            .iter()
            .filter(|(name, _)| name != "content-length")
            .cloned()
            .collect(),
        body: body.to_string(),
    }
}

fn has_variables(call: &WireRequest) -> bool {
    serde_json::from_str::<Value>(&call.body)
        .ok()
        .and_then(|body| body.get("variables").map(Value::is_array))
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
struct Reference {
    calls: Vec<WireRequest>,
    response: Value,
}

// ---------------------------------------------------------------------------------------------
// The property

#[derive(Debug, Default)]
struct Tally {
    cases: AtomicU64,
    joined_cases: AtomicU64,
    calls_saved: AtomicU64,
}

/// Checks one case; `Err` describes the violation.
async fn check(stack: &Stack, a: &Request, b: &Request, tally: &Tally) -> Result<(), String> {
    let reference_a = stack.reference(a).await;
    let reference_b = stack.reference(b).await;
    let (observed, response_a, response_b) = stack.pair(a, b).await;

    // Step by step: a call the two have in common is received once, and a call only one of
    // them makes is received. Remote-join variables are listed in no fixed order, so two calls
    // equal but for that order may be received once (the same bytes) or twice (not); a call
    // without variables is always the same bytes, so it must be received once.
    let mut expected: BTreeMap<WireRequest, (usize, usize)> = BTreeMap::new();
    let mut add = |call: &WireRequest, min: usize, max: usize| {
        let bounds = expected.entry(normalized(call)).or_default();
        bounds.0 += min;
        bounds.1 += max;
    };
    let mut shared = 0;
    let steps = reference_a.calls.len().max(reference_b.calls.len());
    for step in 0..steps {
        match (reference_a.calls.get(step), reference_b.calls.get(step)) {
            (Some(call_a), Some(call_b)) if normalized(call_a) == normalized(call_b) => {
                if has_variables(call_a) {
                    add(call_a, 1, 2);
                } else {
                    add(call_a, 1, 1);
                    shared += 1;
                }
            }
            (call_a, call_b) => {
                for call in [call_a, call_b].into_iter().flatten() {
                    add(call, 1, 1);
                }
            }
        }
    }
    let mut received: BTreeMap<WireRequest, usize> = BTreeMap::new();
    for call in &observed {
        *received.entry(normalized(call)).or_default() += 1;
    }
    let describe = || {
        format!(
            "case {a:?} / {b:?}\n  reference a: {:#?}\n  reference b: {:#?}\n  observed: {observed:#?}",
            reference_a.calls, reference_b.calls
        )
    };
    for (call, &(min, max)) in &expected {
        let count = received.get(call).copied().unwrap_or(0);
        if count < min {
            return Err(format!(
                "joined requests whose connector requests differ: {}",
                describe()
            ));
        }
        if count > max {
            return Err(format!(
                "identical connector requests in flight together did not join: {}",
                describe()
            ));
        }
    }
    if let Some(call) = received.keys().find(|call| !expected.contains_key(*call)) {
        return Err(format!(
            "the connector received a request neither reference made: {call:?}\n{}",
            describe()
        ));
    }
    if response_a != reference_a.response || response_b != reference_b.response {
        return Err(format!(
            "a response differs from its reference: {}\n  got a: {response_a}\n  got b: {response_b}\n  expected a: {}\n  expected b: {}",
            describe(),
            reference_a.response,
            reference_b.response
        ));
    }
    tally.cases.fetch_add(1, Ordering::Relaxed);
    if shared > 0 {
        tally.joined_cases.fetch_add(1, Ordering::Relaxed);
        tally.calls_saved.fetch_add(shared, Ordering::Relaxed);
    }
    Ok(())
}

/// The write epoch: a read that starts after a write has finished does not join a read that
/// started before it, so it sees the write.
async fn check_epoch(stack: &Stack, round: u32, expect_stale: bool) {
    let request = Request {
        query: 0,
        role: "admin",
        user: None,
        tenant: None,
        cookie: None,
        traceparent: None,
    };
    let text = (CORPUS[0].text)("admin");
    let new_name = format!("Renamed {round}");
    stack.gate.hold_pair();
    let captured = stack.gate.captured.notified();
    let before = stack.send(stack.coalescing, &request, text);
    let write_then_read = async {
        // The first read has captured the old rows and cannot return yet.
        captured.await;
        let mutation = format!(
            "mutation {{ UpdateActorName(actor_id: 1, name: \"{new_name}\") {{ actor_id name }} }}"
        );
        let written = stack.send(stack.coalescing, &request, &mutation).await;
        let after = stack.send(stack.coalescing, &request, text).await;
        (written, after)
    };
    let (before, (written, after)) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(before, write_then_read)
    })
    .await
    .expect("read, mutation and later read should finish");
    stack.gate.release();
    assert_eq!(
        written,
        json!({"data": {"UpdateActorName": {"actor_id": 1, "name": new_name}}})
    );
    let actor_name = |response: &Value| {
        assert!(response.get("errors").is_none(), "{response}");
        let names: Vec<_> = response["data"]["ActorMany"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|actor| actor["actor_id"] == 1)
            .map(|actor| actor["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names.len(), 1, "{response}");
        names.into_iter().next().unwrap()
    };
    assert_ne!(actor_name(&before), new_name);
    if expect_stale {
        assert_eq!(
            after, before,
            "without the epoch the later read must join the stale flight"
        );
    } else {
        assert_eq!(
            actor_name(&after),
            new_name,
            "the later read must see the write"
        );
    }
}

/// Runs every case over the stacks; stops at the first violation.
async fn run_property(
    stacks: &[Arc<Stack>],
    cases: &Arc<Vec<(Request, Request)>>,
) -> Result<Tally, String> {
    let tally = Arc::new(Tally::default());
    let failed = Arc::new(AtomicBool::new(false));
    let failure = Arc::new(Mutex::new(None));
    let mut workers = Vec::new();
    for (worker, stack) in stacks.iter().enumerate() {
        let stack = stack.clone();
        let cases = cases.clone();
        let tally = tally.clone();
        let failed = failed.clone();
        let failure = failure.clone();
        workers.push(tokio::spawn(async move {
            for (a, b) in cases.iter().skip(worker).step_by(WORKERS) {
                if failed.load(Ordering::Relaxed) {
                    return;
                }
                if let Err(error) = check(&stack, a, b, &tally).await {
                    failed.store(true, Ordering::Relaxed);
                    failure.lock().unwrap().get_or_insert(error);
                    return;
                }
            }
        }));
    }
    for worker in workers {
        worker.await.expect("a worker panicked");
    }
    if let Some(error) = failure.lock().unwrap().take() {
        return Err(error);
    }
    Ok(Arc::try_unwrap(tally).expect("the workers are done"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn requests_whose_connector_requests_differ_never_share_a_flight() {
    // Trace headers and baggage reach the connector as they do from the engine binary
    // (`engine/bin/engine/main.rs` passes `PropagateBaggage::Disable`), so a trace header the
    // key does not leave out shows up as pairs that should join and do not.
    opentelemetry::global::set_text_map_propagator(tracing_util::text_map_propagator(
        tracing_util::PropagateBaggage::Disable,
    ));
    let webhook = serve(Router::new().route("/validate", get(webhook))).await;
    let mut stacks = Vec::new();
    for _ in 0..WORKERS {
        stacks.push(Arc::new(Stack::start(webhook).await));
    }
    let cases = Arc::new(cases());

    // The corpus reaches the connector the ways the test relies on.
    let probe = |query: &str, role: &'static str, user, tenant, cookie| Request {
        query: CORPUS
            .iter()
            .position(|q| q.name == query)
            .expect("a corpus query"),
        role,
        user,
        tenant,
        cookie,
        traceparent: None,
    };
    // The write test changes the data, so it has a stack of its own.
    let epoch_stack = Stack::start(webhook).await;
    let stack = &stacks[0];
    let preset = stack
        .reference(&probe("actors_by_movie", "user", Some("1"), None, None))
        .await;
    assert!(
        preset.calls.len() == 1 && preset.response.get("errors").is_none(),
        "the argument preset should reach the connector: {preset:?}"
    );
    let remote = stack
        .reference(&probe(
            "actors_with_remote_movie",
            "admin",
            None,
            None,
            None,
        ))
        .await;
    assert_eq!(
        remote.calls.len(),
        2,
        "a remote join should make two calls: {remote:?}"
    );
    let tenant_1 = stack
        .reference(&probe("movies", "admin", None, Some("t1"), None))
        .await;
    assert!(
        tenant_1.calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "baggage" && value.contains("tenant=t1")),
        "the tenant should reach the connector as baggage: {tenant_1:?}"
    );
    let cookie = stack
        .reference(&probe(
            "movies_by_actor_name",
            "admin",
            None,
            None,
            Some("session=a"),
        ))
        .await;
    assert!(
        cookie.calls[0].body.contains("session=a"),
        "the forwarded cookie should be in the body: {cookie:?}"
    );

    // One joined query saves exactly one connector call. The node reports both
    // roles alongside its admission counters, without any request labels.
    let request = probe("movies", "admin", None, None, None);
    let (calls, first, second) = stack.pair(&request, &request).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(first, second);
    let metrics = stack
        .client
        .get(format!("http://{}/metrics", stack.coalescing))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("\nmokeql_ndc_flights_led_total 1\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("\nmokeql_ndc_flights_joined_total 1\n"),
        "{metrics}"
    );

    // The property, with the full key.
    let tally = run_property(&stacks, &cases)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(tally.cases.load(Ordering::Relaxed), CASES as u64);
    let joined = tally.joined_cases.load(Ordering::Relaxed);
    assert!(joined > 0, "no case joined: the pairs did not overlap");
    for round in 0..3 {
        check_epoch(&epoch_stack, round, false).await;
    }
    #[allow(clippy::print_stderr)]
    {
        eprintln!(
            "coalesce_leak: {CASES} cases passed, {joined} of them joined, {} connector calls saved",
            tally.calls_saved.load(Ordering::Relaxed)
        );
    }

    // Each weakened key fails the property: the corpus has pairs that differ only in that part.
    for parts in [
        vec![KeyPart::Body],
        vec![KeyPart::Header("baggage")],
        vec![KeyPart::Url, KeyPart::Header("x-mokeql-connector-name")],
    ] {
        weaken(&parts);
        let outcome = run_property(&stacks, &cases).await;
        weaken(&[]);
        let Err(error) = outcome else {
            panic!("a key without {parts:?} passed the property: the corpus cannot catch it");
        };
        // Caught as a leak: a wrong join, not a timing failure.
        assert!(
            error.starts_with("joined requests whose connector requests differ")
                || error.starts_with("a response differs"),
            "a key without {parts:?} failed for another reason: {error}"
        );
        #[allow(clippy::print_stderr)]
        {
            eprintln!(
                "coalesce_leak: a key without {parts:?} fails: {}",
                error.lines().next().unwrap_or_default()
            );
        }
    }
    weaken(&[KeyPart::Epoch]);
    for round in 3..6 {
        check_epoch(&epoch_stack, round, true).await;
    }
    weaken(&[]);
}

#[test]
fn the_cases_cover_every_kind() {
    let cases = cases();
    assert_eq!(cases.len(), CASES);
    let trace_only = cases
        .iter()
        .filter(|(a, b)| a.traceparent.is_some() && a.session_key() == b.session_key())
        .count();
    let two_readers = cases
        .iter()
        .filter(|(a, b)| {
            a.role == "reader" && b.role == "reader" && a.user != b.user && a.query == b.query
        })
        .count();
    assert!(trace_only > CASES / 5, "{trace_only}");
    assert!(two_readers > CASES / 8, "{two_readers}");
    let distinct: BTreeSet<usize> = cases.iter().flat_map(|(a, b)| [a.query, b.query]).collect();
    assert_eq!(distinct.len(), CORPUS.len());
}
