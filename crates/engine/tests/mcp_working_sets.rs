//! ADR 0029 D through the real dual-era POST route.
#[path = "entitlements/fixture.rs"]
#[allow(dead_code)]
mod fixture;
mod in_process;
#[path = "entitlements/sources.rs"]
#[allow(dead_code)]
mod sources;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use engine::owner::{Authority, Lifetime, Node, Principal, Signal};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};
use tower::ServiceExt as _;

// cargo test can run all of these in one process. The sole publisher is process-wide.
static HOST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Directory(Signal);
impl Authority for Directory {
    fn lookup(&self, _: &Principal, _: &[u8; 32]) -> Option<Lifetime> {
        Some(Lifetime::token(self.0.clone()))
    }
}

fn graph() -> Value {
    let mut input = sources::file_input();
    input["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind":"McpConfig","version":"v1","definition":{"workingSets":{
                "roles":["user"],"setRows":10,"setBytes":1024,"memoryThreshold":1024,
                "maxLeases":0,"principalSets":2,"principalRows":20,"principalBytes":2048,
                "nodeBytes":1048576
            }}
        }));
    input
}

struct Client<'a> {
    app: &'a Router,
    modern: bool,
    jwt: String,
}
impl Client<'_> {
    async fn send(&self, method: &str, params: Value) -> (HeaderMap, Value) {
        self.expect_status(method, params, 200).await
    }
    async fn expect_status(
        &self,
        method: &str,
        mut params: Value,
        status: u16,
    ) -> (HeaderMap, Value) {
        let mut req = Request::post("/mcp").header("authorization", format!("Bearer {}", self.jwt));
        if self.modern {
            req = req
                .header("Mcp-Method", method)
                .header("MCP-Protocol-Version", "2026-07-28");
            if let Some(name) = params["name"].as_str().or_else(|| params["uri"].as_str()) {
                req = req.header("Mcp-Name", name);
            }
            params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                                    "io.modelcontextprotocol/clientCapabilities":{}});
        }
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let reply = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let (parts, body) = reply.into_parts();
        let result: Value =
            serde_json::from_slice(&to_bytes(body, 100_000).await.unwrap()).unwrap();
        assert_eq!(parts.status, status, "{result}");
        (parts.headers, result)
    }
}

#[tokio::test]
async fn discovery_is_private_to_a_live_credential_in_both_modes_and_eras() {
    let _host = HOST.lock().await;
    let (revoke, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let directory = Arc::new(Directory(signal));
    assert!(Node::new(7, &[7, 8], directory.clone()).is_none());
    let mut node = Node::new(7, &[7], directory.clone()).unwrap();
    assert!(Node::new(7, &[7], directory).is_none());
    let mut apps = Vec::new();
    for threshold in [0, 10] {
        let mut input = graph();
        input["supergraph"]["objects"][1]["definition"]["compactThreshold"] = json!(threshold);
        let state = sources::state(&input).unwrap();
        let ordinary = engine::get_mcp_route(state.clone(), &[], 8192);
        let app = node.publish(state, &[], 8192);
        for modern in [true, false] {
            let client = Client {
                app: &app,
                modern,
                jwt: fixture::token(1),
            };
            let (headers, list) = client.send("tools/list", json!({})).await;
            let tools = list["result"]["tools"].as_array().unwrap();
            let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
            assert!(
                names.ends_with(&["create_working_set", "drop_working_set"]),
                "{list}"
            );
            for tool in &tools[tools.len() - 2..] {
                assert_eq!(
                    tool["annotations"],
                    json!({"readOnlyHint":true,"openWorldHint":false}),
                    "{tool}"
                );
            }
            assert_eq!(list["result"]["resultType"].is_string(), modern);
            let (regular, base) = Client {
                app: &ordinary,
                ..client
            }
            .send("tools/list", json!({}))
            .await;
            assert!(!base.to_string().contains("working_set"));
            if modern {
                assert_ne!(headers["etag"], regular["etag"]);
            }
        }
        apps.push(app);
    }
    revoke.close();
    for app in &apps {
        for modern in [true, false] {
            let (_, list) = Client {
                app,
                modern,
                jwt: fixture::token(1),
            }
            .send("tools/list", json!({}))
            .await;
            assert!(!list.to_string().contains("working_set"));
        }
    }
}

impl Client<'_> {
    async fn private(&self, method: &str, params: Value) -> Value {
        let (headers, body) = self.send(method, params).await;
        assert_eq!(
            headers.get("cache-control").and_then(|v| v.to_str().ok()),
            Some("private, no-store"),
            "{body}"
        );
        assert!(!headers.contains_key(mokeql_brand::CACHE_HEADER));
        assert!(!headers.contains_key("etag"));
        body
    }
    async fn call(&self, name: &str, args: Value) -> Value {
        self.private("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
    async fn refused_create(&self, code: &str) {
        let reply = self.call("create_working_set", create()).await;
        let result = &reply["result"];
        assert_eq!(result["isError"], true, "{reply}");
        assert!(result.get("structuredContent").is_none());
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        let text = content[0]["text"].as_str().unwrap();
        assert_eq!(text.split_whitespace().next(), Some(code), "{reply}");
    }
    async fn read(&self, uri: &Value) -> Value {
        self.private("resources/read", json!({"uri":uri})).await
    }
    async fn page(&self, uri: &Value) -> Value {
        let reply = self.read(uri).await;
        let result = &reply["result"];
        assert_eq!(result["contents"][0]["uri"], *uri, "{reply}");
        assert_eq!(result["contents"][0]["mimeType"], "application/json");
        if self.modern {
            assert_eq!(result["cacheScope"], "private");
            assert_eq!(result["ttlMs"], 0);
            assert_eq!(result["resultType"], "complete");
        } else {
            assert_eq!(result.as_object().unwrap().len(), 1);
        }
        serde_json::from_str(result["contents"][0]["text"].as_str().unwrap()).unwrap()
    }
}

async fn populated() -> Value {
    let addr=in_process::serve(Router::new().route("/query",axum::routing::post(||async {
        axum::Json(json!([{"rows":[{"id":"first-private"},{"id":"second-private"},{"id":"second-private"}]}]))
    }))).await;
    let mut input = graph();
    input["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
        json!(format!("http://{addr}"));
    input
}
fn create() -> Value {
    json!({"tool":"query_notes","arguments":{"fields":["id"]},"pageSize":2})
}

#[tokio::test]
async fn save_retry_follow_and_drop_in_both_eras() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let state = sources::state(&populated().await).unwrap();
    let app = node.publish(state, &[], 8192);
    for modern in [true, false] {
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let result = client.call("create_working_set", create()).await;
        let uri = &result["result"]["structuredContent"]["uri"];
        assert!(uri.as_str().unwrap().starts_with("mokeql://working-set/"));
        let first = client.page(uri).await;
        assert_eq!(
            first["rows"],
            json!([{"id":"first-private"},{"id":"second-private"}])
        );
        let next = &first["nextUri"];
        assert!(next.as_str().unwrap().contains("?cursor="));
        let last = client.page(next).await;
        assert_eq!(
            last,
            json!({"rows":[{"id":"second-private"}],"nextUri":null})
        );
        assert_eq!(client.page(next).await, last);
        let dropped = client.call("drop_working_set", json!({"uri":uri})).await;
        assert_eq!(
            dropped["result"]["structuredContent"],
            json!({"dropped":true})
        );
        for gone in [uri, next] {
            assert_eq!(client.read(gone).await["error"]["code"], -32602);
        }
    }
}

#[tokio::test]
async fn cursors_and_handles_disclose_nothing_to_a_different_owner() {
    let _host = HOST.lock().await;
    let (revoke, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let directory = Arc::new(Directory(signal));
    let mut node = Node::new(1, &[1], directory).unwrap();
    let state = sources::state(&populated().await).unwrap();
    let app = node.publish(state, &[], 8192);
    let mut handles = Vec::new();
    for modern in [true, false] {
        let alice = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let created = alice.call("create_working_set", create()).await;
        let original = created["result"]["structuredContent"]["uri"].clone();
        let page = alice.page(&original).await;
        let next = page["nextUri"].clone();
        let absent = json!("mokeql://working-set/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let missing = alice.read(&absent).await;
        assert_eq!(
            missing["error"],
            json!({"code":-32602,"message":"Working set not found. Create a new set."})
        );
        let drop_missing = alice.call("drop_working_set", json!({"uri":absent})).await;
        assert!(
            drop_missing["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("WORKING_SET_NOT_FOUND")
        );
        for jwt in [fixture::token_for("other", 1), fixture::token(2)] {
            let other = Client {
                app: &app,
                modern,
                jwt,
            };
            for uri in [&original, &next] {
                assert_eq!(other.read(uri).await, missing);
            }
            assert_eq!(
                other
                    .call("drop_working_set", json!({"uri":original}))
                    .await,
                drop_missing
            );
            let (_, list) = other.send("resources/list", json!({})).await;
            assert!(!list.to_string().contains("working-set"));
        }
        let (base, cursor) = next.as_str().unwrap().split_once("?cursor=").unwrap();
        let changed = if cursor.starts_with('A') { "B" } else { "A" };
        let tampered = json!(format!("{base}?cursor={changed}{}", &cursor[1..]));
        assert_eq!(alice.read(&tampered).await, missing);
        // Keep the version, nonce and URL encoding valid. Flip one bit
        // in the ciphertext, then one in the authentication tag.
        let wire = URL_SAFE_NO_PAD.decode(cursor).unwrap();
        assert_eq!(wire.len(), 1 + 12 + 64 + 16);
        for index in [1 + 12, wire.len() - 1] {
            let mut forged = wire.clone();
            forged[index] ^= 1;
            let token = URL_SAFE_NO_PAD.encode(forged);
            let uri = json!(format!("{base}?cursor={token}"));
            assert_eq!(alice.read(&uri).await, missing);
        }
        assert_eq!(
            alice.call("drop_working_set", json!({"uri":next})).await,
            drop_missing
        );
        if let Some((other, _)) = handles.first() {
            let transplanted = json!(format!("{}?cursor={cursor}", other));
            assert_eq!(alice.read(&transplanted).await, missing);
        }
        assert_eq!(
            alice.page(&next).await["rows"],
            json!([{"id":"second-private"}])
        );
        handles.push((base.to_owned(), next));
    }
    revoke.close();
    for modern in [true, false] {
        let alice = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        for (uri, next) in &handles {
            for gone in [json!(uri), next.clone()] {
                assert_eq!(alice.read(&gone).await["error"]["code"], -32602);
            }
        }
        alice
            .refused_create("WORKING_SET_LIFETIME_UNSUPPORTED")
            .await;
    }
}

#[tokio::test]
async fn create_requires_a_verified_principal_in_both_eras() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let mut input = graph();
    input["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let auth = include_str!("mcp_stdio/user.json");
    let state = engine::EngineState::from_metadata(
        &input.to_string(),
        auth,
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.into(),
        1_000_000,
    )
    .unwrap();
    let app = node.publish(state, &[], 8192);
    for modern in [false, true] {
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        client
            .refused_create("WORKING_SET_PRINCIPAL_REQUIRED")
            .await;
    }
}

#[tokio::test]
async fn create_distinguishes_node_capacity_from_set_size_in_both_eras() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    for too_large in [false, true] {
        let mut node = Node::new(7, &[7], Arc::new(Directory(signal.clone()))).unwrap();
        let mut input = populated().await;
        let config = &mut input["supergraph"]["objects"][1]["definition"]["workingSets"];
        // One node slot, with room in the principal quota for a second set.
        config["nodeBytes"] = json!(300_000);
        if too_large {
            config["setRows"] = json!(2);
        }
        let app = node.publish(sources::state(&input).unwrap(), &[], 8192);
        for modern in [false, true] {
            let client = Client {
                app: &app,
                modern,
                jwt: fixture::token(1),
            };
            if too_large {
                client.refused_create("WORKING_SET_TOO_LARGE").await;
            } else {
                let saved = client.call("create_working_set", create()).await;
                let uri = &saved["result"]["structuredContent"]["uri"];
                assert!(uri.is_string(), "{saved}");
                client.refused_create("WORKING_SET_CAPACITY").await;
                client.page(uri).await;
                let drop = client.call("drop_working_set", json!({"uri":uri})).await;
                assert_eq!(drop["result"]["structuredContent"]["dropped"], true);
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn protected_audit_resolves_tags_without_sharing_results_or_grants() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let mut input = populated().await;
    let log = tempfile::NamedTempFile::new().unwrap();
    let checkpoint = tempfile::NamedTempFile::new().unwrap();
    input["supergraph"]["objects"][1]["definition"]["workingSets"]["principalSets"] = json!(1);
    input["supergraph"]["objects"][0]["definition"]["accessAudit"] =
        json!({"journal":log.path(),"checkpoint":checkpoint.path()});
    input["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"CachePolicy","version":"v1",
        "definition":{"target":{"model":"Notes"},"ttl":"120s","mode":"always"}}));
    let state = sources::state(&input).unwrap();
    let app = node.publish(state.clone(), &[], 8192);
    let metrics = || {
        let mut out = String::new();
        state.auth_config.write_entitlement_metrics(&mut out);
        state.mcp_catalog.write_result_cache_metrics(&mut out);
        out.lines()
            .filter(|line| line.starts_with("mokeql_entitlement_") || line.contains("result_cache"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    for modern in [false, true] {
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let other = Client {
            app: &app,
            modern,
            jwt: fixture::token_for("other", 2),
        };
        let direct = json!({"name":"query_notes","arguments":create()["arguments"]});
        for _ in 0..2 {
            client.send("tools/call", direct.clone()).await;
        }
        let (headers, _) = client.send("tools/call", direct).await;
        assert_eq!(headers[mokeql_brand::CACHE_HEADER], "hit");
        let before = metrics();
        let start = std::fs::read_to_string(log.path()).unwrap().len();
        let created = client.call("create_working_set", create()).await;
        let uri = &created["result"]["structuredContent"]["uri"];
        let page = client.page(uri).await;
        let next = &page["nextUri"];
        client.page(next).await;
        let full = client.call("create_working_set", create()).await;
        assert!(
            full["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("WORKING_SET_QUOTA")
        );
        other.read(next).await;
        other.call("drop_working_set", json!({"uri":uri})).await;
        client.call("drop_working_set", json!({"uri":uri})).await;
        client.read(next).await;
        let removed = Client {
            app: &app,
            modern,
            jwt: fixture::token_for("removed", 3),
        };
        removed
            .expect_status("resources/read", json!({"uri":next}), 403)
            .await;
        assert_eq!(metrics(), before);
        let lines = std::fs::read_to_string(log.path()).unwrap();
        let audit = &lines[start..];
        for banned in [
            "first-private",
            "second-private",
            "mokeql://",
            "cursor",
            uri.as_str().unwrap(),
            &client.jwt,
        ] {
            assert!(!audit.contains(banned));
        }
        let records: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 10);
        for (entry, expected) in records.iter().zip([
            "create",
            "read",
            "read",
            "create",
            "create_refused",
            "read_refused",
            "drop_refused",
            "drop",
            "read_refused",
            "read_refused",
        ]) {
            assert_eq!(entry["working_set"], expected);
        }
        for (entry, tagged) in records.iter().zip([
            true, true, true, true, true, false, false, true, false, false,
        ]) {
            assert_eq!(
                entry["models"],
                if tagged {
                    json!(["default:Notes"])
                } else {
                    json!([])
                }
            );
        }
        assert!(records[..9].iter().all(|r| r["outcome"] == "fill"));
        assert_eq!(records[9]["outcome"], "denied");
    }
}

#[tokio::test]
async fn idle_expiry_and_publication_invalidate_continuations_in_both_eras() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(7200));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let input = populated().await;
    for modern in [true, false] {
        let state = sources::state(&input).unwrap();
        let app = node.publish(state.clone(), &[], 8192);
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let created = client.call("create_working_set", create()).await;
        let uri = &created["result"]["structuredContent"]["uri"];
        let page = client.page(uri).await;
        let next = &page["nextUri"];
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(899)).await;
        client.page(next).await;
        tokio::time::advance(Duration::from_secs(899)).await;
        client.page(next).await;
        tokio::time::advance(Duration::from_secs(900)).await;
        assert_eq!(client.read(next).await["error"]["code"], -32602);
        tokio::time::resume();
        let created = client.call("create_working_set", create()).await;
        let uri = &created["result"]["structuredContent"]["uri"];
        let page = client.page(uri).await;
        let fresh = node.publish(state, &[], 8192);
        let current = Client {
            app: &fresh,
            modern,
            jwt: fixture::token(1),
        };
        assert_eq!(
            current.read(&page["nextUri"]).await["error"]["code"],
            -32602
        );
        assert_eq!(
            client.call("create_working_set", create()).await["result"]["isError"],
            true
        );
    }
}

#[tokio::test]
async fn only_single_visible_model_reads_can_be_saved() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let mut input = populated().await;
    let notes = json!({"model":{"subgraph":"default","modelName":"Notes","selection":{"id":{"field":{"fieldName":"id"}}}}});
    let compact = |queries: Value| json!({"tool":"query","arguments":{"request":{"version":"v1","queries":queries}}});
    for modern in [true, false] {
        for threshold in [0, 10] {
            input["supergraph"]["objects"][1]["definition"]["compactThreshold"] = json!(threshold);
            let app = node.publish(sources::state(&input).unwrap(), &[], 8192);
            let client = Client {
                app: &app,
                modern,
                jwt: fixture::token(1),
            };
            for forbidden in [
                json!({"tool":"query_articles","arguments":{}}),
                json!({"tool":"create_working_set","arguments":create()}),
                json!({"tool":"write_default__change","arguments":{}}),
                json!({"tool":"call_command","arguments":{}}),
                json!({"tool":"query_notes","arguments":{"limit":1001}}),
                json!({"tool":"query_notes","arguments":{"fields":["no_such_column"]}}),
                compact(json!({"a":notes,"b":notes})),
                json!({"tool":"query_notes","arguments":{},"rows":[]}),
            ] {
                let refusal = client.call("create_working_set", forbidden).await;
                assert_eq!(refusal["result"]["isError"], true, "{refusal}");
            }
            let mut valid = if threshold == 0 {
                compact(json!({"a":notes}))
            } else {
                create()
            };
            for size in [json!(0), json!(1001), json!(null), json!("1"), json!(1.25)] {
                valid["pageSize"] = size;
                let refusal = client.call("create_working_set", valid.clone()).await;
                assert!(
                    refusal["result"]["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .starts_with("WORKING_SET_PAGE_SIZE")
                );
            }
            valid.as_object_mut().unwrap().remove("pageSize");
            let saved = client.call("create_working_set", valid).await;
            let uri = &saved["result"]["structuredContent"]["uri"];
            assert!(uri.is_string(), "{saved}");
            let page = client.page(uri).await;
            assert_eq!(page["rows"].as_array().unwrap().len(), 3);
            assert!(page["nextUri"].is_null());
        }
    }
}

#[tokio::test]
async fn incomplete_policy_or_live_provider_keeps_the_ordinary_route() {
    use fixture::entitlements::SourceKind;
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let mut incomplete = graph();
    incomplete["supergraph"]["objects"][1]["definition"]["workingSets"]
        .as_object_mut()
        .unwrap()
        .remove("memoryThreshold");
    let mut model = sources::model_input(sources::connector().await);
    model["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push(graph()["supergraph"]["objects"][1].clone());
    let mut api = sources::state(&graph()).unwrap();
    assert_eq!(api.auth_config.entitlement_source(), Some(SourceKind::File));
    api.auth_config = sources::api_state(
        &sources::graph(&sources::api_source()),
        sources::api_server().await,
    )
    .auth_config;
    assert_eq!(api.auth_config.entitlement_source(), Some(SourceKind::Api));
    let model = sources::state(&model).unwrap();
    assert_eq!(
        model.auth_config.entitlement_source(),
        Some(SourceKind::Model)
    );
    for state in [
        sources::state(&incomplete).unwrap(),
        model,
        sources::state(&sources::file_input()).unwrap(),
        api,
    ] {
        let ordinary = engine::get_mcp_route(state.clone(), &[], 8192);
        let app = node.publish(state, &[], 8192);
        for modern in [true, false] {
            let client = Client {
                app: &app,
                modern,
                jwt: fixture::token(1),
            };
            let (headers, list) = client.send("tools/list", json!({})).await;
            let (_, denial) = client
                .send(
                    "tools/call",
                    json!({"name":"create_working_set","arguments":create()}),
                )
                .await;
            assert_eq!(denial["error"]["code"], -32602);
            let (expected, base) = Client {
                app: &ordinary,
                ..client
            }
            .send("tools/list", json!({}))
            .await;
            assert_eq!(list, base);
            assert_eq!(headers.get("etag"), expected.get("etag"));
        }
    }
}

#[tokio::test]
async fn store_rejects_live_sources_even_if_the_resolver_offers_direct_reads() {
    use fixture::entitlements::{
        EntitlementResolver, EntitlementStage, Lookup, Resolution, SourceKind,
    };

    struct Permissive;
    impl EntitlementResolver for Permissive {
        fn resolve(&self, _: Lookup<'_>) -> Resolution<'_> {
            Box::pin(async { Ok([("x-mokeql-projects".parse().unwrap(), json!(["7"]))].into()) })
        }

        fn working_sets(&self) -> Option<Box<dyn EntitlementResolver>> {
            Some(Box::new(Self))
        }
    }

    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    for source in [SourceKind::Model, SourceKind::Api, SourceKind::Unknown] {
        for reload in [false, true] {
            let mut node = Node::new(7, &[7], Arc::new(Directory(signal.clone()))).unwrap();
            let mut state = sources::state(&graph()).unwrap();
            if reload {
                let _initial = node.publish(state.clone(), &[], 8192);
            }
            let mut stage = EntitlementStage::new(1, ["x-mokeql-projects"], Permissive).unwrap();
            stage.source = source;
            state.auth_config = fixture::state(&sources::auth(), Some(stage)).auth_config;
            assert!(state.auth_config.working_set_policy().is_some());
            let app = node.publish(state, &[], 8192);
            let client = Client {
                app: &app,
                modern: true,
                jwt: fixture::token(1),
            };
            let (_, list) = client.send("tools/list", json!({})).await;
            assert!(!list.to_string().contains("working_set"), "{list}");
        }
    }
}

#[tokio::test]
async fn revoked_file_grants_fence_pages_and_drop_in_both_eras() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let mut input = populated().await;
    let dir = tempfile::tempdir().unwrap();
    input["supergraph"]["objects"][0]["definition"]["source"]["file"]["path"] =
        json!("grants.json");
    let mut publish = |grants: Value| {
        std::fs::write(dir.path().join("grants.json"), grants.to_string()).unwrap();
        let state = engine::EngineState::from_metadata_at(
            &input.to_string(),
            dir.path(),
            &sources::auth().to_string(),
            &metadata_resolve::configuration::Configuration::default(),
            engine_types::ExposeInternalErrors::Expose,
            mokeql_brand::AUTH_MODE_HEADER.into(),
            1_000_000,
            true,
        )
        .unwrap();
        node.publish(state, &[], 8192)
    };
    for modern in [true, false] {
        let app = publish(json!({"user-7":[{"id":"7"}]}));
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let saved = client.call("create_working_set", create()).await;
        let uri = &saved["result"]["structuredContent"]["uri"];
        let first = client.page(uri).await;
        let after = publish(json!({"user-7":[]}));
        let current = Client {
            app: &after,
            ..client
        };
        for stale in [uri, &first["nextUri"]] {
            assert_eq!(current.read(stale).await["error"]["code"], -32602);
        }
        let dropped = current.call("drop_working_set", json!({"uri":uri})).await;
        assert!(
            dropped["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("WORKING_SET_NOT_FOUND")
        );
        let removed = publish(json!({}));
        let denied = Client {
            app: &removed,
            ..current
        };
        let (_, refusal) = denied
            .expect_status("resources/read", json!({"uri":first["nextUri"]}), 403)
            .await;
        assert_eq!(refusal["error"]["message"], "Entitlement resolution denied");
    }
}

#[tokio::test]
async fn unsupported_spill_never_publishes_or_leaks_a_reservation() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let mut input = populated().await;
    let config = &mut input["supergraph"]["objects"][1]["definition"]["workingSets"];
    config["memoryThreshold"] = json!(2);
    config["maxLeases"] = json!(1);
    config["principalSets"] = json!(1);
    let app = node.publish(sources::state(&input).unwrap(), &[], 8192);
    for modern in [true, false] {
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let reply = client.call("create_working_set", create()).await;
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("WORKING_SET_TEMP_UNSUPPORTED"),
            "{reply}"
        );
        assert!(reply["result"].get("structuredContent").is_none());
    }
}

#[tokio::test]
async fn projection_preserves_raw_numbers_and_quoted_whitespace() {
    let _host = HOST.lock().await;
    let (_live, signal) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let mut node = Node::new(7, &[7], Arc::new(Directory(signal))).unwrap();
    let addr=in_process::serve(Router::new().route("/query",axum::routing::post(||async {
        r#"[{"rows":[{"id":18446744073709551617},{"id": [ 1.2500000000000000001, "a \" b" ]}]}]"#
    }))).await;
    let mut input = graph();
    input["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
        json!(format!("http://{addr}"));
    let app = node.publish(sources::state(&input).unwrap(), &[], 8192);
    for modern in [true, false] {
        let client = Client {
            app: &app,
            modern,
            jwt: fixture::token(1),
        };
        let saved = client.call("create_working_set", create()).await;
        let reply = client
            .read(&saved["result"]["structuredContent"]["uri"])
            .await;
        assert_eq!(
            reply["result"]["contents"][0]["text"],
            r#"{"rows":[{"id":18446744073709551617},{"id":[1.2500000000000000001,"a \" b"]}],"nextUri":null}"#
        );
    }
}
