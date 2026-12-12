//! The shared HTTP pool and the NDC send limit have different keys (ADR 0020 §6).
mod in_process;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, body::Body, extract::ConnectInfo};
use execute::ndc::client::{Configuration, Error, query_relational_post, query_relational_stream};
use futures_util::{StreamExt, future::join_all, stream};
use tokio::sync::{Barrier, mpsc, oneshot};

const P: usize = 64;

fn shared_client() -> reqwest::Client {
    let (metadata, auth) = engine::resolve_metadata(
        include_str!("mokeql_names/metadata.json"),
        &in_process::noauth_config(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_string(),
        1024,
    )
    .unwrap()
    .http_context
    .client
}

#[tokio::test]
async fn two_paths_share_one_idle_cap_and_reuse_the_retained_connections() {
    // Force P+1 simultaneous HTTP/1 connections twice. The peer ports tell
    // us which sockets survived idle in the shared pool between waves.
    let barrier = Arc::new(Barrier::new(P + 1));
    let app = Router::new().fallback(move |ConnectInfo(peer): ConnectInfo<SocketAddr>| {
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            peer.port().to_string()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = shared_client();
    let wave = || async {
        let ports = join_all((0..=P).map(|i| {
            let request = client.get(format!("http://{address}/{}", i % 2));
            async move { request.send().await.unwrap().text().await.unwrap() }
        }))
        .await;
        let peers = ports.into_iter().collect::<BTreeSet<_>>();
        assert_eq!(peers.len(), P + 1);
        peers
    };
    let first = tokio::time::timeout(Duration::from_secs(15), wave())
        .await
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(15), wave())
        .await
        .unwrap();
    assert_eq!(first.intersection(&second).count(), P);
}

fn relational_query() -> ndc_models::RelationalQuery {
    serde_json::from_value(serde_json::json!({
        "root_relation": {"type":"from", "collection":"movies", "columns":[]}
    }))
    .unwrap()
}

fn config<'a>(url: &'a reqwest::Url, client: &reqwest::Client) -> Configuration<'a> {
    Configuration {
        base_path: url,
        client: client.clone(),
        headers: std::borrow::Cow::default(),
        response_size_limit: None,
        flights: None,
    }
}

async fn connector() -> (
    reqwest::Url,
    mpsc::UnboundedReceiver<oneshot::Sender<&'static str>>,
) {
    let (tx, arrivals) = mpsc::unbounded_channel();
    let app = Router::new().fallback(move || {
        let tx = tx.clone();
        async move {
            Body::from_stream(stream::once(async move {
                let (release, wait) = oneshot::channel::<&'static str>();
                tx.send(release).unwrap();
                Ok::<_, std::convert::Infallible>(wait.await.unwrap_or_default())
            }))
        }
    });
    let url = format!("http://{}", in_process::serve(app).await)
        .parse()
        .unwrap();
    (url, arrivals)
}

#[tokio::test]
async fn stream_drop_and_eof_wake_the_next_send_even_after_a_waiter_cancels() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (url, mut arrivals) = connector().await;
        let client = shared_client();
        let query = relational_query();
        let open = || query_relational_stream(config(&url, &client), &query);
        let mut streams = Vec::new();
        let mut held = Vec::new();
        for _ in 0..P {
            streams.push(open().await.unwrap());
            held.push(arrivals.recv().await.unwrap());
        }

        // Poll to the wait point on this thread. A release must wake the next
        // waiter synchronously, before the network can make any progress.
        tokio::task::yield_now().await;
        let mut cancelled = tokio_test::task::spawn(open());
        assert!(cancelled.poll().is_pending());
        let mut next = tokio_test::task::spawn(open());
        assert!(next.poll().is_pending());
        drop(cancelled);
        assert!(!next.is_woken());
        drop(streams.pop().unwrap());
        assert!(next.is_woken(), "dropping a body frees its slot");
        let mut last = next.await.unwrap();
        let release = arrivals.recv().await.unwrap();
        let mut waiting = tokio_test::task::spawn(open());
        assert!(waiting.poll().is_pending());
        release.send("[]\n").unwrap();
        assert!(last.next().await.unwrap().unwrap().is_empty());
        assert!(last.next().await.is_none());
        assert!(waiting.is_woken(), "EOF frees its slot before stream drop");
        drop(waiting.await.unwrap());
        drop(last);
        drop(streams);
    })
    .await
    .expect("stream permits are returned");
}

async fn movies(engine: SocketAddr, mcp: bool) {
    use serde_json::{Value, json};
    let client = reqwest::Client::new();
    let request = if mcp {
        client
            .post(format!("http://{engine}/mcp"))
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", "query_movies")
            .json(&json!({
                "jsonrpc":"2.0", "id":1, "method":"tools/call",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                        "io.modelcontextprotocol/clientCapabilities": {}
                    },
                    "name":"query_movies", "arguments":{"fields":["rating"]}
                }
            }))
    } else {
        client
            .post(format!("http://{engine}/graphql"))
            .json(&json!({"query":"{ MovieMany { title } }"}))
    };
    let response: Value = request.send().await.unwrap().json().await.unwrap();
    let rows = if mcp {
        &response["result"]["structuredContent"]["rows"]
    } else {
        &response["data"]["MovieMany"]
    };
    assert_eq!(rows, &json!([]), "{response}");
}

#[tokio::test]
async fn graphql_mcp_and_non_coalesced_relational_calls_share_the_limit() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (url, mut arrivals) = connector().await;
        let engine = in_process::start_engine(url.as_str(), &in_process::noauth_config()).await;
        let client = shared_client();
        let query = relational_query();
        let open = || query_relational_stream(config(&url, &client), &query);
        let mut streams = Vec::new();
        let mut held = Vec::new();
        for _ in 0..P - 2 {
            streams.push(open().await.unwrap());
            held.push(arrivals.recv().await.unwrap());
        }
        let graphql = tokio::spawn(movies(engine, false));
        let first = arrivals.recv().await.unwrap();
        let mcp = tokio::spawn(movies(engine, true));
        let second = arrivals.recv().await.unwrap();

        let mut small = config(&url, &client);
        small.response_size_limit = Some(1);
        let mut extra = tokio_test::task::spawn(query_relational_post(small, &query));
        tokio::task::yield_now().await;
        let start = std::time::Instant::now();
        assert!(extra.poll().is_pending());
        // Exercise an unrelated request while all P connector bodies are held.
        reqwest::get(format!("http://{engine}/health"))
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(!extra.is_woken());
        assert!(arrivals.is_empty());
        first.send(r#"[{"rows":[]}]"#).unwrap();
        graphql.await.unwrap();
        assert!(extra.is_woken());
        let mut extra = Box::pin(extra);
        tokio::select! {
            _ = &mut extra => panic!("relational call completed without a body"),
            arrival = arrivals.recv() => arrival.unwrap().send(r#"{"rows":[]}"#).unwrap(),
        }
        #[allow(clippy::print_stderr)]
        {
            eprintln!(
                "mixed peak = {}, queued to arrival = {:?}",
                held.len() + 2,
                start.elapsed()
            );
        }
        assert!(matches!(extra.await, Err(Error::ResponseTooLarge(_))));
        second.send(r#"[{"rows":[]}]"#).unwrap();
        mcp.await.unwrap();
        // Cancel a buffered read while the connector is still sending. Keep
        // the other 63 slots occupied to detect even a single leaked permit.
        streams.push(open().await.unwrap());
        held.push(arrivals.recv().await.unwrap());
        let mut reading = Box::pin(query_relational_post(config(&url, &client), &query));
        let mut body = tokio::select! {
            _ = &mut reading => panic!("read completed before release"),
            arrival = arrivals.recv() => arrival.unwrap(),
        };
        let mut replacement = tokio_test::task::spawn(open());
        assert!(replacement.poll().is_pending());
        assert!(!replacement.is_woken());
        drop(reading);
        assert!(replacement.is_woken());
        body.closed().await;
        streams.push(replacement.await.unwrap());
        held.push(arrivals.recv().await.unwrap());
        assert_eq!(streams.len(), P);
    })
    .await
    .expect("mixed traffic and full recovery");
}
