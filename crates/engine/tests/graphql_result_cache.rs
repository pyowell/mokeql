//! Result isolation through the authenticated GraphQL route and the running binary.
mod in_process;

use axum::{
    Json, Router,
    body::Body,
    extract::ConnectInfo,
    http::{HeaderMap, Request},
    routing::post,
};
use engine::EngineState;
use mokeql_brand::CACHE_HEADER;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};
use tower::ServiceExt as _;

fn policy(model: &str, ttl: &str) -> Value {
    json!({"kind":"CachePolicy","version":"v1","definition":{
        "target":{"model":model},"ttl":ttl,"mode":"always"
    }})
}

async fn movies(predicate: bool) -> Value {
    let connector = in_process::start_connector().await;
    let hook = in_process::serve(Router::new().route(
        "/",
        post(|headers: HeaderMap| async move {
            if headers.get("x-mokeql-site").is_some_and(|v| v == "broken") {
                return Json(json!({"ndcResponse":[{"rows":[{}]}]}));
            }
            let id = if headers.get("x-mokeql-site").is_some_and(|v| v == "blue")
                || headers.get("baggage").is_some_and(|v| v == "site=blue")
            {
                1
            } else {
                2
            };
            Json(json!({"ndcResponse":[{"rows":[{"movie_id":id,"total_votes":id}]}]}))
        }),
    ))
    .await;
    let mut graph: Value = serde_json::from_str(include_str!(
        "execute/remote_relationships/remote_in_local/local_array_remote_object/custom_ndc_and_pg_ndc/metadata.json"
    )).unwrap();
    let graphs = graph["subgraphs"].as_array_mut().unwrap();
    for file in [
        include_str!("execute/common_metadata/postgres_connector_ndc_v01_schema.json"),
        include_str!("execute/common_metadata/custom_connector_v02_schema.json"),
    ] {
        let mut doc: Value = serde_json::from_str(file).unwrap();
        graphs.append(doc["subgraphs"].as_array_mut().unwrap());
    }
    for object in graphs
        .iter_mut()
        .flat_map(|g| g["objects"].as_array_mut().unwrap())
    {
        if object["kind"] == "DataConnectorLink" && object["definition"]["name"] == "custom" {
            object["definition"]["url"] =
                json!({"singleUrl":{"value":format!("http://{connector}")}});
        }
        if object["kind"] == "ModelPermissions" && object["definition"]["modelName"] == "Movies" {
            object["definition"]["permissions"][1]["select"]["filter"]["fieldComparison"]["value"]
                ["sessionVariable"] = json!("x-mokeql-user-id");
        }
        if predicate
            && object["kind"] == "ModelPermissions"
            && object["definition"]["modelName"] == "Movies"
        {
            object["definition"]["permissions"][0]["select"]["filter"] = json!({"relationship":{
                "name":"Analytics","predicate":{"fieldComparison":{"field":"movie_id","operator":"_eq","value":{"literal":1}}}
            }});
        }
    }
    let mut analytics = policy("MovieAnalytics", "12s");
    analytics["definition"]["keyBy"] = json!({"headers":["x-mokeql-site"]});
    graphs[0]["objects"].as_array_mut().unwrap().extend([
        json!({"kind":"LifecyclePluginHook","version":"v1","definition":{
            "pre":"ndcRequest","name":"permissions","url":{"value":format!("http://{hook}")},
            "connectors":["db"],"config":{"request":{"forwardHeaders":["X-Mokeql-Site"]}}
        }}),
        policy("Movies", "30s"),
        analytics,
    ]);
    graph
}

fn build(graph: &Value, auth: &str) -> EngineState {
    EngineState::from_metadata(
        &graph.to_string(),
        auth,
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
    )
    .unwrap()
}

fn derived_headers(graph: &Value) -> EngineState {
    let mut state = build(graph, &in_process::noauth_config());
    // Remove declarations only after validation, forcing runtime derivation.
    let (_, extensions) = mokeql_metadata::parse(&graph.to_string()).unwrap();
    let mut settings = extensions.resolve(&state.resolved_metadata).unwrap();
    for p in settings.cache_policies.values_mut() {
        p.key_by.headers.clear();
    }
    state.mcp_catalog = Arc::new(EngineState::build_mcp_catalog(
        &state.resolved_metadata,
        settings,
        true,
    ));
    state
}

async fn send(app: &Router, body: Value, headers: &[(&str, &str)]) -> (HeaderMap, Value) {
    let mut req = Request::post("/graphql")
        .header("content-type", "application/json")
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
    for &(name, value) in headers {
        req = req.header(name, value);
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.headers, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn auth_webhook_baggage_reaching_a_remote_predicate_partitions_results() {
    opentelemetry::global::set_text_map_propagator(tracing_util::text_map_propagator(
        tracing_util::PropagateBaggage::Disable,
    ));
    let auth = in_process::serve(Router::new().route(
        "/",
        axum::routing::get(|headers: HeaderMap| async move {
            let site = headers["x-mokeql-source"].to_str().unwrap();
            (
                [("baggage", format!("site={site}"))],
                Json(json!({"x-mokeql-role":"admin"})),
            )
        }),
    ))
    .await;
    let config = json!({"version":"v4","definition":{"mode":{"webhook":{
        "method":"GET","url":{"value":format!("http://{auth}/")},
        "customHeadersConfig":{"headers":{"forward":["x-mokeql-source"],"additional":{}}}
    }}}});
    let state = build(&movies(true).await, &config.to_string());
    let app = engine::get_base_routes(state, 1_000_000);
    let mut rows = Vec::new();
    for (source, status) in [("blue", "miss"), ("red", "miss"), ("blue", "hit")] {
        let (headers, body) = send(
            &app,
            json!({"query":"{ MovieMany { title } }"}),
            &[("x-mokeql-site", "same"), ("x-mokeql-source", source)],
        )
        .await;
        assert!(body["data"]["MovieMany"].is_array(), "{body}");
        assert_eq!(headers[CACHE_HEADER], status);
        rows.push(body);
    }
    assert_ne!(rows[0], rows[1]);
    assert_eq!(rows[0], rows[2]);
}

#[tokio::test]
async fn remote_permissions_and_joins_isolate_rows_by_forwarded_header() {
    for predicate in [true, false] {
        let graph = movies(predicate).await;
        let query = if predicate {
            "{ MovieMany { title } }"
        } else {
            "{ MovieMany(limit:1) { title Analytics { total_votes } } }"
        };
        for state in [
            build(&graph, &in_process::noauth_config()),
            derived_headers(&graph),
        ] {
            let app = engine::get_base_routes(state, 1_000_000);
            let mut rows = Vec::new();
            for (site, status) in [("blue", "miss"), ("red", "miss"), ("blue", "hit")] {
                let (h, body) =
                    send(&app, json!({"query":query}), &[("x-mokeql-site", site)]).await;
                assert!(
                    body["data"]["MovieMany"].is_array() && body.get("errors").is_none(),
                    "{body}"
                );
                assert_eq!(
                    h.get(CACHE_HEADER)
                        .unwrap_or_else(|| panic!("missing cache status: {body}")),
                    status
                );
                assert_eq!(h["cache-control"], "private, max-age=12");
                let timing = h["server-timing"].to_str().unwrap();
                assert!(
                    timing.contains("cache;") && timing.contains("total;"),
                    "{timing}"
                );
                assert_eq!(h.get_all("server-timing").iter().count(), 1);
                assert!(timing.contains("normalize;"));
                if status == "hit" {
                    assert!(
                        !timing.contains("plan;") && !timing.contains("serialize_response;"),
                        "{timing}"
                    );
                }
                rows.push(body);
            }
            assert_ne!(rows[0], rows[1]);
            assert_eq!(rows[0], rows[2]);
            let (h, _) = send(&app, json!({"query":query}), &[]).await;
            assert_eq!(h[CACHE_HEADER], "bypass;reason=missing-header");
        }
    }
}

fn objects(graph: &mut Value) -> &mut Vec<Value> {
    graph["subgraphs"][0]["objects"].as_array_mut().unwrap()
}

fn router(graph: &Value) -> Router {
    engine::get_base_routes(build(graph, &in_process::noauth_config()), 1_000_000)
}

fn uncovered(h: &HeaderMap) {
    for name in [CACHE_HEADER, "age", "cache-control"] {
        assert!(!h.contains_key(name), "{h:?}");
    }
    assert!(
        !h.get_all("server-timing")
            .iter()
            .any(|v| v.to_str().unwrap().contains("cache;"))
    );
}

#[tokio::test]
async fn concurrent_cold_reads_share_a_result_flight() {
    let state = build(&movies(false).await, &in_process::noauth_config());
    let app = engine::get_base_routes(state, 1_000_000);
    let query = json!({"query":"{ MovieMany { title } }"});
    // Both futures reach the store on this thread before the loopback
    // connector can answer the leader.
    let (first, second) = tokio::join!(send(&app, query.clone(), &[]), send(&app, query, &[]));
    assert_eq!(first.0[CACHE_HEADER], "miss");
    assert_eq!(second.0[CACHE_HEADER], "miss");
    assert_eq!(first.1, second.1);
    let response = app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let metrics = std::str::from_utf8(&bytes).unwrap();
    assert!(
        metrics.lines().any(
            |line| line.contains("default.Movies") && line.ends_with(r#"event="coalesced"} 1"#)
        ),
        "{metrics}"
    );
}

#[tokio::test]
async fn no_policy_and_validation_failures_produce_no_cache_headers() {
    let mut graph = movies(false).await;
    let covered = router(&graph);
    objects(&mut graph).retain(|obj| obj["kind"] != "CachePolicy");
    let state = build(&graph, &in_process::noauth_config());
    assert!(state.mcp_catalog.result_cache().is_none());
    let plain = engine::get_base_routes(state, 1_000_000);
    for _ in 0..2 {
        let (h, b) = send(&plain, json!({"query":"{ MovieMany { title } }"}), &[]).await;
        assert!(b["data"]["MovieMany"].is_array(), "{b}");
        uncovered(&h);
        let (h, b) = send(&covered, json!({"query":"{ MovieMany { unknown } }"}), &[]).await;
        assert!(b["errors"].is_array() && b["data"].is_null(), "{b}");
        uncovered(&h);
    }
}

#[tokio::test]
async fn roles_tenants_and_unused_session_variables_partition_entries() {
    use jsonwebtoken::{EncodingKey, Header, encode};
    use rand::{RngExt, SeedableRng, rngs::StdRng};
    let graph = movies(false).await;
    let auth = include_str!("mokeql_names/auth_config.json");
    let fixture: Value = serde_json::from_str(auth).unwrap();
    let signing = EncodingKey::from_secret(
        fixture
            .pointer("/definition/mode/jwt/key/fixed/key/value")
            .unwrap()
            .as_str()
            .unwrap()
            .as_bytes(),
    );
    let app = engine::get_base_routes(build(&graph, auth), 1_000_000);
    let mut rng = StdRng::seed_from_u64(237);
    let mut expected = std::collections::HashMap::new();
    for _ in 0..16 {
        let tenant = rng.random::<u32>();
        for (role, t, extra) in [
            ("admin", tenant, None),
            ("user1", tenant, None),
            ("admin", tenant, Some("a")),
            ("admin", tenant, Some("b")),
            ("admin", tenant ^ 1, None),
            ("admin", tenant, None),
        ] {
            let mut claims = json!({"x-mokeql-default-role":"admin","x-mokeql-allowed-roles":["admin","user1"],"x-mokeql-tenant":t.to_string(),"x-mokeql-user-id":"1"});
            if let Some(extra) = extra {
                claims["x-mokeql-extra"] = json!(extra);
            }
            let token = encode(
                &Header::default(),
                &json!({"sub":"reader","iat":1700000000,"exp":4102444800_u64,"claims":claims}),
                &signing,
            )
            .unwrap();
            let (h, b) = send(
                &app,
                json!({"query":"{ MovieMany { title } }"}),
                &[
                    ("authorization", &format!("Bearer {token}")),
                    ("x-mokeql-role", role),
                ],
            )
            .await;
            assert!(b.get("errors").is_none(), "{b}");
            if let Some(previous) = expected.insert((role, t, extra), b.clone()) {
                assert_eq!(h[CACHE_HEADER], "hit");
                assert_eq!(previous, b);
            } else {
                assert_eq!(h[CACHE_HEADER], "miss", "{role} {t} {extra:?}");
            }
        }
        assert_ne!(
            expected[&("user1", tenant, None)],
            expected[&("admin", tenant, None)]
        );
    }
}

#[tokio::test]
async fn a_warm_entry_cannot_bypass_a_pre_parse_decision() {
    use axum::{http::StatusCode, response::IntoResponse as _};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut graph = movies(false).await;
    let seen = Arc::new(AtomicUsize::new(0));
    let plugin = in_process::serve(Router::new().route(
        "/",
        post(move || {
            let n = seen.fetch_add(1, Ordering::Relaxed);
            async move {
                if n == 2 {
                    Json(json!({"errors":[{"message":"denied"}]})).into_response()
                } else {
                    StatusCode::NO_CONTENT.into_response()
                }
            }
        }),
    ))
    .await;
    objects(&mut graph).push(json!({"kind":"LifecyclePluginHook","version":"v1","definition":{
        "pre":"parse","name":"allow-list","url":{"value":format!("http://{plugin}/")},
        "config":{"request":{"headers":{},"session":{},"rawRequest":{"query":{},"variables":{}}}}
    }}));
    let app = router(&graph);
    let request = json!({"query":"{ MovieMany { title } }"});
    for status in ["miss", "hit", "denied", "hit"] {
        let (h, body) = send(&app, request.clone(), &[]).await;
        if status == "denied" {
            uncovered(&h);
            assert_eq!(body["errors"][0]["message"], "denied");
        } else {
            assert_eq!(h[CACHE_HEADER], status);
            assert!(body["data"]["MovieMany"].is_array());
        }
    }
}

#[tokio::test]
async fn normalized_operations_preserve_alias_order_names_and_values() {
    let app = router(&movies(false).await);
    let query = "query A($n: Int!, $o: Int!) { MovieMany(limit:$n,offset:$o) { title rating } }";
    for (text, vars, status) in [
        (query, json!({"n":1,"o":0}), "miss"),
        (
            "# comment\n query A($n:Int! $o:Int!){MovieMany(offset:$o limit:$n){ title, rating }}",
            json!({"o":0,"n":1}),
            "hit",
        ),
        (query, json!({"o":1,"n":1}), "miss"),
        (
            "query B($n:Int! $o:Int!){MovieMany(limit:$n offset:$o){title rating}}",
            json!({"n":1,"o":0}),
            "miss",
        ),
        (
            "query A($n:Int! $o:Int!){MovieMany(limit:$n offset:$o){rating title}}",
            json!({"n":1,"o":0}),
            "miss",
        ),
        (
            "query A($n:Int! $o:Int!){MovieMany(limit:$n offset:$o){name:title rating}}",
            json!({"n":1,"o":0}),
            "miss",
        ),
    ] {
        let (h, b) = send(&app, json!({"query":text,"variables":vars}), &[]).await;
        assert!(b.get("errors").is_none(), "{b}");
        assert_eq!(h[CACHE_HEADER], status, "{text}");
    }
}

#[tokio::test]
async fn all_roots_and_local_relationships_must_opt_in_and_shortest_ttl_wins() {
    let mut graph = movies(false).await;
    let queries = [
        "{ MovieMany(limit:1) { Actors { name } } }",
        "{ MovieMany(limit:1) { title } ActorMany(limit:1) { name } }",
    ];
    let app = router(&graph);
    for q in queries {
        let (h, b) = send(&app, json!({"query":q}), &[]).await;
        assert!(b.get("errors").is_none(), "{b}");
        uncovered(&h);
    }
    let mut actors = policy("Actors", "1s");
    actors["definition"]["ttlJitter"] = json!("50%");
    objects(&mut graph).push(actors);
    let app = router(&graph);
    for q in queries {
        for status in ["miss", "hit"] {
            let (h, b) = send(&app, json!({"query":q}), &[]).await;
            assert!(b.get("errors").is_none(), "{b}");
            assert_eq!(h[CACHE_HEADER], status);
            assert!(
                h["cache-control"] == "private, max-age=0"
                    || h["cache-control"] == "private, max-age=1"
            );
        }
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    for q in queries {
        assert_eq!(
            send(&app, json!({"query":q}), &[]).await.0[CACHE_HEADER],
            "miss"
        );
    }
}

#[tokio::test]
async fn missing_predicate_policy_never_admits_or_reports_a_hit() {
    let mut graph = movies(true).await;
    objects(&mut graph).retain(|obj| {
        obj["kind"] != "CachePolicy" || obj["definition"]["target"]["model"] != "MovieAnalytics"
    });
    let app = router(&graph);
    for _ in 0..2 {
        let (h, b) = send(
            &app,
            json!({"query":"{ MovieMany { title } }"}),
            &[("x-mokeql-site", "blue")],
        )
        .await;
        assert!(b.get("errors").is_none(), "{b}");
        uncovered(&h);
    }
}

#[tokio::test]
async fn remote_argument_presets_are_derived_even_with_empty_policy_headers() {
    let mut graph = movies(true).await;
    for obj in graph["subgraphs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .flat_map(|g| g["objects"].as_array_mut().unwrap())
    {
        let kind = obj["kind"].as_str().unwrap().to_owned();
        let d = &mut obj["definition"];
        if kind == "DataConnectorLink" && d["name"] == "db" {
            let schema = &mut d["schema"]["schema"];
            schema["scalar_types"]["Headers"] = json!({"representation":{"type":"json"},"aggregate_functions":{},"comparison_operators":{}});
            let collection = schema["collections"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|c| c["name"] == "movie_analytics")
                .unwrap();
            collection["arguments"]["headers"] = json!({"type":{"type":"named","name":"Headers"}});
            d["argumentPresets"] = json!([{"argument":"headers","value":{"httpHeaders":{"forward":["X-Mokeql-Region"],"additional":{}}}}]);
        }
        if kind == "CachePolicy" && d["target"]["model"] == "MovieAnalytics" {
            d["keyBy"]["headers"] = json!(["x-mokeql-site", "x-mokeql-region"]);
        }
    }
    let app = engine::get_base_routes(derived_headers(&graph), 1_000_000);
    for (region, status) in [("a", "miss"), ("b", "miss"), ("a", "hit")] {
        let (h, b) = send(
            &app,
            json!({"query":"{ MovieMany { title } }"}),
            &[("x-mokeql-site", "blue"), ("x-mokeql-region", region)],
        )
        .await;
        assert!(b.get("errors").is_none(), "{b}");
        assert_eq!(h[CACHE_HEADER], status);
    }
}

#[tokio::test]
async fn errors_and_partial_data_never_fill() {
    for (predicate, query) in [
        (true, "{ MovieMany { title } }"),
        (
            false,
            "{ MovieMany(limit:1) { title } AnalyticsById(analytics_id:1) { total_votes } }",
        ),
    ] {
        let app = router(&movies(predicate).await);
        for _ in 0..2 {
            let (h, b) = send(&app, json!({"query":query}), &[("x-mokeql-site", "broken")]).await;
            assert!(b["errors"].is_array(), "{b}");
            assert!(b["data"].is_object(), "{b}");
            assert_eq!(b["data"]["MovieMany"].is_array(), !predicate, "{b}");
            assert_eq!(h[CACHE_HEADER], "bypass;reason=partial");
            assert_eq!(h["cache-control"], "private, max-age=0");
        }
    }
}

#[tokio::test]
async fn admin_no_cache_size_and_epoch_bypasses() {
    let mut graph = movies(false).await;
    let request = json!({"query":"{ MovieMany { title } }"});
    let mut state = build(&graph, &in_process::noauth_config());
    let app = engine::get_base_routes(state.clone(), 1_000_000);
    for status in ["miss", "hit", "bypass;reason=no-cache", "hit"] {
        let h = if status == "bypass;reason=no-cache" {
            vec![("cache-control", "private, No-Cache")]
        } else {
            vec![]
        };
        assert_eq!(
            send(&app, request.clone(), &h).await.0[CACHE_HEADER],
            status
        );
    }
    state
        .http_context
        .ndc_flights
        .as_ref()
        .unwrap()
        .bump_epoch();
    assert_eq!(
        send(&app, request.clone(), &[]).await.0[CACHE_HEADER],
        "miss"
    );
    state.http_context.ndc_flights = None;
    let app = engine::get_base_routes(state, 1_000_000);
    assert_eq!(
        send(&app, request.clone(), &[]).await.0[CACHE_HEADER],
        "bypass;reason=no-epoch"
    );
    for object in objects(&mut graph) {
        if object["kind"] == "CachePolicy" {
            object["definition"]["maxEntryBytes"] = json!(1);
        }
    }
    let app = router(&graph);
    for _ in 0..2 {
        assert_eq!(
            send(&app, request.clone(), &[]).await.0[CACHE_HEADER],
            "bypass;reason=too-large"
        );
    }
}

#[tokio::test]
async fn covered_subscription_bypasses_every_time() {
    let mut graph = movies(false).await;
    let config: Value = serde_json::from_str(include_str!(
        "execute/subscriptions/introspection/metadata.json"
    ))
    .unwrap();
    graph["supergraph"] = config["supergraph"].clone();
    for obj in objects(&mut graph) {
        if obj["kind"] == "Model" && obj["definition"]["name"] == "Movies" {
            obj["definition"]["graphql"]["selectMany"]["subscription"] =
                json!({"rootField":"watchMovies"});
        }
        if obj["kind"] == "ModelPermissions" && obj["definition"]["modelName"] == "Movies" {
            obj["definition"]["permissions"][0]["select"]["allowSubscriptions"] = json!(true);
        }
    }
    let app = router(&graph);
    for _ in 0..2 {
        let (h, b) = send(
            &app,
            json!({"query":"subscription { watchMovies { title } }"}),
            &[],
        )
        .await;
        assert!(b["errors"].is_array(), "{b}");
        assert_eq!(
            h.get(CACHE_HEADER).unwrap_or_else(|| panic!("{b}")),
            "bypass;reason=subscription"
        );
    }
}

#[tokio::test]
async fn a_mutation_reading_a_covered_relationship_always_executes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut graph = movies(false).await;
    let writes = Arc::new(AtomicUsize::new(0));
    let calls = writes.clone();
    let connector = in_process::serve(Router::new().route(
        "/mutation",
        post(move || {
            let movie = calls.fetch_add(1, Ordering::Relaxed) + 1;
            async move {
                Json(
                    json!({"operation_results":[{"type":"procedure","result":{"movie_id":movie}}]}),
                )
            }
        }),
    ))
    .await;
    for obj in graph["subgraphs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .flat_map(|g| g["objects"].as_array_mut().unwrap())
    {
        if obj["kind"] == "DataConnectorLink" && obj["definition"]["name"] == "custom" {
            obj["definition"]["url"] = json!({"singleUrl":{"value":format!("http://{connector}")}});
            obj["definition"]["schema"]["schema"]["procedures"].as_array_mut().unwrap().push(json!({
                "name":"change","arguments":{},"result_type":{"type":"nullable","underlying_type":{"type":"named","name":"movie"}}
            }));
        }
    }
    objects(&mut graph).extend([
        json!({"kind":"Command","version":"v1","definition":{
            "name":"change","arguments":[],"outputType":"movie",
            "source":{"dataConnectorName":"custom","dataConnectorCommand":{"procedure":"change"}},
            "graphql":{"rootFieldName":"change","rootFieldKind":"Mutation"}
        }}),
        json!({"kind":"CommandPermissions","version":"v1","definition":{
            "commandName":"change","permissions":[{"role":"admin","allowExecution":true}]
        }}),
    ]);
    let app = router(&graph);
    for n in 1..=2 {
        let (h, b) = send(
            &app,
            json!({"query":"mutation { change { movie_id Analytics { total_votes } } }"}),
            &[("x-mokeql-site", "blue")],
        )
        .await;
        assert_eq!(b["data"]["change"]["movie_id"], n, "{b}");
        assert_eq!(writes.load(Ordering::Relaxed), n);
        assert_eq!(
            h.get(CACHE_HEADER).unwrap_or_else(|| panic!("{b}")),
            "bypass;reason=mutation"
        );
    }
}

#[cfg(unix)]
mod binary {
    use super::*;
    use rustix::process::{Pid, Signal, kill_process};
    use std::{
        fs,
        os::unix::process::ExitStatusExt as _,
        process::{Child, Command, Stdio},
        time::Duration,
    };
    use tokio::time::{sleep, timeout};

    struct Server(Child);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    async fn generation(server: &mut Server, url: &str, number: u8) -> String {
        let target = format!("mokeql_metadata_generation {number}");
        timeout(Duration::from_secs(15), async {
            loop {
                if let Some(exit) = server.0.try_wait().unwrap() {
                    if let Some(signal) = exit.signal() {
                        panic!("infrastructure failure: engine terminated by signal {signal}");
                    }
                    panic!("engine exited: {exit}");
                }
                if let Ok(reply) = reqwest::get(format!("{url}/metrics")).await {
                    let text = reply.text().await.unwrap();
                    if text.lines().any(|line| line == target) {
                        return text;
                    }
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("metadata generation was not published")
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Default,
        RoleLabelsCli,
        RoleLabelsEnv,
        CacheOffCli,
        CacheOffEnv,
    }

    impl Mode {
        fn enabled(self) -> bool {
            !matches!(self, Self::CacheOffCli | Self::CacheOffEnv)
        }
    }

    fn check(metrics: &str, mode: Mode, count: u8) {
        let samples = if matches!(mode, Mode::RoleLabelsCli | Mode::RoleLabelsEnv) {
            &[(",role=\"admin\"", count), (",role=\"user1\"", 0)][..]
        } else {
            for name in ["admin", "user1", "user2", "role="] {
                assert!(!metrics.contains(name), "{metrics}");
            }
            &[("", count)][..]
        };
        if !mode.enabled() {
            assert!(!metrics.contains("mokeql_result_cache_"), "{metrics}");
            return;
        }
        for (role, count) in samples {
            for event in ["hit", "miss"] {
                let expected = format!(
                    r#"mokeql_result_cache_total{{model="default.Movies"{role},event="{event}"}} {count}"#
                );
                assert!(metrics.lines().any(|line| line == expected), "{metrics}");
            }
            let eviction = format!(
                r#"mokeql_result_cache_evictions_total{{model="default.Movies"{role},cause="size"}} 0"#
            );
            assert!(metrics.lines().any(|line| line == eviction), "{metrics}");
        }
    }

    async fn reload(mode: Mode, pre: &str) {
        let mut graph = movies(false).await;
        let plugin = in_process::serve(
            Router::new().route("/", post(|| async { axum::http::StatusCode::NO_CONTENT })),
        )
        .await;
        let mut config =
            json!({"request":{"headers":{},"session":{},"rawRequest":{"query":{},"variables":{}}}});
        if pre == "response" {
            config["request"]["rawResponse"] = json!({});
            config["mode"] = json!({"type":"synchronous"});
        }
        objects(&mut graph).push(json!({"kind":"LifecyclePluginHook","version":"v1","definition":{
            "name":"observe","url":{"value":format!("http://{plugin}/")},"pre":pre,"config":config
        }}));
        let files = tempfile::tempdir().unwrap();
        let dir = files.path();
        fs::write(dir.join("metadata.json"), graph.to_string()).unwrap();
        fs::write(dir.join("auth.json"), in_process::noauth_config()).unwrap();
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let url = format!("http://{addr}");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mokeql"));
        cmd.env_clear()
            .current_dir(dir)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &addr.port().to_string(),
                "--metadata-path",
                "metadata.json",
                "--authn-config-path",
                "auth.json",
            ])
            .stdout(Stdio::null())
            .stderr(fs::File::create(dir.join("log")).unwrap());
        match mode {
            Mode::CacheOffCli => {
                cmd.args(["--cache", "off"]);
            }
            Mode::CacheOffEnv => {
                cmd.env("MOKEQL_CACHE", "off");
            }
            Mode::RoleLabelsCli => {
                cmd.args(["--metrics-role-labels", "on"]);
            }
            Mode::RoleLabelsEnv => {
                cmd.env("MOKEQL_METRICS_ROLE_LABELS", "on");
            }
            Mode::Default => {}
        }
        let mut server = Server(
            cmd.spawn()
                .expect("infrastructure failure launching engine"),
        );
        let client = reqwest::Client::new();
        for number in 1..=2 {
            if number == 2 {
                kill_process(Pid::from_child(&server.0), Signal::HUP).unwrap();
            }
            check(&generation(&mut server, &url, number).await, mode, 0);
            let log = fs::read_to_string(dir.join("log")).unwrap();
            assert_eq!(
                log.matches("CachePolicy and a pre-parse or pre-response hook are both configured")
                    .count(),
                usize::from(number)
            );
            for status in ["miss", "hit"] {
                let res = client
                    .post(format!("{url}/graphql"))
                    .json(&json!({"query":"{ MovieMany { title } }"}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                if mode.enabled() {
                    assert_eq!(res.headers()[CACHE_HEADER], status);
                } else {
                    uncovered(res.headers());
                }
                let body: Value = res.json().await.unwrap();
                assert!(body["data"]["MovieMany"].is_array(), "{body}");
            }
            check(&generation(&mut server, &url, number).await, mode, 1);
        }
    }

    #[tokio::test]
    async fn reload_starts_empty_and_resets_counters_with_plugin_warning() {
        reload(Mode::Default, "parse").await;
        reload(Mode::Default, "response").await;
    }

    #[tokio::test]
    async fn per_role_graphql_counts_require_explicit_opt_in_across_reload() {
        reload(Mode::RoleLabelsCli, "parse").await;
        reload(Mode::RoleLabelsEnv, "response").await;
    }

    #[tokio::test]
    async fn cli_and_environment_kill_switch_survive_reload() {
        reload(Mode::CacheOffCli, "parse").await;
        reload(Mode::CacheOffEnv, "response").await;
    }
}
