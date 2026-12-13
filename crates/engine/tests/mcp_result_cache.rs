//! Through MCP's authenticated session seam and the real planner and executor.
//! The db hook supplies the rows of the remote permission predicate.
mod in_process;

use axum::{Json, Router, http::HeaderMap, routing::post};
use engine::EngineState;
use serde_json::{Value, json};
use std::sync::Arc;

async fn permission_rows(headers: HeaderMap) -> Json<Value> {
    if headers.get("x-mokeql-site").is_some_and(|v| v == "broken") {
        // Missing the join column makes the permission predicate fail.
        return Json(json!({"ndcResponse":[{"rows":[{}]}]}));
    }
    let id = if headers.get("x-mokeql-site").is_some_and(|v| v == "blue") {
        1
    } else {
        2
    };
    Json(json!({"ndcResponse":[{"rows":[{"movie_id":id,"total_votes":id}]}]}))
}

async fn fixture() -> Value {
    let connector = in_process::start_connector().await;
    let hook = in_process::serve(Router::new().route("/", post(permission_rows))).await;
    let mut metadata: Value = serde_json::from_str(include_str!(
        "execute/remote_relationships/remote_in_local/local_array_remote_object/custom_ndc_and_pg_ndc/metadata.json"
    )).unwrap();
    let graphs = metadata["subgraphs"].as_array_mut().unwrap();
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
            object["definition"]["permissions"][0]["select"]["filter"] = json!({"relationship":{
                "name":"Analytics","predicate":{"fieldComparison":{"field":"movie_id","operator":"_eq","value":{"literal":1}}}
            }});
        }
    }
    let objects = graphs[0]["objects"].as_array_mut().unwrap();
    objects.push(
        json!({"kind":"LifecyclePluginHook","version":"v1","definition":{
            "pre":"ndcRequest","name":"permissions","url":{"value":format!("http://{hook}")},
            "connectors":["db"],"config":{"request":{"forwardHeaders":["X-Mokeql-Site"]}}
        }}),
    );
    for (model, ttl, headers) in [
        ("Movies", "30s", json!([])),
        ("MovieAnalytics", "12s", json!(["x-mokeql-site"])),
    ] {
        objects.push(json!({"kind":"CachePolicy","version":"v1","definition":{
            "target":{"model":model},"ttl":ttl,"mode":"always","keyBy":{"headers":headers}
        }}));
    }
    metadata
}

fn build(metadata: &Value, mode: mcp::ToolMode) -> EngineState {
    configured(metadata, mode, true)
}

fn configured(metadata: &Value, mode: mcp::ToolMode, enabled: bool) -> EngineState {
    let mut input = metadata.clone();
    if mode == mcp::ToolMode::Compact {
        input["supergraph"] = json!({"objects":[{"kind":"McpConfig","version":"v1","definition":{"compactThreshold":0}}]});
    }
    EngineState::from_metadata_with_cache(
        &input.to_string(),
        &in_process::noauth_config(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        "x-mokeql-auth-mode".into(),
        30 * 1024 * 1024,
        enabled,
    )
    .unwrap()
}

// Keep loader validation intact, then remove its header list so this test
// can succeed only if the runtime independently walks connector settings.
fn without_declared_headers(metadata: &Value, mode: mcp::ToolMode) -> EngineState {
    let mut state = build(metadata, mode);
    let (_, extensions) = mokeql_metadata::parse(&metadata.to_string()).unwrap();
    let mut settings = extensions.resolve(&state.resolved_metadata).unwrap();
    settings.defaults.tool_mode = mode;
    for policy in settings.cache_policies.values_mut() {
        policy.key_by.headers.clear();
    }
    state.mcp_catalog = Arc::new(EngineState::build_mcp_catalog(
        &state.resolved_metadata,
        settings,
        true,
    ));
    state
}

const MODES: [(mcp::ToolMode, bool); 2] = [
    (mcp::ToolMode::PerModel, false),
    (mcp::ToolMode::Compact, true),
];

async fn call(
    state: &EngineState,
    compact: bool,
    modern: bool,
    site: Option<&str>,
    id: u32,
) -> (HeaderMap, Value) {
    let (tool, args) = movie_request(compact);
    send(state, tool, args, modern, site, id).await
}

fn movie_request(compact: bool) -> (&'static str, Value) {
    if compact {
        (
            "query",
            json!({"request":{"version":"v1","queries":{"movies":{"model":{
                "subgraph":"default","modelName":"Movies","selection":{"title":{"field":{"fieldName":"title"}}}
            }}}}}),
        )
    } else {
        ("query_movies", json!({"fields":["title"]}))
    }
}

async fn send(
    state: &EngineState,
    tool: &str,
    args: Value,
    modern: bool,
    site: Option<&str>,
    id: u32,
) -> (HeaderMap, Value) {
    let mut headers = HeaderMap::new();
    if let Some(site) = site {
        headers.insert("x-mokeql-site", site.parse().unwrap());
    }
    run_call(state, tool, args, modern, headers, id, "one").await
}

async fn run_call(
    state: &EngineState,
    tool: &str,
    args: Value,
    modern: bool,
    mut headers: HeaderMap,
    id: u32,
    tenant: &str,
) -> (HeaderMap, Value) {
    let mut params = json!({"name":tool,"arguments":args});
    if modern {
        headers.insert("mcp-protocol-version", "2026-07-28".parse().unwrap());
        headers.insert("mcp-method", "tools/call".parse().unwrap());
        headers.insert("mcp-name", tool.parse().unwrap());
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
    }
    let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params});
    let (response_headers, answer) = post_mcp(state, &headers, &request, tenant).await;
    assert_eq!(answer["id"], id, "{answer}");
    if headers.get("x-mokeql-site").is_some_and(|v| v == "broken") {
        assert_eq!(answer["result"]["isError"], true, "{answer}");
    } else {
        assert!(
            answer["result"]["structuredContent"].is_object(),
            "{answer}"
        );
    }
    assert_eq!(answer["result"]["resultType"].is_string(), modern);
    (response_headers, answer["result"].clone())
}

async fn post_mcp(
    state: &EngineState,
    headers: &HeaderMap,
    request: &Value,
    tenant: &str,
) -> (HeaderMap, Value) {
    post_as(
        state,
        headers,
        request,
        "admin",
        json!({"x-mokeql-role":{"Unparsed":"admin"},"x-mokeql-tenant":{"Unparsed":tenant}}),
    )
    .await
}

async fn post_as(
    state: &EngineState,
    headers: &HeaderMap,
    request: &Value,
    role: &str,
    variables: Value,
) -> (HeaderMap, Value) {
    let session = serde_json::from_value(json!({"role":role,"variables":variables})).unwrap();
    let response = mcp::handle(
        &state.mcp_catalog,
        mcp::EngineContext {
            metadata: &state.resolved_metadata,
            http_context: &state.http_context,
            expose_internal_errors: state.expose_internal_errors,
        },
        &session,
        headers,
        request.to_string().into(),
    )
    .await;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(parts.headers["content-length"], bytes.len().to_string());
    (parts.headers, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn tools_list_leaves_the_result_cache_untouched_in_both_eras() {
    let metadata = fixture().await;
    for mode in [mcp::ToolMode::PerModel, mcp::ToolMode::Compact] {
        let state = build(&metadata, mode);
        let metrics = || {
            let mut output = String::new();
            state.mcp_catalog.write_result_cache_metrics(&mut output);
            output
        };
        let before = metrics();
        assert!(before.contains("event=\"miss\""));
        for (modern, version) in [(true, "2026-07-28"), (false, "2025-11-25")] {
            let mut headers = HeaderMap::new();
            headers.insert("mcp-protocol-version", version.parse().unwrap());
            let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
            if modern {
                headers.insert("mcp-method", "tools/list".parse().unwrap());
                request["params"] = json!({"_meta":{
                    "io.modelcontextprotocol/protocolVersion":version,
                    "io.modelcontextprotocol/clientCapabilities":{}
                }});
            }
            let (reply, answer) = post_mcp(&state, &headers, &request, "one").await;
            assert!(answer["result"]["tools"].is_array(), "{answer}");
            assert_eq!(reply.contains_key("etag"), modern);
            for name in [mokeql_brand::CACHE_HEADER, "age", "cache-control"] {
                assert!(!reply.contains_key(name), "{name}");
            }
            assert!(answer["result"]["_meta"].get("cache").is_none());
            // A malformed version must still fail header validation in either era.
            headers.insert(
                "mcp-protocol-version",
                axum::http::HeaderValue::from_bytes(b"2026-07-2\xff").unwrap(),
            );
            let (_, error) = post_mcp(&state, &headers, &request, "one").await;
            assert_eq!(error["error"]["code"], -32020, "{error}");
            assert_eq!(metrics(), before);
        }
    }
}

#[tokio::test]
async fn even_an_unused_session_variable_partitions_entries_and_admin_can_bypass() {
    let metadata = fixture().await;
    for (mode, compact) in MODES {
        for modern in [true, false] {
            let state = configured(&metadata, mode, true);
            for (id, tenant, bypass, expected) in [
                (1, "one", true, "bypass;reason=no-cache"),
                (2, "one", false, "miss"),
                (3, "two", false, "miss"),
                (4, "one", false, "hit"),
                (5, "one", true, "bypass;reason=no-cache"),
            ] {
                let mut headers = HeaderMap::new();
                headers.insert("x-mokeql-site", "blue".parse().unwrap());
                if bypass {
                    headers.insert("cache-control", "private, No-Cache".parse().unwrap());
                }
                let (tool, mut args) = movie_request(compact);
                if !compact {
                    args = if id == 4 {
                        json!({"limit":1, "fields":["title"]})
                    } else {
                        json!({"fields":["title"], "limit":1})
                    };
                }
                let (headers, _) = run_call(&state, tool, args, modern, headers, id, tenant).await;
                assert_eq!(headers[mokeql_brand::CACHE_HEADER], expected);
            }
        }
    }
}

#[tokio::test]
async fn a_missing_write_epoch_disables_reuse() {
    let metadata = fixture().await;
    for (mode, compact) in MODES {
        for modern in [true, false] {
            let mut state = configured(&metadata, mode, true);
            let (headers, _) = call(&state, compact, modern, Some("blue"), 1).await;
            assert_eq!(headers[mokeql_brand::CACHE_HEADER], "miss");
            state
                .http_context
                .ndc_flights
                .as_ref()
                .unwrap()
                .bump_epoch();
            let (headers, _) = call(&state, compact, modern, Some("blue"), 2).await;
            assert_eq!(headers[mokeql_brand::CACHE_HEADER], "miss");
            state.http_context.ndc_flights = None;
            let (headers, _) = call(&state, compact, modern, Some("blue"), 3).await;
            assert_eq!(
                headers[mokeql_brand::CACHE_HEADER],
                "bypass;reason=no-epoch"
            );
        }
    }
}

#[tokio::test]
async fn execution_errors_are_never_replayed() {
    let metadata = fixture().await;
    for (mode, compact) in MODES {
        for modern in [true, false] {
            let state = configured(&metadata, mode, true);
            for id in 1..=2 {
                let (headers, result) = call(&state, compact, modern, Some("broken"), id).await;
                assert_eq!(result["isError"], true);
                assert_eq!(headers[mokeql_brand::CACHE_HEADER], "bypass;reason=error");
                assert_eq!(headers["cache-control"], "private, max-age=0");
            }
        }
    }
}

#[tokio::test]
async fn remote_permission_hook_isolates_results_in_both_eras_and_modes() {
    let metadata = fixture().await;
    for (mode, compact) in MODES {
        let state = without_declared_headers(&metadata, mode);
        for modern in [true, false] {
            let (headers, blue) = call(&state, compact, modern, Some("blue"), 1).await;
            assert_eq!(headers.get(mokeql_brand::CACHE_HEADER).unwrap(), "miss");
            assert_eq!(headers["cache-control"], "private, max-age=12");
            let (headers, red) = call(&state, compact, modern, Some("red"), 2).await;
            assert_eq!(headers[mokeql_brand::CACHE_HEADER], "miss");
            assert_ne!(blue["structuredContent"], red["structuredContent"]);
            let (headers, again) = call(&state, compact, modern, Some("blue"), 3).await;
            assert_eq!(headers[mokeql_brand::CACHE_HEADER], "hit");
            assert_eq!(again["structuredContent"], blue["structuredContent"]);
            assert_eq!(again["_meta"]["cache"]["status"], "hit");
            assert_eq!(
                again["_meta"]["cache"]["age"].as_u64().unwrap().to_string(),
                headers["age"].to_str().unwrap()
            );
            let (headers, _) = call(&state, compact, modern, None, 4).await;
            assert_eq!(
                headers[mokeql_brand::CACHE_HEADER],
                "bypass;reason=missing-header"
            );
        }
        let mut metrics = String::new();
        state.mcp_catalog.write_result_cache_metrics(&mut metrics);
        for model in ["Movies", "MovieAnalytics"] {
            for (event, count) in [("hit", 2), ("miss", 4), ("bypass", 2)] {
                assert!(
                    metrics.contains(&format!(
                        r#"model="default.{model}",event="{event}"}} {count}"#
                    )),
                    "{metrics}"
                );
            }
        }
        let reloaded = build(&metadata, mode);
        let (headers, _) = call(&reloaded, compact, true, Some("blue"), 5).await;
        assert_eq!(headers[mokeql_brand::CACHE_HEADER], "miss");
    }
}

#[tokio::test]
async fn remote_include_varies_by_the_target_hooks_header() {
    let mut metadata = fixture().await;
    for obj in metadata["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if obj["kind"] == "ModelPermissions" && obj["definition"]["modelName"] == "Movies" {
            obj["definition"]["permissions"][0]["select"]["filter"] = Value::Null;
        }
    }
    let state = without_declared_headers(&metadata, mcp::ToolMode::PerModel);
    let args =
        json!({"limit":1,"fields":["title"],"include":{"Analytics":{"fields":["total_votes"]}}});
    for (id, site, expected, votes) in [
        (1, "blue", "miss", 1),
        (2, "red", "miss", 2),
        (3, "blue", "hit", 1),
    ] {
        let (headers, answer) =
            send(&state, "query_movies", args.clone(), true, Some(site), id).await;
        assert_eq!(headers[mokeql_brand::CACHE_HEADER], expected);
        assert_eq!(
            answer["structuredContent"]["rows"][0]["Analytics"][0]["total_votes"], votes,
            "{answer}"
        );
    }
}

#[tokio::test]
async fn missing_related_policy_runs_uncached_without_headers() {
    let mut metadata = fixture().await;
    metadata["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .retain(|object| {
            object["kind"] != "CachePolicy"
                || object["definition"]["target"]["model"] != "MovieAnalytics"
        });
    let state = build(&metadata, mcp::ToolMode::PerModel);
    for id in 1..=2 {
        let (headers, result) = call(&state, false, true, Some("blue"), id).await;
        assert!(!headers.contains_key(mokeql_brand::CACHE_HEADER));
        assert!(!headers.contains_key("cache-control"));
        assert!(result.get("_meta").is_none());
    }
}

#[tokio::test]
async fn kill_switch_removes_the_entire_cache_path() {
    let metadata = fixture().await;
    for (mode, compact) in MODES {
        for modern in [true, false] {
            let state = configured(&metadata, mode, false);
            for id in 1..=2 {
                let (headers, result) = call(&state, compact, modern, Some("blue"), id).await;
                assert!(!headers.contains_key(mokeql_brand::CACHE_HEADER));
                assert!(!headers.contains_key("cache-control"));
                assert!(!headers.contains_key("age"));
                assert!(result.get("_meta").is_none());
            }
            let mut output = String::new();
            state.mcp_catalog.write_result_cache_metrics(&mut output);
            assert!(output.is_empty());
        }
    }
}

#[tokio::test]
async fn result_cache_metrics_sum_roles_without_naming_them_by_default() {
    let mut metadata = fixture().await;
    let roles = ["cinema_curator_236", "festival_judge_236"];
    for object in metadata["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if let Some(Value::Array(permissions)) = object.pointer_mut("/definition/permissions") {
            let template = permissions[0].clone();
            *permissions = roles
                .map(|role| {
                    let mut grant = template.clone();
                    grant["role"] = json!(role);
                    grant
                })
                .into();
        }
    }
    let state = build(&metadata, mcp::ToolMode::PerModel);
    let mut headers = HeaderMap::new();
    headers.insert("x-mokeql-site", "blue".parse().unwrap());
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"query_movies","arguments":{"fields":["title"]}}});
    let fill = async |role: &str| {
        let vars = json!({"x-mokeql-role":{"Parsed":role}});
        let (reply, _) = post_as(&state, &headers, &request, role, vars).await;
        assert_eq!(reply[mokeql_brand::CACHE_HEADER], "miss");
    };
    // Fill both partitions, then trigger write invalidation on the next fill.
    fill(roles[0]).await;
    fill(roles[1]).await;
    state
        .http_context
        .ndc_flights
        .as_ref()
        .unwrap()
        .bump_epoch();
    fill(roles[0]).await;
    let addr = in_process::serve(engine::get_base_routes(state, 1024)).await;
    let metrics = reqwest::get(format!("http://{addr}/metrics"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    for role in roles {
        assert!(!metrics.contains(role), "scrape exposed {role}");
    }
    assert!(!metrics.contains("role="));
    for model in ["Movies", "MovieAnalytics"] {
        for (family, label, count) in [
            ("total", "event=\"miss\"", 3),
            ("evictions_total", "cause=\"write\"", 2),
        ] {
            let sample = format!(
                r#"mokeql_result_cache_{family}{{model="default.{model}",{label}}} {count}"#
            );
            assert_eq!(
                metrics.lines().filter(|line| *line == sample).count(),
                1,
                "{metrics}"
            );
        }
    }
}

#[tokio::test]
async fn metadata_activates_cache_and_metrics_on_the_running_engine() {
    let state = EngineState::from_metadata(
        &fixture().await.to_string(),
        &in_process::noauth_config(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        "x-mokeql-auth-mode".into(),
        30 * 1024 * 1024,
    )
    .unwrap();
    let app = engine::get_base_routes(state.clone(), 1024 * 1024).merge(engine::get_mcp_route(
        state,
        &[],
        1024 * 1024,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();
    for (id, expected) in [(1, "miss"), (2, "hit")] {
        let reply = client
            .post(format!("{url}/mcp"))
            .header("accept", "application/json, text/event-stream")
            .header("x-mokeql-site", "blue")
            .json(&json!({"jsonrpc":"2.0","method":"tools/call","id":id,
                "params":{"name":"query_movies","arguments":{"fields":["title"]}}}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let headers = reply.headers().clone();
        let body: Value = reply.json().await.unwrap();
        assert_eq!(body["id"], id);
        assert_eq!(
            body["result"]["_meta"]["cache"]["status"], expected,
            "{body}"
        );
        assert_eq!(headers[mokeql_brand::CACHE_HEADER], expected);
    }
    let metrics = client
        .get(format!("{url}/metrics"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let (events, evictions) = metrics
        .split_once("# TYPE mokeql_result_cache_evictions_total counter\n")
        .unwrap();
    assert!(!evictions.contains("mokeql_result_cache_total{"));
    assert!(!events.contains("mokeql_result_cache_evictions_total{"));
    for model in ["Movies", "MovieAnalytics"] {
        for cause in ["size", "expired", "write"] {
            assert!(metrics.contains(&format!(r#"mokeql_result_cache_evictions_total{{model="default.{model}",cause="{cause}"}} 0"#)), "{metrics}");
        }
        for (event, count) in [("hit", 1), ("miss", 1), ("bypass", 0)] {
            assert!(metrics.contains(&format!(r#"mokeql_result_cache_total{{model="default.{model}",event="{event}"}} {count}"#)), "{metrics}");
        }
    }
}

#[tokio::test]
async fn seeded_sessions_with_the_same_tenant_never_share_across_roles() {
    use rand::{RngExt, SeedableRng, rngs::StdRng};

    let mut metadata = fixture().await;
    for object in metadata["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if matches!(
            object["kind"].as_str(),
            Some("ModelPermissions" | "TypePermissions")
        ) {
            let mut restricted = object["definition"]["permissions"][0].clone();
            restricted["role"] = json!("restricted");
            if object["definition"]["modelName"] == "Movies" {
                let filter = restricted["select"]["filter"].take();
                restricted["select"]["filter"] = json!({"and":[filter,{"fieldComparison":{
                    "field":"movie_id","operator":"_eq","value":{"literal":1}
                }}]});
            }
            object["definition"]["permissions"]
                .as_array_mut()
                .unwrap()
                .push(restricted);
        }
    }
    let state = build(&metadata, mcp::ToolMode::PerModel);
    let uncached = configured(&metadata, mcp::ToolMode::PerModel, false);
    let mut rng = StdRng::seed_from_u64(236);
    let mut different = 0;
    for n in 0..32 {
        let mut headers = HeaderMap::new();
        let site = if rng.random_bool(0.5) { "blue" } else { "red" };
        headers.insert("x-mokeql-site", site.parse().unwrap());
        let request = json!({"jsonrpc":"2.0","id":n,"method":"tools/call",
            "params":{"name":"query_movies","arguments":{"fields":["title"]}}});
        let mut vars =
            json!({"x-mokeql-tenant":{"Unparsed":format!("{n}-{}",rng.random::<u32>())}});
        let mut roles = ["admin", "restricted"];
        if rng.random_bool(0.5) {
            roles.reverse();
        }
        let mut answers = Vec::new();
        for role in roles {
            vars["x-mokeql-role"] = json!({"Parsed":role});
            let (_, expected) = post_as(&uncached, &headers, &request, role, vars.clone()).await;
            let rows = &expected["result"]["structuredContent"]["rows"];
            assert!(rows.is_array(), "{expected}");
            for status in ["miss", "hit"] {
                let (reply, answer) = post_as(&state, &headers, &request, role, vars.clone()).await;
                assert_eq!(reply[mokeql_brand::CACHE_HEADER], status);
                assert_eq!(&answer["result"]["structuredContent"]["rows"], rows);
            }
            answers.push(rows.clone());
        }
        if answers[0] != answers[1] {
            different += 1;
        }
    }
    assert!(different > 0 && different < 32);
}

#[tokio::test]
async fn remote_permission_connector_presets_partition_even_without_declared_headers() {
    let mut metadata = fixture().await;
    for object in metadata["subgraphs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .flat_map(|graph| graph["objects"].as_array_mut().unwrap())
    {
        let kind = object["kind"].as_str().unwrap().to_owned();
        let definition = &mut object["definition"];
        if kind == "DataConnectorLink" && definition["name"] == "db" {
            let schema = &mut definition["schema"]["schema"];
            schema["scalar_types"]["Headers"] = json!({
                "representation":{"type":"json"},"aggregate_functions":{},"comparison_operators":{}
            });
            let collection = schema["collections"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|c| c["name"] == "movie_analytics")
                .unwrap();
            collection["arguments"]["headers"] = json!({"type":{"type":"named","name":"Headers"}});
            definition["argumentPresets"] = json!([{"argument":"headers","value":{"httpHeaders":{
                "forward":["X-Mokeql-Tenant"],"additional":{}
            }}}]);
        }
        if kind == "CachePolicy" && definition["target"]["model"] == "MovieAnalytics" {
            definition["keyBy"]["headers"] = json!(["x-mokeql-site", "x-mokeql-tenant"]);
        }
    }
    let state = without_declared_headers(&metadata, mcp::ToolMode::PerModel);
    let mut headers = HeaderMap::new();
    headers.insert("x-mokeql-site", "blue".parse().unwrap());
    for (tenant, expected) in [("a", "miss"), ("b", "miss"), ("a", "hit")] {
        headers.insert("x-mokeql-tenant", tenant.parse().unwrap());
        let (tool, args) = movie_request(false);
        let (reply, _) =
            run_call(&state, tool, args, true, headers.clone(), 1, "same-session").await;
        assert_eq!(reply[mokeql_brand::CACHE_HEADER], expected);
    }
}
