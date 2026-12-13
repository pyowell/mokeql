//! GraphQL through the engine, with a loopback NDC connector controlling each reply.
mod in_process;

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tower::ServiceExt;

const THRESHOLD: usize = 512;
const QUERY: &str = "{ Track { AlbumId Album { AlbumId } } }";

struct Call {
    collection: String,
    keys: Vec<usize>,
    body: axum::body::Bytes,
    reply: oneshot::Sender<Response>,
}

impl Call {
    fn succeed(self) {
        let rows: Vec<_> = self
            .keys
            .iter()
            .map(|id| json!({"rows":[{"AlbumId":id}]}))
            .collect();
        self.reply.send(Json(rows).into_response()).unwrap();
    }
}

async fn engine(count: usize, version: &'static str) -> (Router, mpsc::UnboundedReceiver<Call>) {
    engine_with_limit(count, version, 30 * 1024 * 1024).await
}

async fn engine_with_limit(
    count: usize,
    version: &'static str,
    limit: usize,
) -> (Router, mpsc::UnboundedReceiver<Call>) {
    let (tx, calls) = mpsc::unbounded_channel();
    let stub = Router::new().fallback(move |headers: HeaderMap, body: axum::body::Bytes| {
        let tx = tx.clone();
        async move {
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(headers[ndc_models::VERSION_HEADER_NAME], version);
            if request["collection"] == "Track" {
                if let Some(id) = request["query"]["limit"].as_u64() {
                    return Json(json!([{"rows":[{"AlbumId":id}]}])).into_response();
                }
                if request["query"]["fields"].get("TrackId").is_some() {
                    let rows: Vec<_> = (1..=count)
                        .rev()
                        .chain([1, count])
                        .map(|id| json!({"TrackId":id % 3, "AlbumId":id}))
                        .collect();
                    return Json(json!([{"rows":rows}])).into_response();
                }
                let rows: Vec<_> = (1..=count).map(|id| json!({"AlbumId":id})).collect();
                return Json(json!([{"rows":rows}])).into_response();
            }
            let key = match request["collection"].as_str().unwrap() {
                "Album" => "$field_AlbumId",
                "Artist" => "$field_ArtistId",
                other => panic!("unexpected collection {other}"),
            };
            let keys = request["variables"]
                .as_array()
                .unwrap()
                .iter()
                .map(|set| serde_json::from_value(set[key].clone()).unwrap())
                .collect();
            let (reply, receive) = oneshot::channel();
            tx.send(Call {
                collection: request["collection"].as_str().unwrap().to_owned(),
                keys,
                body,
                reply,
            })
            .unwrap();
            receive
                .await
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    });
    let url = format!("http://{}", in_process::serve(stub).await);
    let mut metadata: Value = serde_json::from_str(include_str!(
        "../../latency-harness/workloads/remote_joins/metadata.json"
    ))
    .unwrap();
    let schema = match version {
        "0.1.0" => include_str!("execute/common_metadata/postgres_connector_ndc_v01_schema.json"),
        "0.2.0" => include_str!("execute/common_metadata/postgres_connector_ndc_v02_schema.json"),
        _ => unreachable!(),
    };
    let mut link =
        serde_json::from_str::<Value>(schema).unwrap()["subgraphs"][0]["objects"][0].take();
    link["definition"]["url"]["singleUrl"]["value"] = json!(url);
    for graph in metadata["subgraphs"].as_array_mut().unwrap() {
        graph["objects"].as_array_mut().unwrap().push(link.clone());
    }
    let objects = metadata["subgraphs"][0]["objects"].as_array_mut().unwrap();
    let mut pair = objects
        .iter()
        .find(|object| object["kind"] == "Relationship" && object["definition"]["name"] == "Album")
        .unwrap()
        .clone();
    pair["definition"]["name"] = json!("AlbumByPair");
    pair["definition"]["mapping"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "source":{"fieldPath":[{"fieldName":"TrackId"}]},
            "target":{"modelField":[{"fieldName":"ArtistId"}]}
        }));
    objects.push(pair);
    let (metadata, auth) = engine::resolve_metadata(
        &metadata.to_string(),
        &in_process::noauth_config(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_owned(),
        limit,
    )
    .unwrap();
    (engine::get_base_routes(state, 1024), calls)
}

#[tokio::test]
async fn splitting_cannot_bypass_the_connector_response_limit() {
    tokio::time::timeout(Duration::from_secs(10), async {
        // The left side fits, and so does either right half by itself.
        let (app, mut calls) = engine_with_limit(THRESHOLD + 1, "0.1.0", THRESHOLD * 20).await;
        let request = tokio::spawn(graphql(app, QUERY));
        for _ in 0..2 {
            calls.recv().await.unwrap().succeed();
        }
        let response: Value = serde_json::from_str(&request.await.unwrap()).unwrap();
        assert!(response["data"]["Track"].is_null());
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("limit")
        );
    })
    .await
    .unwrap();
}

async fn graphql(app: Router, query: &str) -> String {
    let request = Request::post("/graphql")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            9000,
        ))))
        .header("content-type", "application/json")
        .body(Body::from(json!({"query":query}).to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn single_key_requests_match_the_original_wire_bytes() {
    // Captured from main (9d4d7e8e5). With one key, hash-set order cannot vary.
    let expected = concat!(
        r#"{"collection":"Album","query":{"fields":{"AlbumId":{"type":"column","column":"AlbumId","fields":null}},"#,
        r#""predicate":{"type":"binary_comparison_operator","column":{"type":"column","name":"AlbumId","path":[]},"#,
        r#""operator":"_eq","value":{"type":"variable","name":"$field_AlbumId"}}},"arguments":{},"#,
        r#""collection_relationships":{},"variables":[{"$field_AlbumId":1}]}"#
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        for (version, bytes) in [
            ("0.1.0", expected.to_owned()),
            ("0.2.0", expected.replace(r#","path":[]"#, "")),
        ] {
            let (app, mut calls) = engine(1, version).await;
            let request = tokio::spawn(graphql(app, QUERY));
            let call = calls.recv().await.unwrap();
            assert_eq!(call.body, bytes.as_bytes());
            call.succeed();
            assert_eq!(
                request.await.unwrap(),
                r#"{"data":{"Track":[{"AlbumId":1,"Album":{"AlbumId":1}}]}}"#
            );
            assert!(calls.try_recv().is_err());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn threshold_edges_preserve_key_order_on_both_ndc_versions() {
    tokio::time::timeout(Duration::from_secs(20), async {
        for version in ["0.1.0", "0.2.0"] {
            for count in [THRESHOLD - 1, THRESHOLD, THRESHOLD + 1] {
                let (app, mut calls) = engine(count, version).await;
                let mut request = tokio::spawn(graphql(app, QUERY));
                let mut pending = Vec::new();
                for _ in 0..if count > THRESHOLD { 2 } else { 1 } {
                    let call = tokio::select! {
                        call = calls.recv() => call.unwrap(),
                        result = &mut request => panic!("early response: {:.240}", result.unwrap()),
                    };
                    assert_eq!(call.collection, "Album");
                    assert!(
                        call.keys.len() <= THRESHOLD,
                        "sent {} keys",
                        call.keys.len()
                    );
                    pending.push(call);
                }
                // All chunks must be in flight before the connector replies.
                // On the odd split, the second half has one fewer key.
                pending.sort_by_key(|call| call.keys.len());
                if count > THRESHOLD {
                    assert_eq!(pending[0].keys.len(), count / 2);
                    assert_eq!(pending[1].keys.len(), count.div_ceil(2));
                }
                for call in pending {
                    call.succeed();
                    tokio::task::yield_now().await;
                }
                let rows: Vec<_> = (1..=count)
                    .map(|id| json!({"AlbumId":id,"Album":{"AlbumId":id}}))
                    .collect();
                assert_eq!(
                    request.await.unwrap(),
                    json!({"data":{"Track":rows}}).to_string()
                );
                assert!(calls.try_recv().is_err());
            }
        }
    })
    .await
    .expect("all expected chunks arrived and completed");
}

#[tokio::test]
async fn repeated_rows_count_once_for_single_and_composite_keys() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for (count, sends) in [(THRESHOLD, 1), (THRESHOLD + 1, 2)] {
            let (app, mut calls) = engine(count, "0.2.0").await;
            for relation in ["Album", "AlbumByPair"] {
                let query = format!("{{ Track {{ TrackId AlbumId {relation} {{ AlbumId }} }} }}");
                let app = app.clone();
                let request = tokio::spawn(async move { graphql(app, &query).await });
                let mut seen = Vec::new();
                for _ in 0..sends {
                    let call = calls.recv().await.unwrap();
                    if relation == "AlbumByPair" {
                        let body: Value = serde_json::from_slice(&call.body).unwrap();
                        for set in body["variables"].as_array().unwrap() {
                            let album = set["$field_AlbumId"].as_u64().unwrap();
                            assert_eq!(set["$field_ArtistId"], album % 3);
                        }
                    }
                    seen.extend_from_slice(&call.keys);
                    call.succeed();
                }
                seen.sort_unstable();
                assert_eq!(seen, (1..=count).collect::<Vec<_>>());
                let response: Value = serde_json::from_str(&request.await.unwrap()).unwrap();
                let rows = response["data"]["Track"].as_array().unwrap();
                let joined: Vec<_> = rows
                    .iter()
                    .map(|row| row[relation]["AlbumId"].as_u64().unwrap())
                    .collect();
                let expected: Vec<_> = (1..=count as u64).rev().chain([1, count as u64]).collect();
                assert_eq!(joined, expected);
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_extra_rowset_cannot_shift_later_keys_or_publish_partial_rows() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (app, mut calls) = engine(THRESHOLD + 1, "0.2.0").await;
        let request = tokio::spawn(graphql(app, QUERY));
        let first = calls.recv().await.unwrap();
        let second = calls.recv().await.unwrap();
        first.succeed();
        let wrong = vec![json!({"rows":[]}); second.keys.len() + 1];
        second.reply.send(Json(wrong).into_response()).unwrap();
        let response: Value = serde_json::from_str(&request.await.unwrap()).unwrap();
        assert!(response["data"]["Track"].is_null());
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("RowSet")
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn typed_and_raw_chunks_join_before_nested_keys_are_collected() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (app, mut calls) = engine(THRESHOLD + 1, "0.2.0").await;
        let query = "{ Track { AlbumId Album { Title ArtistId Artist { ArtistId } } } }";
        let mut request = tokio::spawn(graphql(app, query));
        let first = calls.recv().await.unwrap();
        let second = calls.recv().await.unwrap();
        for (call, groups) in [(second, json!([])), (first, Value::Null)] {
            assert_eq!(call.collection, "Album");
            // Groups trigger the connector client's typed fallback. Both chunks
            // refer to one artist so the nested join should see just one key.
            let rows = vec![json!({"rows":[{"Title":"A", "ArtistId":7}],"groups":groups}); call.keys.len()];
            let body = serde_json::to_string(&rows).unwrap().replace("\"A\"", r#""\u0041""#);
            call.reply.send(([(axum::http::header::CONTENT_TYPE, "application/json")], body).into_response()).unwrap();
        }
        let artist = tokio::select! { c = calls.recv()=>c.unwrap(), r = &mut request=>panic!("early {r:?}") };
        assert_eq!(artist.collection, "Artist");
        assert_eq!(artist.keys, [7]);
        artist.reply.send(Json(json!([{"rows":[{"ArtistId":7}]}])).into_response()).unwrap();
        // The unchunked connector client falls back for the entire response.
        let body = request.await.unwrap();
        assert_eq!(body.matches(r#""Title":"A""#).count(), THRESHOLD + 1);
        let response: Value = serde_json::from_str(&body).unwrap();
        let rows = response["data"]["Track"].as_array().unwrap();
        assert_eq!(rows.len(), THRESHOLD + 1);
        assert!(rows.iter().all(|row| row["Album"]["Artist"]["ArtistId"] == 7));
    }).await.unwrap();
}

#[tokio::test]
async fn connector_error_fails_the_whole_join_without_waiting_for_the_other_chunk() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for version in ["0.1.0", "0.2.0"] {
            let (app, mut calls) = engine(THRESHOLD + 1, version).await;
            let request = tokio::spawn(graphql(app, QUERY));
            let mut held = calls.recv().await.unwrap();
            let failed = calls.recv().await.unwrap();
            let error = (
                StatusCode::FORBIDDEN,
                Json(json!({"message":"denied","details":{"code":42}})),
            );
            failed.reply.send(error.into_response()).unwrap();
            let response: Value = serde_json::from_str(&request.await.unwrap()).unwrap();
            assert!(response["data"]["Track"].is_null());
            assert_eq!(
                response["errors"][0]["message"],
                "error from data source: denied"
            );
            assert_eq!(response["errors"][0]["extensions"]["details"]["code"], 42);
            held.reply.closed().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelling_a_large_join_releases_both_permits() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (app, mut calls) = engine(THRESHOLD * 5, "0.2.0").await;
        let request = tokio::spawn(graphql(app.clone(), QUERY));
        let mut first = calls.recv().await.unwrap();
        let mut second = calls.recv().await.unwrap();
        assert_eq!(first.keys.len() + second.keys.len(), THRESHOLD * 5);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        first.reply.closed().await;
        second.reply.closed().await;

        // Distinct limits give the probes distinct root and foreach requests.
        // Hold all the RHS replies at once. Even one leaked permit stalls this.
        let mut probes = Vec::new();
        let mut held = Vec::new();
        for id in 1..=engine_types::ConnectorLimits::DEFAULT.max_concurrency {
            let query = format!("{{ Track(limit: {id}) {{ AlbumId Album {{ AlbumId }} }} }}");
            let app = app.clone();
            probes.push(tokio::spawn(async move { graphql(app, &query).await }));
            let probe = calls.recv().await.unwrap();
            assert_eq!(probe.keys, [id]);
            held.push(probe);
        }
        for probe in held {
            probe.succeed();
        }
        for probe in probes {
            let response: Value = serde_json::from_str(&probe.await.unwrap()).unwrap();
            assert!(response.get("errors").is_none());
        }
    })
    .await
    .expect("every connector permit returned after cancellation");
}

#[tokio::test]
async fn identical_large_joins_share_each_chunk_even_when_the_leader_leaves() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (app, mut calls) = engine(THRESHOLD + 1, "0.2.0").await;
        let leader = tokio::spawn(graphql(app.clone(), QUERY));
        let first = calls.recv().await.unwrap();
        let second = calls.recv().await.unwrap();
        // The first root has finished. Only the two foreach sends can join.
        let follower = tokio::spawn(graphql(app.clone(), QUERY));
        loop {
            let response = app
                .clone()
                .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
                .await
                .unwrap();
            let metrics = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            if std::str::from_utf8(&metrics)
                .unwrap()
                .lines()
                .any(|line| line == "mokeql_ndc_flights_joined_total 2")
            {
                break;
            }
            assert!(calls.try_recv().is_err(), "duplicate foreach send");
            tokio::task::yield_now().await;
        }
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        second.succeed();
        first.succeed();
        let response: Value = serde_json::from_str(&follower.await.unwrap()).unwrap();
        assert_eq!(
            response["data"]["Track"].as_array().unwrap().len(),
            THRESHOLD + 1
        );
        assert!(calls.try_recv().is_err());
    })
    .await
    .unwrap();
}
