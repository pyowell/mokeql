//! What the in-process engine tests share (`stage_spans.rs`, `server_timing.rs`,
//! `persisted_queries.rs`, `mcp_call_spans.rs`): the custom
//! connector and the engine's own routes served over TCP from the test process, on the
//! metadata of the engine test that joins the custom connector, and a span processor that
//! keeps every span that ends.
//!
//! Each test binary uses part of it.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{Json, Router, extract::State, routing::post};
use custom_connector::state::AppState;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SpanData, SpanProcessor};
use serde_json::{Value, json};

/// Collects every span that ends.
#[derive(Debug, Clone, Default)]
pub struct Collector(Arc<Mutex<Vec<SpanData>>>);

impl Collector {
    pub fn spans(&self) -> Vec<SpanData> {
        self.0.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

impl SpanProcessor for Collector {
    fn on_start(&self, _span: &mut opentelemetry_sdk::trace::Span, _cx: &opentelemetry::Context) {}

    fn on_end(&self, span: SpanData) {
        self.0.lock().unwrap().push(span);
    }

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
        Ok(())
    }
}

/// Serves the custom connector's `/query` from this process, with relationships on.
pub async fn start_connector() -> SocketAddr {
    let mut state = custom_connector::state::init_app_state().expect("connector state");
    state.enable_relationship_support = true;
    let app = Router::new()
        .route("/query", post(query))
        .with_state(Arc::new(state));
    serve(app).await
}

async fn query(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ndc_models::QueryRequest>,
) -> custom_connector::query::Result<Json<ndc_models::QueryResponse>> {
    custom_connector::query::execute_query_request(&state, &request).map(Json)
}

/// The auth config with no authentication: role admin.
pub fn noauth_config() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/auth/noauth_config_v3.json"),
    )
    .expect("read the auth config")
}

/// Serves the engine's routes, `/graphql`, JSON:API and `/mcp`, on the metadata of the engine test
/// that joins the custom connector (its local Movie to Actors relationship), with the custom
/// connector's link pointed at `connector_url`, under `auth_config`.
pub async fn start_engine(connector_url: &str, auth_config: &str) -> SocketAddr {
    start_engine_with(connector_url, auth_config, &[]).await
}

/// [`start_engine`], with `objects` (such as a plugin hook) added to the first subgraph.
pub async fn start_engine_with(
    connector_url: &str,
    auth_config: &str,
    objects: &[Value],
) -> SocketAddr {
    let metadata = compose_metadata(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"),
        &[
            "execute/remote_relationships/remote_in_local/local_array_remote_object/custom_ndc_and_pg_ndc/metadata.json",
            "execute/common_metadata/postgres_connector_ndc_v01_schema.json",
            "execute/common_metadata/custom_connector_v02_schema.json",
        ],
        connector_url,
        objects,
    );
    let (resolved_metadata, auth_config) = engine::resolve_metadata(
        &metadata,
        auth_config,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("resolve the metadata");
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        resolved_metadata,
        "x-mokeql-auth-mode".to_owned(),
        30 * 1024 * 1024,
    )
    .expect("build the engine state");
    let app = engine::get_base_routes(state.clone(), 10 * 1024 * 1024)
        .merge(engine::get_jsonapi_route(state.clone()))
        .merge(engine::get_mcp_route(state, &[], 10 * 1024 * 1024));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the engine");
    let address = listener.local_addr().expect("engine address");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    address
}

/// Serves `app` on a free local port.
pub async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

/// The subgraphs of every file, in order, under one version, as the engine's tests compose
/// them, with the `custom` data connector's URL replaced and `objects` added to the first.
pub fn compose_metadata(
    dir: &Path,
    files: &[&str],
    connector_url: &str,
    objects: &[Value],
) -> String {
    let mut version = None;
    let mut subgraphs = Vec::new();
    for file in files {
        let path: PathBuf = dir.join(file);
        let text = std::fs::read_to_string(&path).expect("read a metadata file");
        let mut document: Value = serde_json::from_str(&text).expect("metadata is JSON");
        if version.is_none() {
            version = Some(document["version"].clone());
        }
        if let Some(subgraphs_of_file) = document["subgraphs"].as_array_mut() {
            subgraphs.append(subgraphs_of_file);
        }
    }
    if let Some(first) = subgraphs.first_mut()
        && let Some(list) = first["objects"].as_array_mut()
    {
        list.extend(objects.iter().cloned());
    }
    for subgraph in &mut subgraphs {
        for object in subgraph["objects"].as_array_mut().into_iter().flatten() {
            if object["kind"] == "DataConnectorLink" && object["definition"]["name"] == "custom" {
                object["definition"]["url"] = json!({ "singleUrl": { "value": connector_url } });
            }
        }
    }
    json!({ "version": version, "subgraphs": subgraphs }).to_string()
}
