//! An embedder's test process. Only this child owns the node and the
//! counting allocator readings. The load generator lives in its parent.
use super::*;
use engine::owner::{Authority, Lifetime, Node, Principal, Signal};
use mimalloc::MiMalloc;
use std::{
    alloc::{GlobalAlloc, Layout},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::SystemTime,
};

struct Meter;
#[global_allocator]
static ALLOC: Meter = Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: delegate every layout and pointer unchanged, as in the H3 test.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller supplied a valid nonzero layout.
        let ptr = unsafe { MiMalloc.alloc(layout) };
        if !ptr.is_null() {
            let bytes = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
            PEAK.fetch_max(bytes, Relaxed);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: allocated above with this same layout.
        unsafe { MiMalloc.dealloc(ptr, layout) }
    }
}

struct Directory(Signal, String);
impl Authority for Directory {
    fn lookup(&self, principal: &Principal, marker: &[u8; 32]) -> Option<Lifetime> {
        let id = principal
            .subject()
            .strip_prefix("holder-")?
            .parse::<usize>()
            .ok()?;
        (principal.issuer() == "sizing"
            && *marker == authn_jwt::auth::token_digest(&holder_token(&self.1, id)))
        .then(|| Lifetime::token(self.0.clone()))
    }
}

pub(super) fn graph(config: &Value) -> Value {
    let mut g: Value = serde_json::from_str(include_str!(
        "../../crates/latency-harness/workloads/variables/metadata.json"
    ))
    .unwrap();
    let mut schema: Value = serde_json::from_str(include_str!(
        "../../crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v02_schema.json"
    ))
    .unwrap();
    let link = &mut schema["subgraphs"][0]["objects"][0];
    link["definition"]["url"]["singleUrl"]["value"] = json!(NDC);
    let objects = g["subgraphs"][0]["objects"].as_array_mut().unwrap();
    objects.push(link.take());
    for o in objects {
        if let Some("TypePermissions" | "ModelPermissions") = o["kind"].as_str() {
            let permissions = o["definition"]["permissions"].as_array_mut().unwrap();
            let mut holder = permissions[0].clone();
            holder["role"] = json!("holder");
            if holder.get("select").is_some() {
                holder["select"]["filter"] = Value::Null;
            }
            permissions.push(holder);
        }
    }
    let mut options = json!({"limits":{"maxRowLimit":1100}});
    if !config.is_null() {
        options["workingSets"] = config.clone();
    }
    g["supergraph"] = json!({"objects":[{"kind":"McpConfig","version":"v1","definition":options}]});
    g
}

pub(super) fn auth(key: &str) -> Value {
    let mut auth: Value = serde_json::from_str(include_str!(
        "../../crates/latency-harness/workloads/variables/auth_config.json"
    ))
    .unwrap();
    let jwt = &mut auth["definition"]["mode"]["jwt"];
    jwt["issuer"] = json!("sizing");
    jwt["key"]["fixed"]["key"]["value"] = json!(key);
    auth
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "child of the sizing exercise"]
async fn listen() {
    let key = std::env::var("E_KEY").unwrap();
    let mode = std::env::var("E_MODE").unwrap();
    let config: Value = serde_json::from_str(&std::env::var("E_CONFIG").unwrap()).unwrap();
    let mut g = graph(&config);
    let dir = std::env::current_dir().unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    let checkpoint = tempfile::NamedTempFile::new().unwrap();
    if mode == "file" || mode == "audit" {
        g["flags"]["json_session_variables"] = json!(true);
        fs::write("members", r#"{"holder-1":[{"id":"7"}]}"#).unwrap();
        let mut provider = json!({"kind":"EntitlementProvider","version":"v1","definition":{
            "name":"memberships","key":"principal.userId","source":{"file":{"path":"members"}},
            "mapping":[{"field":"id","collect":true,"type":"String","sessionVariable":"x-mokeql-projects"}]}});
        if mode == "audit" {
            provider["definition"]["accessAudit"] =
                json!({"journal":log.path(),"checkpoint":checkpoint.path()});
        }
        g["supergraph"]["objects"]
            .as_array_mut()
            .unwrap()
            .push(provider);
    }
    let state = engine::EngineState::from_metadata_at(
        &g.to_string(),
        dir.as_path(),
        &auth(&key).to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        MIB,
        true,
    )
    .unwrap();
    let (revoke, signal) = Signal::new(SystemTime::now() + Duration::from_secs(7200));
    let mut node = Node::new(1, &[1], Arc::new(Directory(signal, key))).unwrap();
    if mode != "unsupported" {
        let caps = client()
            .get(format!("{NDC}/capabilities"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        node.pair_postgres("default:db".into(), NDC.parse().unwrap(), dir, caps);
    }
    let route = if config.is_null() {
        engine::get_mcp_route(state.clone(), &[], MIB)
    } else {
        node.publish(state.clone(), &[], MIB)
    };
    // This local control pipe never enters either measured request path.
    let reload = state.clone();
    let active = Arc::new(arc_swap::ArcSwap::from_pointee(route.clone()));
    let route = if mode == "publish" {
        let current = active.clone();
        axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |request: axum::extract::Request| {
                use tower::ServiceExt as _;
                let current = current.load().as_ref().clone();
                async move { current.oneshot(request).await.unwrap() }
            }),
        )
    } else {
        route
    };
    std::thread::spawn(move || {
        let mut revoke = Some(revoke);
        for line in std::io::stdin().lines() {
            match line.unwrap().as_str() {
                "revoke" => revoke.take().unwrap().close(),
                "publish" => active.store(Arc::new(node.publish(reload.clone(), &[], MIB))),
                "heap" => (),
                _ => panic!("unknown command"),
            }
            let live = LIVE.load(Relaxed);
            let peak = PEAK.swap(live, Relaxed);
            fs::write("sample.tmp", format!("{live} {peak}")).unwrap();
            fs::rename("sample.tmp", "sample").unwrap();
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:13000")
        .await
        .unwrap();
    engine::serve(
        listener,
        engine::get_base_routes(state, MIB)
            .merge(route)
            .layer(engine::admission_layer()),
        engine::node_connection_bound(engine::DEFAULT_MAX_CONNECTIONS),
        std::future::pending(),
    )
    .await
    .unwrap();
}

// Advance only the engine clock. Resume before real HTTP and socket I/O.
// A separate short real-time probe exercises the connector's own clock.
pub(super) async fn expiry(lab: &Lab, temp: bool) {
    let state = engine::EngineState::from_metadata(
        &graph(&limits(temp)).to_string(),
        &auth(&lab.key).to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        MIB,
    )
    .unwrap();
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(7200));
    let mut node = Node::new(1, &[1], Arc::new(Directory(signal, lab.key.clone()))).unwrap();
    let caps = client()
        .get(format!("{NDC}/capabilities"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    node.pair_postgres(
        "default:db".into(),
        NDC.parse().unwrap(),
        lab.dir.path().to_owned(),
        caps,
    );
    let app = node.publish(state, &[], MIB);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:13000")
        .await
        .unwrap();
    let (stop, wait) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async { wait.await.unwrap() })
            .await
            .unwrap();
    });
    let user = User::new(&lab.key, 1);
    let uri = user.save(names(129, 0), None).await;
    let cursor = user.page(&uri).await["nextUri"].clone();
    for seconds in [899, 899, 900] {
        // The HTTP reply precedes the connector's asynchronous commit
        // acknowledgment. Don't advance its five-second I/O timer mid-ACK.
        sleep(Duration::from_millis(100)).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
        if seconds == 899 {
            assert_eq!(
                user.page(&cursor).await["rows"].as_array().unwrap().len(),
                29
            );
        }
    }
    for value in [uri, cursor] {
        assert_eq!(user.read(&value).await.0["error"]["code"], -32602);
    }
    drop(user);
    stop.send(()).unwrap();
    server.await.unwrap();
    println!(
        "E temp={temp} +899/+899=renew +900=-32602 cleanup_ms<={}",
        lab.db.cleared()
    );
}
