//! Warm authenticated /graphql request through the full router, with an
//! unrelated policy. One current-thread runtime also drives loopback NDC.
use axum::{
    Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::Request,
    routing::post,
};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use serde_json::{Value, json};
use std::{
    hint::black_box,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tower::ServiceExt as _;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

struct Input {
    runtime: tokio::runtime::Runtime,
    app: Router,
    calls: Arc<AtomicUsize>,
}

impl Input {
    fn request(&self) -> Bytes {
        self.runtime.block_on(async {
            let request = Request::post("/graphql")
                .header("content-type", "application/json")
                .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))))
                .body(Body::from(r#"{"query":"{ notes { id } }"}"#))
                .unwrap();
            let reply = self.app.clone().oneshot(request).await.unwrap();
            assert!(!reply.headers().contains_key(mokeql_brand::CACHE_HEADER));
            axum::body::to_bytes(reply.into_body(), usize::MAX)
                .await
                .unwrap()
        })
    }
}

fn setup() -> &'static Input {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let addr = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/query",
            post(move |_: Bytes| {
                count.fetch_add(1, Ordering::Relaxed);
                async { r#"[{"rows":[]}]"# }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    });
    let mut graph: Value =
        serde_json::from_str(include_str!("../tests/mokeql_names/metadata.json")).unwrap();
    let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
    objects[0]["definition"]["url"]["singleUrl"]["value"] = json!(format!("http://{addr}"));
    objects.push(json!({"kind":"CachePolicy","version":"v1","definition":{
        "target":{"model":"Articles"},"ttl":"30s","mode":"always"
    }}));
    let auth = json!({"version":"v3","definition":{"mode":{"noAuth":{"role":"editor","sessionVariables":{}}}}});
    let state = engine::EngineState::from_metadata(
        &graph.to_string(),
        &auth.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
    )
    .unwrap();
    assert!(state.mcp_catalog.result_cache().is_some());
    let input = Box::leak(Box::new(Input {
        runtime,
        app: engine::get_base_routes(state, 1_000_000),
        calls,
    }));
    assert_eq!(input.request(), r#"{"data":{"notes":[]}}"#);
    input
}

#[library_benchmark]
#[bench::uncovered(setup())]
fn graphql(input: &'static Input) -> Bytes {
    let reply = black_box(input).request();
    assert_eq!(input.calls.load(Ordering::Relaxed), 2);
    reply
}

library_benchmark_group!(name = reads; benchmarks = graphql);
main!(library_benchmark_groups = reads);
