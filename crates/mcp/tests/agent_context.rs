//! Role-filtered discovery and calls through the shared handler.
use bytes::Bytes;
use engine::EngineState;
use http::{HeaderMap, HeaderValue};
use http_body_util::BodyExt;
use mcp::EngineContext;
use open_dds::permissions::Role;
use serde_json::{Value, json};

fn build(mut graph: Value, objects: Vec<Value>, config: Value) -> EngineState {
    graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .extend(objects);
    let mut config_object = json!({"kind":"McpConfig","version":"v1"});
    config_object["definition"] = config;
    graph["supergraph"] = json!({"objects":[config_object]});
    EngineState::from_metadata(
        &graph.to_string(),
        r#"{"version":"v3","definition":{"mode":{"noAuth":{"role":"user","sessionVariables":{}}}}}"#,
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Censor,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        1024*1024
    ).unwrap()
}

fn session(name: &str) -> Value {
    json!({"role":name,"variables":{(mokeql_brand::ROLE_SESSION_VARIABLE):{"Parsed":name}}})
}

struct Client<'a> {
    state: &'a EngineState,
    role: &'a str,
    modern: bool,
}

impl Client<'_> {
    async fn send(&self, method: &str, mut params: Value) -> (Value, Option<HeaderValue>) {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if self.modern {
            headers.insert(
                "mcp-protocol-version",
                HeaderValue::from_static("2026-07-28"),
            );
            headers.insert("mcp-method", method.parse().unwrap());
            if let Some(name) = params.get("uri").or_else(|| params.get("name")) {
                headers.insert("mcp-name", name.as_str().unwrap().parse().unwrap());
            }
            params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
        }
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let response = mcp::handle(
            &self.state.mcp_catalog,
            EngineContext {
                metadata: &self.state.resolved_metadata,
                http_context: &self.state.http_context,
                expose_internal_errors: self.state.expose_internal_errors,
            },
            &serde_json::from_value(session(self.role)).unwrap(),
            &headers,
            Bytes::from(body.to_string()),
        )
        .await;
        let etag = response.headers().get("etag").cloned();
        let len = response.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(len, bytes.len());
        (serde_json::from_slice(&bytes).unwrap(), etag)
    }

    async fn call(&self, name: &str, args: Value) -> Value {
        self.send("tools/call", json!({"name":name,"arguments":args}))
            .await
            .0
    }

    async fn read(&self, uri: &str) -> (Value, Option<HeaderValue>) {
        self.send("resources/read", json!({"uri":uri})).await
    }
}

fn notes(privileged: &str, compact: bool, secret: &str) -> EngineState {
    let mut graph: Value = serde_json::from_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    for object in graph["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if object["kind"] == "ModelPermissions" && object["definition"]["modelName"] == "Articles" {
            object["definition"]["permissions"][0]["role"] = json!(privileged);
        }
    }
    build(
        graph,
        vec![
            json!({"kind":"AgentContext","version":"v1","definition":{
                "target":{"model":"Notes"},"summary":"Shared *notes*","whenNotToUse":"See Articles",
                "fields":{"id":{"meaning":"Entry | number"}},
                "outsideDocs":[{"title":secret,"url":"https://example.org/private_user~guide*#limits","scope":[{"model":"Articles"}]}]
            }}),
            json!({"kind":"Glossary","version":"v1","definition":{"name":"writing","terms":[
                {"term":"Entry","definition":"A note","relatesTo":[{"model":"Notes","field":"id"}]},
                {"term":secret,"definition":"Related publication","relatesTo":[{"model":"Notes"},{"model":"Articles"}]}
            ]}}),
            json!({"kind":"Glossary","version":"v1","definition":{"name":"publishing","terms":[
                {"term":"Publication","definition":secret,"relatesTo":[{"model":"Articles"}]}
            ]}}),
        ],
        json!({"compactThreshold":if compact{0}else{25}}),
    )
}

#[tokio::test]
async fn discovery_and_reads_follow_link_visibility_in_either_build_order() {
    for compact in [false, true] {
        for privileged in ["editor", "user"] {
            let state = notes(privileged, compact, "Byline");
            for modern in [true, false] {
                for role in ["editor", "user", "unknown"] {
                    let client = Client {
                        state: &state,
                        role,
                        modern,
                    };
                    let allowed = role == privileged;
                    let (list, _) = client.send("resources/list", json!({})).await;
                    let templates = client.send("resources/templates/list", json!({})).await.0;
                    let tools = client.send("tools/list", json!({})).await.0;
                    let entries = list["result"]["resources"].as_array().unwrap();
                    assert_eq!(list.to_string().contains("publishing"), allowed);
                    let guessed = client.read("mokeql://glossary/publishing").await;
                    if !allowed {
                        assert_eq!(guessed, client.read("mokeql://glossary/absent").await);
                        assert_eq!(guessed.0["error"]["code"], -32602);
                        assert!(!tools.to_string().contains("Articles"));
                    }
                    if role == "unknown" {
                        assert!(entries.is_empty());
                        assert_eq!(templates["result"]["resourceTemplates"], json!([]));
                        assert_eq!(tools["result"]["tools"], json!([]));
                        continue;
                    }
                    for uri in ["mokeql://context/Notes", "mokeql://glossary/writing"] {
                        assert!(entries.iter().any(|e| e["uri"] == uri), "{list}");
                    }
                    for template in ["mokeql://context/{model}", "mokeql://glossary/{name}"] {
                        assert!(templates.to_string().contains(template));
                    }
                    for entry in entries {
                        let uri = entry["uri"].as_str().unwrap();
                        let (read, etag) = client.read(uri).await;
                        let result = &read["result"];
                        let text = result["contents"][0]["text"].as_str().unwrap();
                        if modern {
                            assert_eq!(entry["size"], text.len());
                            assert_eq!(result["cacheScope"], "private");
                            assert_eq!(result["ttlMs"], 60_000);
                            assert!(etag.is_some());
                        } else {
                            assert!(result.get("ttlMs").is_none());
                        }
                        if !allowed {
                            for hidden in ["Articles", "private", "Byline", "Publication"] {
                                assert!(!text.contains(hidden), "{text}");
                            }
                        }
                        if uri.ends_with("/Notes") {
                            assert!(
                                text.contains(r"Shared \*notes\*")
                                    && text.contains(r"Entry \| number"),
                                "{text}"
                            );
                            assert_eq!(text.contains("Byline"), allowed, "{text}");
                            assert_eq!(
                                text.contains("https://example.org/private_user~guide*#limits"),
                                allowed,
                                "{text}"
                            );
                        }
                        if uri == "mokeql://model/Notes" {
                            assert!(text.contains("Entry") && text.contains("A note"));
                            if compact {
                                let card = client
                                    .call("describe_model", json!({"model":"Notes"}))
                                    .await;
                                assert_eq!(card["result"]["content"][0]["text"], text);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn compose(base: &str, connector: &str) -> Value {
    let mut graph: Value = serde_json::from_str(base).unwrap();
    let other: Value = serde_json::from_str(connector).unwrap();
    graph["subgraphs"]
        .as_array_mut()
        .unwrap()
        .extend_from_slice(other["subgraphs"].as_array().unwrap());
    graph
}

fn cinema(compact: bool) -> EngineState {
    let graph = compose(
        include_str!("../../engine/tests/mcp_aggregates/actors.json"),
        include_str!("../../engine/tests/execute/common_metadata/custom_connector_v02_schema.json"),
    );
    let guide = include_str!("../../../docs/metadata/agent-context-glossary.md");
    let example = serde_json::from_str(
        guide
            .split_once("```json")
            .unwrap()
            .1
            .split_once("```")
            .unwrap()
            .0,
    )
    .unwrap();
    build(
        graph,
        example,
        json!({"compactThreshold":if compact{0}else{25},"roles":{"user":{"limits":{"defaultRowLimit":3,"maxRowLimit":5}}}}),
    )
}

#[tokio::test]
async fn effective_limits_and_root_filters_reach_the_planner() {
    let state = cinema(false);
    for (name, default, max) in [("admin", 20, 20), ("user", 3, 5)] {
        let client = Client {
            state: &state,
            role: name,
            modern: true,
        };
        let list = client.send("tools/list", json!({})).await.0;
        let tools = list["result"]["tools"].as_array().unwrap();
        let query = tools.iter().find(|t| t["name"] == "query_actors").unwrap();
        let limit = &query["inputSchema"]["properties"]["limit"];
        assert_eq!(limit["default"], default);
        assert_eq!(limit["maximum"], max);
        let role = Role::new(name);
        let decode = |tool: &str, args: Value| {
            state
                .mcp_catalog
                .decode_call(&role, tool, args.to_string().as_bytes())
                .unwrap()
        };
        for tool in ["query_actors", "aggregate_actors"] {
            for args in [
                json!({}),
                json!({"where":{"_or":[{"movie_id":{"_eq":1}}]}}),
                json!({"where":{"_not":{"movie_id":{"_eq":1}}}}),
            ] {
                assert!(
                    decode(tool, args)
                        .unwrap_err()
                        .message()
                        .contains("movie_id")
                );
            }
            let mut args = json!({"where":{"_and":[{"_and":[{"movie_id":{"_eq":1}}]}]}});
            let call = decode(tool, args.clone()).unwrap();
            plan::plan_query_request(
                &call.request,
                &state.resolved_metadata,
                &serde_json::from_value(session(name)).unwrap(),
                &HeaderMap::new(),
            )
            .unwrap();
            let target = &json!(call.request)["queries"]["tool"];
            if tool == "query_actors" {
                assert_eq!(target["model"]["limit"], default);
            } else {
                assert!(target["modelAggregate"]["limit"].is_null());
                args["group_by"] = json!(["movie_id"]);
                let groups = decode(tool, args.clone()).unwrap();
                assert_eq!(
                    json!(groups.request)["queries"]["tool"]["modelGroups"]["dimensions"]["limit"],
                    default
                );
            }
            args["limit"] = json!(max + 1);
            assert!(
                decode(tool, args)
                    .unwrap_err()
                    .message()
                    .contains("maximum")
            );
        }
    }
}

#[tokio::test]
async fn filtered_descriptions_drive_tools_and_compact_summaries() {
    for compact in [false, true] {
        let state = cinema(compact);
        for role in ["admin", "user"] {
            let client = Client {
                state: &state,
                role,
                modern: true,
            };
            let card = client.read("mokeql://model/Actors").await.0.to_string();
            assert_eq!(card.contains("Credited spelling"), role == "admin");
            assert_eq!(card.contains("Billing"), role == "admin");
            assert!(card.contains("Credits") && card.contains("movie_id"));
            if compact {
                let models = client.call("list_models", json!({})).await;
                assert!(models.to_string().contains("One credit"), "{models}");
                let listing = client.send("tools/list", json!({})).await.0;
                let query = listing["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|t| t["name"] == "query")
                    .unwrap();
                let help = query["description"].as_str().unwrap();
                for part in [
                    "Example:",
                    "modelAggregate",
                    "call_command",
                    "aggregates",
                    "required root filters",
                ] {
                    assert!(help.contains(part), "{help}");
                }
            } else {
                let list = client.send("tools/list", json!({})).await.0;
                let tools = list["result"]["tools"].as_array().unwrap();
                for tool in tools {
                    assert!(
                        tool["description"].as_str().unwrap().contains("One credit"),
                        "{tool}"
                    );
                    let properties = &tool["inputSchema"]["properties"];
                    assert!(
                        properties["where"]["description"]
                            .as_str()
                            .unwrap()
                            .contains("movie_id")
                    );
                    assert_eq!(
                        properties.to_string().contains("Credited spelling"),
                        role == "admin" && tool["name"] == "query_actors"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn invisible_bytes_cannot_affect_sizes_or_etags() {
    let a = notes("editor", false, "Byline");
    let b = notes("editor", false, "A longer private term");
    let first = Client {
        state: &a,
        role: "user",
        modern: true,
    };
    let second = Client {
        state: &b,
        role: "user",
        modern: true,
    };
    for method in ["tools/list", "resources/list", "resources/templates/list"] {
        assert_eq!(
            first.send(method, json!({})).await,
            second.send(method, json!({})).await
        );
    }
    for uri in [
        "mokeql://model/Notes",
        "mokeql://context/Notes",
        "mokeql://glossary/writing",
        "mokeql://schema",
    ] {
        assert_eq!(first.read(uri).await, second.read(uri).await);
    }
}

#[tokio::test]
async fn compact_checks_each_alias_and_never_counts_a_disjunction() {
    let state = cinema(true);
    let comparison = json!({"comparison":{"operand":{"field":{"fieldName":"movie_id"}},"operator":"_eq","argument":{"literal":1}}});
    let good = json!({"model":{"subgraph":"default","modelName":"Actors","filter":{"and":[{"and":[comparison]}]},"selection":{"id":{"field":{"fieldName":"id"}}}}});
    for modern in [false, true] {
        let client = Client {
            state: &state,
            role: "admin",
            modern,
        };
        for kind in ["model", "modelAggregate", "modelGroups"] {
            let mut root = json!({"subgraph":"default","modelName":"Actors","selection":{"n":{"function":{"count":{}}}}});
            if kind == "model" {
                root["selection"] = good["model"]["selection"].clone();
            }
            if kind == "modelGroups" {
                root["dimensions"] = json!({"dimensions":{"movie":{"field":{"column":{"field":{"fieldName":"movie_id"}}}}}});
            }
            for filter in [
                json!({"or":[comparison]}),
                json!({"not":comparison}),
                json!({"and":[]}),
            ] {
                root["filter"] = filter;
                let args = json!({"request":{"version":"v1","queries":{"first":good,"second":{(kind):root}}}});
                let reply = client.call("query", args).await;
                let message = reply["result"]["content"][0]["text"].as_str().unwrap();
                assert!(
                    message.contains("second") && message.contains("movie_id"),
                    "{reply}"
                );
            }
            root["filter"] = comparison.clone();
            if kind == "modelGroups" {
                root["dimensions"]["limit"] = json!(21);
            } else {
                root["limit"] = json!(21);
            }
            let reply = client
                .call(
                    "query",
                    json!({"request":{"version":"v1","queries":{"second":{(kind):root}}}}),
                )
                .await;
            assert!(reply.to_string().contains("maximum of 20"), "{reply}");
        }
    }
}

#[tokio::test]
async fn arrays_use_target_bounds_but_only_roots_need_filters() {
    let graph = compose(
        include_str!(
            "../../engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json"
        ),
        include_str!(
            "../../engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json"
        ),
    );
    let context = json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Albums"},"guardrails":{"maxRows":2,"requiredFilters":["ArtistId"]}}});
    let state = build(graph.clone(), vec![context.clone()], json!({}));
    let role = Role::new("admin");
    let decode = |tool: &str, args: Value| {
        state
            .mcp_catalog
            .decode_call(&role, tool, args.to_string().as_bytes())
            .unwrap()
    };
    for (tool, args) in [
        ("query_albums", json!({"artist_id":1})),
        ("get_albums_by_album_id", json!({"album_id":1})),
        ("query_artist", json!({"include":{"Albums":{}}})),
    ] {
        let call = decode(tool, args).unwrap();
        plan::plan_query_request(
            &call.request,
            &state.resolved_metadata,
            &serde_json::from_value(session("admin")).unwrap(),
            &HeaderMap::new(),
        )
        .unwrap();
        if tool == "query_artist" {
            assert_eq!(
                json!(call.request)["queries"]["tool"]["model"]["selection"]["Albums"]["relationship"]
                    ["limit"],
                2
            );
        }
    }
    assert!(
        decode("query_artist", json!({"include":{"Albums":{"limit":3}}}))
            .unwrap_err()
            .message()
            .contains("maximum of 2")
    );
    let state = build(graph, vec![context], json!({"compactThreshold":0}));
    let client = Client {
        state: &state,
        role: "admin",
        modern: true,
    };
    let reply=client.call("query",json!({"request":{"version":"v1","queries":{"a":{"model":{"subgraph":"default","modelName":"Artist","selection":{"albums":{"relationship":{"relationshipName":"Albums","limit":3,"selection":{"id":{"field":{"fieldName":"AlbumId"}}}}}}}}}}})).await;
    assert!(reply.to_string().contains("maximum of 2"), "{reply}");
}

#[tokio::test]
async fn warm_decodes_never_borrow_a_more_permissive_roles_maximum() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/query",
        axum::routing::post(|| async { axum::Json(json!([{"rows":[{"id":"one"}]}])) }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    for restricted in ["editor", "user"] {
        let mut graph: Value = serde_json::from_str(include_str!(
            "../../engine/tests/mokeql_names/metadata.json"
        ))
        .unwrap();
        graph["subgraphs"][0]["objects"][0]["definition"]["url"]["singleUrl"]["value"] =
            json!(format!("http://{address}"));
        let state = build(
            graph,
            vec![
                json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Notes"},"guardrails":{"maxRows":4}}}),
            ],
            json!({"roles":{(restricted):{"limits":{"defaultRowLimit":1,"maxRowLimit":1}}}}),
        );
        let allowed = if restricted == "editor" {
            "user"
        } else {
            "editor"
        };
        for modern in [false, true] {
            for role in [allowed, allowed, restricted] {
                let client = Client {
                    state: &state,
                    role,
                    modern,
                };
                let reply = client.call("query_notes", json!({"limit":2})).await;
                if role == restricted {
                    assert!(reply.to_string().contains("maximum of 1"), "{reply}");
                } else {
                    assert_eq!(
                        reply["result"]["structuredContent"]["rows"][0]["id"], "one",
                        "{reply}"
                    );
                }
            }
        }
        if tier1_cache::ENABLED {
            assert_eq!(
                mcp::decoded_call_entries(&state.mcp_catalog, &Role::new(allowed)),
                1
            );
        }
    }
    server.abort();
}

#[tokio::test]
async fn exposure_removes_linked_prose_and_command_scoped_documents() {
    for compact in [false, true] {
        for allow in [false, true] {
            let graph =
                serde_json::from_str(include_str!("../../jsonapi/tests/static/metadata.json"))
                    .unwrap();
            let docs = json!([{"title":"Contributor manual","url":"https://example.org/byline","scope":[{"command":"get_article_by_id"},{"type":"Author"},{"relationship":{"sourceType":"Article","name":"Author"}}]}]);
            let contexts = vec![
                json!({"kind":"AgentContext","version":"v1","definition":{"target":{"type":"commandArticle"},"fields":{"title":{"meaning":"Story *headline*"}}}}),
                json!({"kind":"AgentContext","version":"v1","definition":{"target":{"type":"Article"},"summary":"Published stories","outsideDocs":docs}}),
                json!({"kind":"AgentContext","version":"v1","definition":{"target":{"relationship":{"sourceType":"Article","name":"Author"}},"summary":"Credited writer"}}),
                json!({"kind":"AgentContext","version":"v1","definition":{"target":{"command":"get_article_by_id"},"summary":"Find a story","arguments":{"article_id":"Story number"}}}),
                json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Articles"},"whenToUse":"See get_article_by_id and Authors"}}),
            ];
            let mut include = vec!["default:Articles"];
            if allow {
                include.extend(["default:Authors", "default:get_article_by_id"]);
            }
            let state = build(
                graph,
                contexts,
                json!({"compactThreshold":if compact{0}else{25},"exposure":{"include":include}}),
            );
            let client = Client {
                state: &state,
                role: "admin",
                modern: true,
            };
            let card = client.read("mokeql://model/Articles").await.0;
            let text = card["result"]["contents"][0]["text"].as_str().unwrap();
            assert!(text.contains("Published stories"));
            for needle in ["Contributor manual", "Credited writer", "Authors"] {
                assert_eq!(text.contains(needle), allow, "{text}");
            }
            let tools = if compact {
                client.call("list_models", json!({})).await
            } else {
                client.send("tools/list", json!({})).await.0
            };
            if compact {
                let summary = tools["result"]["content"][0]["text"].as_str().unwrap();
                assert_eq!(summary.contains(r"Story \*headline\*"), allow, "{summary}");
            } else {
                assert_eq!(tools.to_string().contains("Credited writer"), allow);
            }
            for needle in ["Find a story", "Story number"] {
                assert_eq!(tools.to_string().contains(needle), allow, "{tools}");
            }
        }
    }
}

#[tokio::test]
async fn a_visible_column_elsewhere_cannot_make_hidden_prose_public() {
    let mut graph = compose(
        include_str!(
            "../../engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json"
        ),
        include_str!(
            "../../engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json"
        ),
    );
    for object in graph["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        let def = &mut object["definition"];
        if def["typeName"] == "Artist" && def["permissions"].is_array() {
            for permission in def["permissions"].as_array_mut().unwrap() {
                if permission["role"] == "user" {
                    permission["output"]["allowedFields"] = json!(["ArtistId"]);
                }
            }
        }
        if def["name"] == "Album" && def["fields"].is_array() {
            def["fields"][0]["description"] = json!("Catalog | number");
        }
        if def["name"] == "Albums" {
            def["description"] = json!("[credits](https://example.org)");
        }
    }
    let state = build(
        graph,
        vec![
            json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Albums"},"summary":"Record releases","businessRules":["Use Artist.Name to sort"]}}),
        ],
        json!({}),
    );
    for role in ["user", "admin"] {
        let client = Client {
            state: &state,
            role,
            modern: true,
        };
        let card = client.read("mokeql://model/Albums").await.0;
        let text = card["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(text.contains("Artist.Name"), role == "admin", "{text}");
        assert!(text.contains("[credits](https://example.org)"), "{text}");
        assert!(text.contains(r"Catalog \| number"), "{text}");
    }
}

#[tokio::test]
async fn hidden_only_metadata_is_indistinguishable_from_absent() {
    let mut graph: Value = serde_json::from_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    let notes = graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|o| o["kind"] == "Model" && o["definition"]["name"] == "Notes")
        .unwrap();
    notes["definition"]["description"] = json!("See Articles");
    let hidden = json!({"kind":"Glossary","version":"v1","definition":{"name":"unlisted","terms":[{"term":"Private","definition":"Hidden","relatesTo":[{"model":"Articles"}]}]}});
    for threshold in [0, 25] {
        let config = json!({"compactThreshold":threshold});
        let a = build(graph.clone(), vec![], config.clone());
        let b = build(graph.clone(), vec![hidden.clone()], config);
        let first = Client {
            state: &a,
            role: "user",
            modern: true,
        };
        let second = Client {
            state: &b,
            role: "user",
            modern: true,
        };
        let listing = if threshold == 0 {
            second.call("list_models", json!({})).await
        } else {
            second.send("tools/list", json!({})).await.0
        };
        assert!(listing.to_string().contains("See Articles"), "{listing}");
        for method in ["tools/list", "resources/list", "resources/templates/list"] {
            assert!(
                !second
                    .send(method, json!({}))
                    .await
                    .0
                    .to_string()
                    .contains("unlisted")
            );
            assert_eq!(
                first.send(method, json!({})).await,
                second.send(method, json!({})).await
            );
        }
        assert!(
            second
                .read("mokeql://model/Notes")
                .await
                .0
                .to_string()
                .contains("See Articles")
        );
        assert_eq!(
            first.read("mokeql://model/Notes").await,
            second.read("mokeql://model/Notes").await
        );
    }
}

#[test]
fn clipping_a_visible_glossary_definition_warns() {
    let graph = open_dds::Metadata::from_json_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    let (metadata, _) = metadata_resolve::resolve(
        graph,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    let mut settings = mcp::McpSettings::default();
    std::sync::Arc::make_mut(&mut settings.context).add_term(
        "writing",
        "Entry".into(),
        "é".repeat(settings.max_description_chars + 1),
        vec![],
    );
    let (_, warnings) = mcp::Catalog::new(&metadata, &settings);
    assert!(warnings.iter().any(|w| matches!(w, mcp::Warning::ResourceDescriptionCut {resource,..} if resource=="mokeql://glossary/writing")));
}

#[test]
fn a_combined_summary_warns_even_when_its_parts_fit() {
    let mut graph: Value = serde_json::from_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    let notes = graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|o| o["kind"] == "Model" && o["definition"]["name"] == "Notes")
        .unwrap();
    notes["definition"]["description"] = json!("Public text");
    let graph = open_dds::Metadata::from_json_str(&graph.to_string()).unwrap();
    let (metadata, _) = metadata_resolve::resolve(
        graph,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    let mut settings = mcp::McpSettings {
        tool_mode: mcp::ToolMode::Compact,
        max_description_chars: 15,
        ..Default::default()
    };
    let name = metadata
        .models
        .keys()
        .find(|n| n.name.as_str() == "Notes")
        .unwrap();
    std::sync::Arc::make_mut(&mut settings.context)
        .models
        .entry(name.clone())
        .or_default()
        .summary = Some("Brief text".into());
    let (_, warnings) = mcp::Catalog::new(&metadata, &settings);
    assert!(warnings.iter().any(|w| matches!(w, mcp::Warning::ResourceDescriptionCut {resource, what} if resource=="mokeql://model/Notes" && what=="summary")), "{warnings:?}");
}

#[tokio::test]
async fn compact_function_summary_trims_before_applying_the_cap() {
    let mut graph: Value =
        serde_json::from_str(include_str!("../../jsonapi/tests/static/metadata.json")).unwrap();
    let command = graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|o| o["kind"] == "Command" && o["definition"]["name"] == "get_article_by_id")
        .unwrap();
    command["definition"]["description"] = json!("  Hello world");
    let state = build(
        graph,
        vec![],
        json!({"compactThreshold":0,"response":{"maxDescriptionChars":5}}),
    );
    let client = Client {
        state: &state,
        role: "admin",
        modern: true,
    };
    let models = client.call("list_models", json!({})).await;
    assert!(
        models["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(": Hello\n"),
        "{models}"
    );
}

#[test]
fn withheld_context_warns_per_text_without_echoing_the_hidden_name() {
    let graph = open_dds::Metadata::from_json_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    let (metadata, _) = metadata_resolve::resolve(
        graph,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    let name = metadata
        .models
        .keys()
        .find(|n| n.name.as_str() == "Notes")
        .unwrap();
    let mut settings = mcp::McpSettings::default();
    let context = std::sync::Arc::make_mut(&mut settings.context);
    let guidance = context.models.entry(name.clone()).or_default();
    guidance.summary = Some("See Articles".into());
    guidance.business_rules = vec!["Count ARTICLES".into(), "Read articles".into()];
    context.add_term("writing", "Entry".into(), "See Articles".into(), vec![]);
    let (_, warnings) = mcp::Catalog::new(&metadata, &settings);
    assert_eq!(warnings.len(), 4, "{warnings:?}");
    for warning in warnings {
        let text = warning.to_string();
        assert!(
            text.contains("role user")
                && text.contains("withheld")
                && !text.to_ascii_lowercase().contains("articles"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn an_unattached_type_does_not_reserve_ordinary_words() {
    let graph = serde_json::from_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    let state = build(
        graph,
        vec![
            json!({"kind":"ObjectType","version":"v1","definition":{"name":"Receipt","fields":[{"name":"status","type":"String"}]}}),
            json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Notes"},"summary":"Check receipt status"}}),
        ],
        json!({}),
    );
    let client = Client {
        state: &state,
        role: "user",
        modern: true,
    };
    let card = client.read("mokeql://model/Notes").await.0;
    assert!(card.to_string().contains("Check receipt status"), "{card}");
}
