//! Offline startup and authenticated /mcp requests on the same metadata as the server.
use axum::{body::Body, extract::ConnectInfo, http::Request};
use engine_types::ExposeInternalErrors;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const GRAPH: &str = include_str!("../../jsonapi/tests/static/metadata.json");

fn state(graph: &str, role: &str, config: Value) -> anyhow::Result<engine::EngineState> {
    let mut metadata: Value = serde_json::from_str(graph)?;
    if metadata["supergraph"].is_null() {
        metadata["supergraph"] = json!({"objects":[]});
    }
    metadata["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push({
            let mut object = json!({"kind":"McpConfig","version":"v1"});
            object["definition"] = config;
            object
        });
    let auth = json!({"version":"v3","definition":{"mode":{
        "noAuth":{"role":role,"sessionVariables":{}}
    }}});
    engine::EngineState::from_metadata(
        &metadata.to_string(),
        &auth.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
        ExposeInternalErrors::Censor,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        1024 * 1024,
    )
}

async fn request(state: &engine::EngineState, method: &str, params: Value) -> Value {
    serde_json::from_slice(&response(state, method, params, false).await.1).unwrap()
}

async fn response(
    state: &engine::EngineState,
    method: &str,
    mut params: Value,
    modern: bool,
) -> (Option<axum::http::HeaderValue>, axum::body::Bytes) {
    let mut req = Request::post("/mcp");
    if modern {
        req = req
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method);
        if method == "tools/call" {
            req = req.header("mcp-name", params["name"].as_str().unwrap());
        }
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}
        });
    }
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let req = req
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .extension(ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            1234,
        ))))
        .body(Body::from(body.to_string()))
        .unwrap();
    let reply = engine::get_mcp_route(state.clone(), &[], 1024 * 1024)
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    (
        reply.headers().get("etag").cloned(),
        reply.into_body().collect().await.unwrap().to_bytes(),
    )
}

async fn tools(state: &engine::EngineState) -> Vec<Value> {
    let reply = request(state, "tools/list", json!({})).await;
    reply["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .clone()
}

#[tokio::test]
async fn compact_threshold_selects_progressive_discovery() {
    let state = state(GRAPH, "admin", json!({"compactThreshold":1})).unwrap();
    let list = tools(&state).await;
    assert_eq!(list[0]["name"], "list_models");
}

fn tool<'a>(list: &'a [Value], name: &str) -> &'a Value {
    list.iter()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

#[tokio::test]
async fn row_limits_are_advertised_and_enforced() {
    let state = state(
        GRAPH,
        "admin",
        json!({"limits":{"defaultRowLimit":3,"maxRowLimit":9}}),
    )
    .unwrap();
    let list = tools(&state).await;
    let limit = &tool(&list, "query_articles")["inputSchema"]["properties"]["limit"];
    assert_eq!(limit["default"], 3);
    assert_eq!(limit["maximum"], 9);
    let reply = request(
        &state,
        "tools/call",
        json!({"name":"query_articles","arguments":{"limit":10}}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert!(reply.to_string().contains("maximum of 9"), "{reply}");
}

#[tokio::test]
async fn cuts_metadata_descriptions_by_character() {
    let mut graph: Value = serde_json::from_str(GRAPH).unwrap();
    let articles = graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|o| o["kind"] == "Model" && o["definition"]["name"] == "Articles")
        .unwrap();
    articles["definition"]["description"] = json!("Årticles on file");
    let state = state(
        &graph.to_string(),
        "admin",
        json!({"response":{"maxDescriptionChars":3}}),
    )
    .unwrap();
    assert_eq!(
        tool(&tools(&state).await, "query_articles")["description"],
        "Årt"
    );
}

#[tokio::test]
async fn exposure_filters_models_commands_relationships_and_resources_before_counting() {
    let state = state(
        GRAPH,
        "admin",
        json!({
            "compactThreshold":1,
            "exposure":{"include":["default:Articles","default:Authors","default:get_*"],
                        "exclude":["default:Authors","default:get_article_by_id"]}
        }),
    )
    .unwrap();
    let list = tools(&state).await;
    let articles = tool(&list, "query_articles");
    assert!(!articles.to_string().contains("Authors"));
    assert!(
        articles["inputSchema"]["properties"]
            .get("include")
            .is_none()
    );
    tool(&list, "get_author_by_id");
    for name in ["query_authors", "query_track", "get_article_by_id"] {
        assert!(!list.iter().any(|entry| entry["name"] == name));
        let reply = request(&state, "tools/call", json!({"name":name,"arguments":{}})).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    let reply = request(&state, "resources/read", json!({"uri":"mokeql://schema"})).await;
    let schema = reply["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(
        schema.contains("Articles") && !schema.contains("Authors"),
        "{schema}"
    );
}

#[test]
fn invalid_references_stop_startup_and_name_the_object_and_reference() {
    for (config, reference) in [
        (
            json!({"exposure":{"include":["default:MissingModel"]}}),
            "default:MissingModel",
        ),
        (
            json!({"exposure":{"exclude":["default:missing_command"]}}),
            "default:missing_command",
        ),
        (
            json!({"exposure":{"include":["default:Articles.missingField"]}}),
            "Articles.missingField",
        ),
        (json!({"roles":{"missing_role":{}}}), "missing_role"),
        (
            json!({"roles":{"admin":{"limits":{"defaultRowLimit":0,"maxRowLimit":0}}}}),
            "maxRowLimit",
        ),
        (
            json!({"limits":{"defaultRowLimit":10,"maxRowLimit":9}}),
            "maxRowLimit",
        ),
    ] {
        let error = state(GRAPH, "admin", config)
            .err()
            .expect("startup must fail")
            .to_string();
        assert!(
            error.contains("McpConfig") && error.contains(reference),
            "{error}"
        );
    }
}

const NOTES: &str = include_str!("mokeql_names/metadata.json");

#[tokio::test]
async fn identical_fields_do_not_share_another_roles_limits_or_cards() {
    // Both roles select exactly Notes.id. The editor sorts first in the catalog.
    let config = json!({
        "limits":{"defaultRowLimit":7,"maxRowLimit":10},
        "roles":{"user":{"limits":{"defaultRowLimit":2,"maxRowLimit":4}}}
    });
    for (role, default, max) in [("editor", 7, 10), ("user", 2, 4)] {
        let state = state(NOTES, role, config.clone()).unwrap();
        let list = tools(&state).await;
        let limit = &tool(&list, "query_notes")["inputSchema"]["properties"]["limit"];
        assert_eq!(limit["default"], default, "{role}");
        assert_eq!(limit["maximum"], max, "{role}");
        let card = request(
            &state,
            "resources/read",
            json!({"uri":"mokeql://model/Notes"}),
        )
        .await;
        let text = card["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(
            text.contains(&format!(
                "{default} unless `limit` says otherwise, at most {max}."
            )),
            "{text}"
        );
        let decode = |args: &[u8]| {
            state
                .mcp_catalog
                .decode_call(&open_dds::permissions::Role::new(role), "query_notes", args)
                .unwrap()
        };
        let call = decode(b"{}").unwrap();
        assert_eq!(
            json!(call.request)["queries"]["tool"]["model"]["limit"],
            default
        );
        assert_eq!(decode(br#"{"limit":5}"#).is_ok(), role == "editor");
    }
}

#[tokio::test]
async fn an_earlier_role_cannot_change_another_roles_descriptions_or_exposure() {
    let mut graph: Value = serde_json::from_str(NOTES).unwrap();
    let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
    for object in objects {
        if object["kind"] == "Model" && object["definition"]["name"] == "Notes" {
            object["definition"]["description"] = json!("Shared notes");
        }
    }
    let config = json!({"roles":{
        "editor":{"response":{"maxDescriptionChars":6},"exposure":{"exclude":["default:Articles"]}}
    }});
    for (role, expected) in [("editor", "Shared"), ("user", "Shared notes")] {
        let state = state(&graph.to_string(), role, config.clone()).unwrap();
        let list = tools(&state).await;
        assert_eq!(list.len(), 1);
        assert_eq!(tool(&list, "query_notes")["description"], expected);
        let card = request(
            &state,
            "resources/read",
            json!({"uri":"mokeql://model/Notes"}),
        )
        .await;
        assert_eq!(card.to_string().contains("Shared notes"), role == "user");
    }
}

#[tokio::test]
async fn compact_calls_cannot_reach_excluded_models_or_commands() {
    let state = state(GRAPH,"admin",json!({
        "compactThreshold":0,
        "exposure":{"include":["default:Articles","default:get_latest_article"]},
        "roles":{"admin":{"exposure":{"include":["*"],"exclude":["default:get_latest_article"]}}}
    })).unwrap();
    let list = tools(&state).await;
    assert!(!list.iter().any(|entry| entry["name"] == "call_command"));
    let models = request(
        &state,
        "tools/call",
        json!({"name":"list_models","arguments":{}}),
    )
    .await;
    let text = models["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Articles") && !text.contains("Authors"),
        "{text}"
    );
    let reply = request(
        &state,
        "tools/call",
        json!({"name":"describe_model","arguments":{"model":"Authors"}}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true, "{reply}");
}

#[test]
fn compact_predicates_and_ordering_cannot_cross_an_excluded_relationship() {
    let state = state(
        GRAPH,
        "admin",
        json!({
            "compactThreshold":0, "exposure":{"exclude":["default:Authors"]}
        }),
    )
    .unwrap();
    for mut model in [
        json!({"filter":{"relationship":{"relationship_name":"Author","predicate":{"and":[]}}}}),
        json!({"orderBy":[{"direction":"Asc","operand":{"relationship":{
            "relationshipName":"Author","nested":{"field":{"fieldName":"first_name"}}
        }}}]}),
    ] {
        model["modelName"] = json!("Articles");
        model["subgraph"] = json!("default");
        model["selection"] = json!({"id":{"field":{"fieldName":"article_id"}}});
        let args = json!({"request":{"version":"v1","queries":{"a":{"model":model}}}});
        let result = state.mcp_catalog.decode_call(
            &open_dds::permissions::Role::new("admin"),
            "query",
            args.to_string().as_bytes(),
        );
        let error = result.expect("must refuse before planning").unwrap_err();
        assert!(error.message().contains("Author"), "{error:?}");
    }
}

#[tokio::test]
async fn absent_and_empty_write_lists_keep_v1_bytes_and_validators() {
    for threshold in [0, 100] {
        let v1 = state(GRAPH, "admin", json!({"compactThreshold":threshold})).unwrap();
        for options in [json!({}), json!({"writeProcedures":[]})] {
            let configured = state(
                GRAPH,
                "admin",
                json!({
                    "compactThreshold":threshold,"roles":{"admin":options}
                }),
            )
            .unwrap();
            for modern in [true, false] {
                let baseline = response(&v1, "tools/list", json!({}), modern).await;
                assert_eq!(baseline.0.is_some(), modern);
                assert_eq!(
                    response(&configured, "tools/list", json!({}), modern).await,
                    baseline
                );
            }
        }
    }
}

#[tokio::test]
async fn even_compiled_grants_never_enter_discovery_or_dispatch() {
    use open_dds::permissions::Role;
    use std::sync::Arc;

    let command = "update_article_title_by_id";
    let tool = "write_default__update_article_title_by_id";
    for threshold in [0, 100] {
        let mut engine = state(GRAPH, "admin", json!({"compactThreshold":threshold})).unwrap();
        let before = response(&engine, "tools/list", json!({}), true).await;
        let mut previous = before.0;
        // Exercise the catalog independently of connector eligibility.
        for (model, destructive) in [("Articles", true), ("Authors", true), ("Authors", false)] {
            let metadata = &engine.resolved_metadata;
            let grant = mcp::WriteGrant {
                command: metadata
                    .commands
                    .keys()
                    .find(|k| k.name.as_str() == command)
                    .unwrap()
                    .clone(),
                touches: [metadata
                    .models
                    .keys()
                    .find(|k| k.name.as_str() == model)
                    .unwrap()
                    .clone()]
                .into(),
                destructive,
            };
            assert_eq!(grant.tool_name().unwrap(), tool);
            let mut settings = mcp::McpSettings {
                compact_threshold: threshold,
                ..Default::default()
            };
            settings
                .write_procedures
                .insert(tool.into(), Arc::new(grant));
            let roles = [(Role::new("admin"), settings)].into();
            engine.mcp_catalog = Arc::new(
                mcp::Catalog::with_role_settings(metadata, &mcp::McpSettings::default(), &roles).0,
            );
            let (etag, body) = response(&engine, "tools/list", json!({}), true).await;
            assert_eq!(body, before.1);
            assert_ne!(etag, previous);
            previous = etag;
            assert!(!std::str::from_utf8(&body).unwrap().contains(command));
            for modern in [true, false] {
                let call = async |params| {
                    let (_, body) = response(&engine, "tools/call", params, modern).await;
                    serde_json::from_slice::<Value>(&body).unwrap()
                };
                for name in [tool, command] {
                    let denied = call(json!({"name":name,"arguments":{}})).await;
                    assert_eq!(denied["error"]["code"], -32602, "{denied}");
                    assert_eq!(denied["error"]["message"], "Unknown tool", "{denied}");
                }
                if threshold == 0 {
                    let denied =
                        call(json!({"name":"call_command","arguments":{"command":command}})).await;
                    assert_eq!(denied["result"]["isError"], true, "{denied}");
                    assert!(denied.to_string().contains("unknown command"), "{denied}");
                }
            }
        }
    }
}
