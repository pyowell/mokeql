//! The gate's uncovered MCP model read, from the tools/call envelope to
//! serialized result bytes. The connector returns a fixed empty row set on
//! loopback. One current-thread runtime drives both ends. Warm the connection
//! and decoded-call cache before counting. Each measured call must reach NDC.

use axum::{Router, routing::post};
use bytes::Bytes;
use engine::EngineState;
use hasura_authn_core::{Identity, Role, Session};
use http::HeaderMap;
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use serde_json::{Value, json};
use std::hint::black_box;
use tokio::runtime::Runtime;

#[allow(dead_code)]
mod common;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

struct Input {
    engine: EngineState,
    session: Session,
    headers: HeaderMap,
    runtime: Runtime,
}

impl Input {
    fn call(&self) -> Bytes {
        self.runtime.block_on(async {
            let reply = mcp::handle(
                &self.engine.mcp_catalog,
                mcp::EngineContext {
                    metadata: &self.engine.resolved_metadata,
                    http_context: &self.engine.http_context,
                    expose_internal_errors: self.engine.expose_internal_errors,
                },
                &self.session,
                &self.headers,
                Bytes::from_static(common::BODY),
            )
            .await;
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
    let addr = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/query", post(|_body: Bytes| async { r#"[{"rows":[]}]"# }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    });
    let mut graph: Value = serde_json::from_str(include_str!("../../engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json")).unwrap();
    let mut connector: Value = serde_json::from_str(include_str!(
        "../../engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json"
    ))
    .unwrap();
    for object in connector["subgraphs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .flat_map(|g| g["objects"].as_array_mut().unwrap())
    {
        if object["kind"] == "DataConnectorLink" {
            object["definition"]["url"] = json!({"singleUrl":{"value":format!("http://{addr}")}});
        }
    }
    graph["subgraphs"]
        .as_array_mut()
        .unwrap()
        .append(connector["subgraphs"].as_array_mut().unwrap());
    let engine = EngineState::from_metadata(
        &graph.to_string(),
        include_str!("../../../static/auth/noauth_config_v3.json"),
        &Default::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        30 * 1024 * 1024,
    )
    .unwrap();
    let input = Box::leak(Box::new(Input {
        engine,
        runtime,
        headers: common::headers(),
        session: Identity::admin(Role::new(common::ROLE))
            .get_role_authorization(None)
            .unwrap()
            .build_session(Default::default()),
    }));
    let reply: Value = serde_json::from_slice(&input.call()).unwrap();
    assert_eq!(
        reply["result"]["structuredContent"]["rows"],
        json!([]),
        "{reply}"
    );
    input
}

#[library_benchmark]
#[bench::no_policy(setup())]
fn tools_call(input: &'static Input) -> Bytes {
    let reply = black_box(input).call();
    assert_eq!(
        input
            .engine
            .http_context
            .ndc_flights
            .as_ref()
            .unwrap()
            .counts()
            .led,
        2
    );
    reply
}

library_benchmark_group!(name = uncovered; benchmarks = tools_call);
main!(library_benchmark_groups = uncovered);
