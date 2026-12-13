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
    let input = metadata.to_string();
    let mut state = EngineState::from_metadata(
        &input,
        &in_process::noauth_config(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        "x-mokeql-auth-mode".into(),
        30 * 1024 * 1024,
    )
    .unwrap();
    // The engine currently passes only defaults and role settings to Catalog.
    let (_, extensions) = mokeql_metadata::parse(&input).unwrap();
    let mut settings = extensions.resolve(&state.resolved_metadata).unwrap();
    settings.defaults.tool_mode = mode;
    let (mut catalog, _) = mcp::Catalog::with_role_settings(
        &state.resolved_metadata,
        &settings.defaults,
        &settings.roles,
    );
    catalog.install_result_cache(
        &state.resolved_metadata,
        settings.cache_policies.into_iter().map(|(model, p)| {
            (
                model,
                mcp::ResultPolicy {
                    ttl: p.ttl,
                    ttl_jitter_percent: p.ttl_jitter_percent,
                    max_entry_bytes: p.max_entry_bytes,
                    headers: p.key_by.headers,
                    coalesce: p.coalesce,
                },
            )
        }),
    );
    state.mcp_catalog = Arc::new(catalog);
    state
}

async fn call(
    state: &EngineState,
    compact: bool,
    modern: bool,
    site: Option<&str>,
    id: u32,
) -> (HeaderMap, Value) {
    let (tool, args) = if compact {
        (
            "query",
            json!({"request":{"version":"v1","queries":{"movies":{"model":{
                "subgraph":"default","modelName":"Movies","selection":{"title":{"field":{"fieldName":"title"}}}
            }}}}}),
        )
    } else {
        ("query_movies", json!({"fields":["title"]}))
    };
    send(state, tool, args, modern, site, id).await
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
    let session = serde_json::from_value(
        json!({"role":"admin","variables":{"x-mokeql-role":{"Unparsed":"admin"},
            "x-mokeql-tenant":{"Unparsed":tenant}}}),
    )
    .unwrap();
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
            for name in ["x-mokeql-cache", "age", "cache-control"] {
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
    let state = build(&fixture().await, mcp::ToolMode::PerModel);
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
        let args = if id == 4 {
            json!({"limit":1, "fields":["title"]})
        } else {
            json!({"fields":["title"], "limit":1})
        };
        let (headers, _) = run_call(&state, "query_movies", args, true, headers, id, tenant).await;
        assert_eq!(headers["x-mokeql-cache"], expected);
    }
}

#[tokio::test]
async fn a_missing_write_epoch_disables_reuse() {
    let mut state = build(&fixture().await, mcp::ToolMode::PerModel);
    let (headers, _) = call(&state, false, true, Some("blue"), 1).await;
    assert_eq!(headers["x-mokeql-cache"], "miss");
    state
        .http_context
        .ndc_flights
        .as_ref()
        .unwrap()
        .bump_epoch();
    let (headers, _) = call(&state, false, true, Some("blue"), 2).await;
    assert_eq!(headers["x-mokeql-cache"], "miss");
    state.http_context.ndc_flights = None;
    let (headers, _) = call(&state, false, true, Some("blue"), 3).await;
    assert_eq!(headers["x-mokeql-cache"], "bypass;reason=no-epoch");
}

#[tokio::test]
async fn execution_errors_are_never_replayed() {
    let state = build(&fixture().await, mcp::ToolMode::PerModel);
    for id in 1..=2 {
        let (headers, result) = call(&state, false, true, Some("broken"), id).await;
        assert_eq!(result["isError"], true);
        assert_eq!(headers["x-mokeql-cache"], "bypass;reason=error");
        assert_eq!(headers["cache-control"], "private, max-age=0");
    }
}

#[tokio::test]
async fn remote_permission_hook_isolates_results_in_both_eras_and_modes() {
    let metadata = fixture().await;
    for (mode, compact) in [
        (mcp::ToolMode::Compact, true),
        (mcp::ToolMode::PerModel, false),
    ] {
        let state = build(&metadata, mode);
        for modern in [true, false] {
            let (headers, blue) = call(&state, compact, modern, Some("blue"), 1).await;
            assert_eq!(headers.get("x-mokeql-cache").unwrap(), "miss");
            assert_eq!(headers["cache-control"], "private, max-age=12");
            let (headers, red) = call(&state, compact, modern, Some("red"), 2).await;
            assert_eq!(headers["x-mokeql-cache"], "miss");
            assert_ne!(blue["structuredContent"], red["structuredContent"]);
            let (headers, again) = call(&state, compact, modern, Some("blue"), 3).await;
            assert_eq!(headers["x-mokeql-cache"], "hit");
            assert_eq!(again["structuredContent"], blue["structuredContent"]);
            assert_eq!(again["_meta"]["cache"]["status"], "hit");
            assert_eq!(
                again["_meta"]["cache"]["age"].as_u64().unwrap().to_string(),
                headers["age"].to_str().unwrap()
            );
            let (headers, _) = call(&state, compact, modern, None, 4).await;
            assert_eq!(headers["x-mokeql-cache"], "bypass;reason=missing-header");
        }
        let mut metrics = String::new();
        state.mcp_catalog.write_result_cache_metrics(&mut metrics);
        for model in ["Movies", "MovieAnalytics"] {
            for (event, count) in [("hit", 2), ("miss", 4), ("bypass", 2)] {
                assert!(
                    metrics.contains(&format!(
                        r#"model="default.{model}",role="admin",event="{event}"}} {count}"#
                    )),
                    "{metrics}"
                );
            }
        }
        let reloaded = build(&metadata, mode);
        let (headers, _) = call(&reloaded, compact, true, Some("blue"), 5).await;
        assert_eq!(headers["x-mokeql-cache"], "miss");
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
    let state = build(&metadata, mcp::ToolMode::PerModel);
    let args =
        json!({"limit":1,"fields":["title"],"include":{"Analytics":{"fields":["total_votes"]}}});
    for (id, site, expected, votes) in [
        (1, "blue", "miss", 1),
        (2, "red", "miss", 2),
        (3, "blue", "hit", 1),
    ] {
        let (headers, answer) =
            send(&state, "query_movies", args.clone(), true, Some(site), id).await;
        assert_eq!(headers["x-mokeql-cache"], expected);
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
        assert!(!headers.contains_key("x-mokeql-cache"));
        assert!(!headers.contains_key("cache-control"));
        assert!(result.get("_meta").is_none());
    }
}

#[tokio::test]
async fn kill_switch_removes_the_entire_cache_path() {
    if std::env::var_os("MOKEQL_CACHE").is_none_or(|value| value != "off") {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kill_switch_removes_the_entire_cache_path"])
            .env("MOKEQL_CACHE", "off")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        return;
    }
    let state = build(&fixture().await, mcp::ToolMode::PerModel);
    for id in 1..=2 {
        let (headers, result) = call(&state, false, true, Some("blue"), id).await;
        assert!(!headers.contains_key("x-mokeql-cache"));
        assert!(!headers.contains_key("cache-control"));
        assert!(!headers.contains_key("age"));
        assert!(result.get("_meta").is_none());
    }
    let mut output = String::new();
    state.mcp_catalog.write_result_cache_metrics(&mut output);
    assert!(output.is_empty());
}
