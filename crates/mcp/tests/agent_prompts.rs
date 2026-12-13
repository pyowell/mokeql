//! AgentPrompt v1 through engine startup and both MCP transports.
use engine::EngineState;
use http::{HeaderMap, HeaderValue, StatusCode};
use mcp::EngineContext;
use serde_json::{Value, json};

fn graph(prompts: &[Value]) -> Value {
    let mut graph: Value = serde_json::from_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap();
    // Both roles get exactly the same tools, even with an explicit override.
    graph["supergraph"] = json!({"objects":[{"kind":"McpConfig","version":"v1","definition":{
        "exposure":{"exclude":["default:Articles"]},"roles":{"editor":{}}
    }}]});
    graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .extend(prompts.iter().map(
            |definition| json!({"kind":"AgentPrompt","version":"v1","definition":definition}),
        ));
    graph
}

fn load(graph: &Value) -> Result<EngineState, String> {
    EngineState::from_metadata(
        &graph.to_string(),
        r#"{"version":"v3","definition":{"mode":{"noAuth":{"role":"user","sessionVariables":{}}}}}"#,
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Censor,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        1024 * 1024,
    )
    .map_err(|error| error.to_string())
}

fn report() -> Value {
    json!({
        "name":"report",
        "description":"Write the weekly report.",
        "arguments":[{"name":"week","type":"string","required":true}],
        "template":"Report for {{week}}.",
        "permissions":{"roles":["editor"]}
    })
}

#[test]
fn a_subgraph_prompt_resolves_at_startup() {
    load(&graph(&[report()])).unwrap();
}

fn rejected(graph: &Value, details: &[&str]) {
    let error = load(graph).err().expect("startup must fail");
    for detail in ["AgentPrompt", "objects[", "definition"]
        .iter()
        .chain(details)
    {
        assert!(error.contains(detail), "missing {detail:?} in {error}");
    }
}

#[test]
fn permissions_only_name_existing_roles() {
    for (roles, detail) in [
        (json!(["editor", "ghost"]), "ghost"),
        (json!(["user", "user"]), "duplicate"),
        (json!([]), "empty"),
    ] {
        let mut prompt = report();
        prompt["permissions"]["roles"] = roles;
        rejected(&graph(&[prompt]), &["report", "permissions.roles", detail]);
    }
}

#[test]
fn prompt_names_are_unambiguous_across_subgraphs_and_safe_as_path_segments() {
    for invalid in [
        "", ".", "..", "../other", "a/b", "a%2Fb", "a?b", "a#b", "a\\b", "a b",
    ] {
        let mut prompt = report();
        prompt["name"] = json!(invalid);
        rejected(&graph(&[prompt]), &["name", "invalid"]);
    }
    rejected(&graph(&[report(), report()]), &["report", "duplicate"]);
    let mut other = report();
    other["name"] = json!("Report");
    other["permissions"]["roles"] = json!(["user"]);
    let mut multiple = graph(&[report()]);
    multiple["subgraphs"].as_array_mut().unwrap().push(json!({
        "name":"other", "objects":[{"kind":"AgentPrompt","version":"v1","definition":other}]
    }));
    rejected(&multiple, &["Report", "ambiguous", "subgraphs[1]"]);
}

#[test]
fn declarations_require_distinct_identifiers_and_supported_types() {
    for (name, kind, detail) in [
        ("week", "Date", "Date"),
        ("week", "object", "object"),
        ("9week", "string", "identifier"),
        ("n-m", "string", "identifier"),
        ("λ", "number", "identifier"),
    ] {
        let mut prompt = report();
        prompt["arguments"][0]["name"] = json!(name);
        prompt["arguments"][0]["type"] = json!(kind);
        rejected(&graph(&[prompt]), &["report", "arguments[0]", name, detail]);
    }
    let mut repeated = report();
    let first = repeated["arguments"][0].clone();
    repeated["arguments"].as_array_mut().unwrap().push(first);
    rejected(&graph(&[repeated]), &["arguments[1]", "week", "duplicate"]);
}

#[test]
fn every_placeholder_and_declaration_must_match_at_load() {
    for (template, detail) in [
        ("{{other}}", "other"),
        ("{{week", "unclosed"),
        ("{{}}", "identifier"),
        ("{{ week }}", "identifier"),
        ("{{week | upper}}", "identifier"),
        ("{{#if week}}", "identifier"),
        ("{{>week}}", "identifier"),
        ("{{{week}}}", "identifier"),
        ("{{{{week}}", "unused"),
        ("nothing here", "unused"),
    ] {
        let mut prompt = report();
        prompt["template"] = json!(template);
        prompt["arguments"][0]["required"] = json!(false);
        rejected(&graph(&[prompt]), &["report", "template", detail]);
    }
    let mut valid = report();
    valid["template"] = json!("{{{{week}} {{week}} + {{week}}");
    load(&graph(&[valid])).unwrap();
}

#[test]
fn a_malformed_argument_cannot_turn_into_an_optional_skill() {
    for invalid in [
        json!(["week", "string", false]),
        json!({"name":"week","type":"string","required":false,"extra":0}),
        json!({"name":"week","type":"string","required":null}),
        json!({"name":"week","type":"string"}),
    ] {
        let mut prompt = report();
        prompt["arguments"][0] = invalid;
        rejected(&graph(&[prompt]), &["arguments[0]"]);
    }
}

#[test]
fn prompt_metadata_has_finite_limits_before_any_role_is_built() {
    let mut prompt = report();
    prompt["template"] = json!("é".repeat(32_768) + "{{week}}");
    rejected(&graph(&[prompt]), &["template", "65536"]);
    let mut prompt = report();
    prompt["arguments"] = Value::Array(
        (0..65)
            .map(|i| json!({"name":format!("v{i}"),"type":"string","required":false}))
            .collect(),
    );
    rejected(&graph(&[prompt]), &["arguments", "64"]);
    for desc in ["  ".to_owned(), "x".repeat(1025)] {
        let mut prompt = report();
        prompt["description"] = json!(desc);
        rejected(&graph(&[prompt]), &["description"]);
    }
}

struct Client<'a> {
    state: &'a EngineState,
    role: &'a str,
    modern: bool,
}

#[derive(Debug, PartialEq)]
struct Reply {
    status: StatusCode,
    etag: Option<HeaderValue>,
    cache_control: Option<HeaderValue>,
    body: Value,
}

impl Client<'_> {
    fn engine(&self) -> EngineContext<'_> {
        EngineContext {
            metadata: &self.state.resolved_metadata,
            http_context: &self.state.http_context,
            expose_internal_errors: self.state.expose_internal_errors,
        }
    }

    fn session(&self) -> Value {
        json!({
            "role": self.role,
            "variables": {(mokeql_brand::ROLE_SESSION_VARIABLE): {"Parsed": self.role}}
        })
    }

    fn request(&self, method: &str, mut params: Value) -> (HeaderMap, String) {
        let mut headers = HeaderMap::new();
        if self.modern {
            headers.insert(
                "mcp-protocol-version",
                HeaderValue::from_static("2026-07-28"),
            );
            headers.insert("mcp-method", method.parse().unwrap());
            if matches!(method, "resources/read" | "prompts/get")
                && let Some(name) = params.get("name").or_else(|| params.get("uri"))
            {
                headers.insert("mcp-name", name.as_str().unwrap().parse().unwrap());
            }
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}
            });
        }
        let request = json!({"jsonrpc":"2.0","id":"test","method":method,"params":params});
        (headers, request.to_string())
    }

    async fn post(&self, headers: &HeaderMap, request: &str) -> Reply {
        let response = mcp::handle(
            &self.state.mcp_catalog,
            self.engine(),
            &serde_json::from_value(self.session()).unwrap(),
            headers,
            request.to_owned().into(),
        )
        .await;
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        assert_eq!(parts.headers["content-length"], bytes.len().to_string());
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["id"], "test");
        Reply {
            status: parts.status,
            etag: parts.headers.get("etag").cloned(),
            cache_control: parts.headers.get("cache-control").cloned(),
            body,
        }
    }

    async fn both(&self, headers: &HeaderMap, request: &str) -> Reply {
        let reply = self.post(headers, request).await;
        let line = mcp::handle_stdio(
            &self.state.mcp_catalog,
            self.engine(),
            &serde_json::from_value(self.session()).unwrap(),
            request.as_bytes(),
        )
        .await
        .unwrap();
        assert!(!line.contains(&b'\n'));
        assert_eq!(serde_json::from_slice::<Value>(&line).unwrap(), reply.body);
        reply
    }

    async fn call(&self, method: &str, params: Value) -> Reply {
        let (headers, request) = self.request(method, params);
        self.both(&headers, &request).await
    }

    async fn discover(&self) -> Reply {
        self.call(
            if self.modern {
                "server/discover"
            } else {
                "initialize"
            },
            json!({}),
        )
        .await
    }
}

#[tokio::test]
async fn only_roles_with_prompts_discover_and_list_them_in_both_eras() {
    let state = load(&graph(&[report()])).unwrap();
    let plain = load(&graph(&[])).unwrap();
    for modern in [true, false] {
        let editor = Client {
            state: &state,
            role: "editor",
            modern,
        };
        let user = Client {
            role: "user",
            ..editor
        };
        assert_eq!(
            editor.call("tools/list", json!({})).await,
            user.call("tools/list", json!({})).await
        );
        let discovery = editor.discover().await;
        let capabilities = &discovery.body["result"]["capabilities"];
        assert_eq!(capabilities["prompts"], json!({"listChanged":false}));
        assert!(capabilities.get("extensions").is_none());
        let list = editor.call("prompts/list", json!({})).await;
        let result = &list.body["result"];
        let prompts = json!([{"name":"report","description":"Write the weekly report.",
            "arguments":[{"name":"week","description":"string","required":true}]}]);
        assert_eq!(result["prompts"], prompts);
        assert_eq!(list.etag.is_some(), modern);
        if modern {
            assert_eq!(result["resultType"], "complete");
            assert_eq!(result["cacheScope"], "private");
            assert_eq!(result["ttlMs"], 60_000);
        } else {
            assert_eq!(result, &json!({"prompts":prompts}));
        }
        let cursor = editor
            .call("prompts/list", json!({"cursor":"invalid"}))
            .await;
        assert_eq!(cursor.body["error"]["code"], -32602);
        for role in ["user", "unknown"] {
            let hidden = Client { role, ..editor };
            let absent = Client {
                state: &plain,
                ..hidden
            };
            assert_eq!(hidden.discover().await, absent.discover().await);
            let hidden_list = hidden.call("prompts/list", json!({})).await;
            assert_eq!(hidden_list, absent.call("prompts/list", json!({})).await);
            assert_eq!(hidden_list.body["error"]["code"], -32601);
        }
    }
}

#[tokio::test]
async fn get_substitutes_strings_once_and_escapes_the_json_in_each_era() {
    let mut prompt = report();
    prompt["template"] = json!("{{{{week}} {{week}}/{{week}}{{suffix}}");
    prompt["arguments"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"suffix","type":"string","required":false}));
    let state = load(&graph(&[prompt])).unwrap();
    for modern in [true, false] {
        let client = Client {
            state: &state,
            role: "editor",
            modern,
        };
        let reply = client
            .call(
                "prompts/get",
                json!({
                    "name":"report","arguments":{"week":"{{suffix}}\"\n\\\t🍎"}
                }),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.etag.is_none());
        assert_eq!(reply.cache_control.unwrap(), "no-store");
        let result = &reply.body["result"];
        assert_eq!(result["description"], "Write the weekly report.");
        assert_eq!(
            result["messages"],
            json!([{"role":"user","content":{
                "type":"text","text":"{{week}} {{suffix}}\"\n\\\t🍎/{{suffix}}\"\n\\\t🍎"
            }}])
        );
        assert!(result.get("ttlMs").is_none() && result.get("cacheScope").is_none());
        if modern {
            assert_eq!(result["resultType"], "complete");
            assert_eq!(
                result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
                "MokeQL"
            );
        } else {
            assert!(result.get("resultType").is_none() && result.get("_meta").is_none());
        }
        let next = client
            .call(
                "prompts/get",
                json!({
                    "name":"report","arguments":{"suffix":"!","week":"B"}
                }),
            )
            .await;
        assert_eq!(
            next.body["result"]["messages"][0]["content"]["text"],
            "{{week}} B/B!"
        );
    }
}

#[tokio::test]
async fn get_requires_declared_arguments_and_validates_their_string_values() {
    let mut prompt = report();
    prompt["arguments"] = json!([
        {"name":"n","type":"integer","required":true},
        {"name":"score","type":"number","required":true},
        {"name":"ok","type":"boolean","required":false}
    ]);
    prompt["template"] = json!("{{n}} {{score}} {{ok}}");
    let state = load(&graph(&[prompt])).unwrap();
    for modern in [true, false] {
        let client = Client {
            state: &state,
            role: "editor",
            modern,
        };
        for (args, text) in [
            (
                json!({"n":"-12","score":"3.20e-2","ok":"true"}),
                "-12 3.20e-2 true",
            ),
            (json!({"n":"0","score":"-7"}), "0 -7 "),
            (
                json!({"n":"42","score":"3.14","ok":"false"}),
                "42 3.14 false",
            ),
        ] {
            let reply = client
                .call("prompts/get", json!({"name":"report","arguments":args}))
                .await;
            assert_eq!(reply.body["result"]["messages"][0]["content"]["text"], text);
        }
        let missing = client.call("prompts/get", json!({"name":"report"})).await;
        assert_eq!(missing.body["error"]["code"], -32602);
        for args in [
            json!({}),
            json!({"n":"1"}),
            json!({"n":"1","score":"1","extra":"2"}),
            json!({"n":"1.0","score":"1"}),
            json!({"n":"1e3","score":"1"}),
            json!({"n":"01","score":"1"}),
            json!({"n":"1","score":"NaN"}),
            json!({"n":"1","score":"1e9999"}),
            json!({"n":"1","score":" 1"}),
            json!({"n":"1","score":"1","ok":"TRUE"}),
            json!({"n":"1","score":"1","ok":"1"}),
            json!({"n":1,"score":"2"}),
            json!({"n":"1","score":2.0,"ok":true}),
            json!({"n":"1","score":"2","ok":null}),
            json!(null),
            json!([]),
        ] {
            let reply = client
                .call("prompts/get", json!({"name":"report","arguments":args}))
                .await;
            assert_eq!(reply.body["error"]["code"], -32602, "accepted {args}");
            assert!(reply.etag.is_none());
        }
    }
}

#[tokio::test]
async fn repeated_or_null_arguments_cannot_pass_as_omitted_optional_values() {
    let mut prompt = report();
    prompt["arguments"][0]["required"] = json!(false);
    let state = load(&graph(&[prompt])).unwrap();
    for modern in [true, false] {
        let client = Client {
            state: &state,
            role: "editor",
            modern,
        };
        let (headers, body) =
            client.request("prompts/get", json!({"name":"report","arguments":{}}));
        for bad in [
            r#""arguments":{"week":"one","week":"two"}"#,
            r#""arguments":{"week":"one","\u0077eek":"one"}"#,
            r#""arguments":{},"arguments":{}"#,
            r#""arguments":null"#,
        ] {
            let raw = body.replace(r#""arguments":{}"#, bad);
            let reply = client.both(&headers, &raw).await;
            assert_eq!(reply.body["error"]["code"], -32602, "accepted {bad}");
            assert!(!reply.body.to_string().contains("one"));
        }
    }
}

#[tokio::test]
async fn get_bounds_input_and_counts_every_replacement_in_utf8_bytes() {
    let mut prompt = report();
    prompt["template"] = json!("{{week}}{{week}}");
    let state = load(&graph(&[prompt])).unwrap();
    let client = Client {
        state: &state,
        role: "editor",
        modern: true,
    };
    let limit = client
        .call(
            "prompts/get",
            json!({"name":"report","arguments":{"week":"é".repeat(16_384)}}),
        )
        .await;
    assert_eq!(
        limit.body["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .len(),
        65_536
    );
    for params in [
        json!({"name":"report","arguments":{"week":"é".repeat(16_385)}}),
        json!({"name":"report","arguments":{"week":"ok"},"padding":"x".repeat(512*1024)}),
    ] {
        let reply = client.call("prompts/get", params).await;
        assert_eq!(reply.body["error"]["code"], -32602);
        assert!(reply.body.to_string().len() < 256);
    }
}

#[tokio::test]
async fn modern_http_checks_the_decoded_prompt_name_method_and_metadata() {
    let state = load(&graph(&[report()])).unwrap();
    let client = Client {
        state: &state,
        role: "editor",
        modern: true,
    };
    let (mut headers, request) = client.request(
        "prompts/get",
        json!({"name":"report","arguments":{"week":"May"}}),
    );
    headers.insert("mcp-name", HeaderValue::from_static("=?base64?cmVwb3J0?="));
    let valid = client.post(&headers, &request).await;
    assert_eq!(
        valid.body["result"]["messages"][0]["content"]["text"],
        "Report for May."
    );
    for name in [
        None,
        Some("other"),
        Some("=?base64?b3RoZXI=?="),
        Some("=?base64?!!!?="),
    ] {
        let mut wrong = headers.clone();
        wrong.remove("mcp-name");
        if let Some(value) = name {
            wrong.insert("mcp-name", HeaderValue::from_static(value));
        }
        let reply = client.post(&wrong, &request).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{name:?}");
        assert_eq!(reply.body["error"]["code"], -32020);
    }
    let mismatched = client
        .post(&headers, &request.replace("prompts/get", "prompts/list"))
        .await;
    assert_eq!(mismatched.body["error"]["code"], -32020);
    let version = client
        .post(&headers, &request.replace("2026-07-28", "2025-11-25"))
        .await;
    assert_eq!(version.body["error"]["code"], -32020);
    let missing = client
        .post(&headers, &request.replace("clientCapabilities", "invalid"))
        .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing.body["error"]["code"], -32602);

    let plain = load(&graph(&[])).unwrap();
    let absent = Client {
        state: &plain,
        ..client
    };
    headers.remove("mcp-name");
    let unknown = absent.post(&headers, &request).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.body["error"]["code"], -32601);
}

fn shared() -> Value {
    let mut prompt = report();
    prompt["name"] = json!("summary");
    prompt["permissions"]["roles"] = json!(["editor", "user"]);
    prompt
}

#[tokio::test]
async fn hidden_and_unknown_prompts_are_indistinguishable_even_with_identical_tools() {
    let state = load(&graph(&[report(), shared()])).unwrap();
    let public = load(&graph(&[shared()])).unwrap();
    for modern in [true, false] {
        let editor = Client {
            state: &state,
            role: "editor",
            modern,
        };
        let user = Client {
            role: "user",
            ..editor
        };
        let reference = Client {
            state: &public,
            ..user
        };
        let list = user.call("prompts/list", json!({})).await;
        assert_eq!(list, reference.call("prompts/list", json!({})).await);
        assert_eq!(user.discover().await, reference.discover().await);
        assert_eq!(list.body["result"]["prompts"][0]["name"], "summary");
        assert_eq!(list.body["result"]["prompts"].as_array().unwrap().len(), 1);
        let visible = user
            .call(
                "prompts/get",
                json!({"name":"summary","arguments":{"week":"1"}}),
            )
            .await;
        assert_eq!(
            visible.body["result"]["messages"][0]["content"]["text"],
            "Report for 1."
        );
        for role in ["user", "ghost"] {
            let client = Client { role, ..editor };
            for args in [json!({"week":"1"}), json!({"unknown":1}), json!(null)] {
                let hidden = client
                    .call("prompts/get", json!({"name":"report","arguments":args}))
                    .await;
                let unknown = client
                    .call("prompts/get", json!({"name":"other","arguments":args}))
                    .await;
                assert_eq!(hidden, unknown);
                assert_eq!(
                    hidden.body["error"]["code"],
                    if role == "ghost" { -32601 } else { -32602 }
                );
            }
        }
    }
}

#[tokio::test]
async fn prompt_etags_are_private_even_when_roles_see_the_same_bytes() {
    let state = load(&graph(&[shared()])).unwrap();
    let editor = Client {
        state: &state,
        role: "editor",
        modern: true,
    };
    let user = Client {
        role: "user",
        ..editor
    };
    for method in ["server/discover", "prompts/list"] {
        let a = editor.call(method, json!({})).await;
        let b = user.call(method, json!({})).await;
        assert_eq!(a.body, b.body);
        assert_ne!(a.etag, b.etag, "{method}");
        assert_eq!(a, editor.call(method, json!({})).await);
    }
}

const GUIDE_URI: &str = "skill://catalog-guide/SKILL.md";
const EXTENSION: &str = "io.modelcontextprotocol/skills";

fn guide(roles: &[&str]) -> Value {
    json!({
        "name":"catalog-guide","description":"Browse the catalog.",
        "arguments":[{"name":"extra","type":"string","required":false}],
        "template":"Read 🍎{{extra}}. {{{{extra}}\n",
        "permissions":{"roles":roles}
    })
}

#[tokio::test]
async fn only_static_prompts_become_skills_with_a_verifiable_resource() {
    let state = load(&graph(&[guide(&["editor"]), shared()])).unwrap();
    let text = "Read 🍎. {{extra}}\n";
    let digest = "sha256:357f3c1fc107683bd756a689ab7bacbf250ecdbbad78f1c1bb13cd0a9b153fc7";
    let skill = json!({
        "uri": GUIDE_URI, "frontmatter":{"name":"catalog-guide","description":"Browse the catalog."},
        "resources":[{"uri":GUIDE_URI,"size":text.len(),"digest":digest}]
    });
    for modern in [true, false] {
        let editor = Client {
            state: &state,
            role: "editor",
            modern,
        };
        let discovery = editor.discover().await;
        let caps = &discovery.body["result"]["capabilities"];
        // This mcpfs pin indexes the extension map by "directoryRead".
        // An absent key panics even when every file is static.
        assert_eq!(
            caps["extensions"],
            json!({(EXTENSION):{"directoryRead":false}})
        );
        let list = editor.call("skills/list", json!({})).await;
        let get = editor.call("skills/get", json!({"uri":GUIDE_URI})).await;
        let read = editor
            .call("resources/read", json!({"uri":GUIDE_URI}))
            .await;
        assert_eq!(list.body["result"]["skills"], json!([skill]));
        assert_eq!(get.body["result"]["skill"], skill);
        assert_eq!(
            read.body["result"]["contents"],
            json!([{
                "uri":GUIDE_URI,"mimeType":"text/markdown","text":text
            }])
        );
        for reply in [list, get, read] {
            let result = &reply.body["result"];
            assert_eq!(reply.etag.is_some(), modern);
            if modern {
                assert_eq!(result["resultType"], "complete");
                assert_eq!(result["cacheScope"], "private");
                assert_eq!(result["ttlMs"], 60_000);
            } else {
                assert_eq!(result.as_object().unwrap().len(), 1);
            }
        }
        let resources = editor.call("resources/list", json!({})).await;
        let skills: Vec<_> = resources.body["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["uri"].as_str().unwrap().starts_with("skill:"))
            .collect();
        assert_eq!(
            skills,
            vec![
                &json!({"name":"catalog-guide","description":"Browse the catalog.",
            "uri":GUIDE_URI,"mimeType":"text/markdown","size":text.len()})
            ]
        );
        let prompt = editor
            .call("prompts/get", json!({"name":"catalog-guide"}))
            .await;
        assert_eq!(
            prompt.body["result"]["messages"][0]["content"]["text"],
            text
        );
        let cursor = editor
            .call("skills/list", json!({"cursor":"invalid"}))
            .await;
        assert_eq!(cursor.body["error"]["code"], -32602);
        for unsupported in ["skills/read", "resources/directory/read"] {
            let reply = editor.call(unsupported, json!({"uri":GUIDE_URI})).await;
            assert_eq!(reply.body["error"]["code"], -32601);
        }
    }
}

#[tokio::test]
async fn a_required_prompt_alone_never_exposes_the_extension_or_files() {
    let state = load(&graph(&[guide(&["editor"]), shared()])).unwrap();
    let reference = load(&graph(&[shared()])).unwrap();
    for modern in [true, false] {
        let editor = Client {
            state: &state,
            role: "editor",
            modern,
        };
        for role in ["user", "ghost"] {
            let client = Client { role, ..editor };
            let absent = Client {
                state: &reference,
                ..client
            };
            let caps = client.discover().await;
            assert!(
                caps.body["result"]["capabilities"]
                    .get("extensions")
                    .is_none()
            );
            assert_eq!(caps, absent.discover().await);
            for method in [
                "prompts/list",
                "resources/list",
                "resources/templates/list",
                "skills/list",
            ] {
                let reply = client.call(method, json!({})).await;
                assert_eq!(reply, absent.call(method, json!({})).await, "{method}");
                assert!(!reply.body.to_string().contains("catalog-guide"));
                if method == "skills/list" {
                    assert_eq!(reply.body["error"]["code"], -32601);
                }
            }
            for method in ["skills/get", "resources/read"] {
                let hidden = client.call(method, json!({"uri":GUIDE_URI})).await;
                let missing = client
                    .call(method, json!({"uri":"skill://absent/SKILL.md"}))
                    .await;
                assert_eq!(hidden, missing);
                assert_eq!(
                    hidden.body["error"]["code"],
                    if method == "skills/get" {
                        -32601
                    } else {
                        -32602
                    }
                );
            }
        }
    }
}

fn public_skill() -> Value {
    json!({"name":"public", "description":"For both roles.", "template":"Shared content.",
        "permissions":{"roles":["editor","user"]}})
}

#[tokio::test]
async fn every_skill_lookup_is_exact_and_confined_to_the_visible_set() {
    let state = load(&graph(&[guide(&["editor"]), shared(), public_skill()])).unwrap();
    let reference = load(&graph(&[shared(), public_skill()])).unwrap();
    for modern in [true, false] {
        let editor = Client {
            state: &state,
            role: "editor",
            modern,
        };
        let user = Client {
            role: "user",
            ..editor
        };
        let absent = Client {
            state: &reference,
            ..user
        };
        for method in ["prompts/list", "skills/list", "resources/list"] {
            let reply = user.call(method, json!({})).await;
            assert_eq!(reply, absent.call(method, json!({})).await, "{method}");
            assert!(!reply.body.to_string().contains("catalog-guide"));
            assert!(!reply.body.to_string().contains("Browse the catalog."));
        }
        for method in ["skills/get", "resources/read"] {
            let missing = user
                .call(method, json!({"uri":"skill://absent/SKILL.md"}))
                .await;
            assert_eq!(missing.body["error"]["code"], -32602);
            assert_eq!(user.call(method, json!({"uri":GUIDE_URI})).await, missing);
            for client in [&editor, &user] {
                let allowed = client
                    .call(method, json!({"uri":"skill://public/SKILL.md"}))
                    .await;
                assert!(allowed.body["result"].is_object());
                for uri in [
                    "skill://public/../catalog-guide/SKILL.md",
                    "skill://public/%2e%2e/SKILL.md",
                    "skill://public/SKILL.md#suffix",
                    "skill://Public/SKILL.md",
                    "skill://%70ublic/SKILL.md",
                    "skill://public/SKILL.md?query=1",
                    "skill://public//SKILL.md",
                    "skill://public",
                    "skill://summary/SKILL.md",
                    "file:///public/SKILL.md",
                ] {
                    assert_eq!(
                        client.call(method, json!({"uri":uri})).await,
                        missing,
                        "{uri}"
                    );
                }
            }
        }
        let params = json!({"name":"catalog-guide","arguments":{"extra":"private input"}});
        let rendered = editor.call("prompts/get", params).await;
        assert!(rendered.body.to_string().contains("private input"));
        let file = editor
            .call("resources/read", json!({"uri":GUIDE_URI}))
            .await;
        assert_eq!(
            file.body["result"]["contents"][0]["text"],
            "Read 🍎. {{extra}}\n"
        );
    }
}

#[tokio::test]
async fn the_same_static_skill_has_role_private_etags() {
    let state = load(&graph(&[public_skill()])).unwrap();
    let editor = Client {
        state: &state,
        role: "editor",
        modern: true,
    };
    let user = Client {
        role: "user",
        ..editor
    };
    for (method, params) in [
        ("server/discover", json!({})),
        ("skills/list", json!({})),
        ("resources/list", json!({})),
        ("skills/get", json!({"uri":"skill://public/SKILL.md"})),
        ("resources/read", json!({"uri":"skill://public/SKILL.md"})),
    ] {
        let a = editor.call(method, params.clone()).await;
        let b = user.call(method, params).await;
        assert_eq!(a.body, b.body);
        assert_ne!(a.etag, b.etag, "{method}");
    }
}

#[tokio::test]
async fn a_role_description_limit_applies_to_every_prompt_and_skill_descriptor() {
    let mut prompt = public_skill();
    prompt["description"] = json!("世界🍎 hello");
    let mut graph = graph(&[prompt]);
    graph["supergraph"]["objects"][0]["definition"]["roles"]["editor"] =
        json!({"response":{"maxDescriptionChars":3}});
    let state = load(&graph).unwrap();
    for (role, description) in [("editor", "世界🍎"), ("user", "世界🍎 hello")] {
        let client = Client {
            state: &state,
            role,
            modern: true,
        };
        let list = client.call("prompts/list", json!({})).await;
        let get = client.call("prompts/get", json!({"name":"public"})).await;
        let skills = client.call("skills/list", json!({})).await;
        let files = client.call("resources/list", json!({})).await;
        assert_eq!(
            list.body["result"]["prompts"][0]["description"],
            description
        );
        assert_eq!(get.body["result"]["description"], description);
        assert_eq!(
            skills.body["result"]["skills"][0]["frontmatter"]["description"],
            description
        );
        let file = files.body["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|resource| resource["uri"] == "skill://public/SKILL.md")
            .unwrap();
        assert_eq!(file["description"], description);
    }
}

#[test]
fn catalog_warns_when_a_role_gets_a_shorter_prompt_description() {
    let state = load(&graph(&[])).unwrap();
    let role = open_dds::permissions::Role::new("editor");
    let mut settings = mcp::McpSettings {
        max_description_chars: 3,
        ..mcp::McpSettings::default()
    };
    std::sync::Arc::make_mut(&mut settings.prompts)
        .compile(
            "guide".into(),
            "Four".into(),
            std::iter::empty(),
            "Read.",
            [role].into(),
        )
        .unwrap();
    let (_, warnings) = mcp::Catalog::new(&state.resolved_metadata, &settings);
    let cuts: Vec<_> = warnings
        .iter()
        .map(ToString::to_string)
        .filter(|message| message.contains("prompt guide"))
        .collect();
    assert_eq!(
        cuts,
        ["role editor: the description of prompt guide was cut"]
    );
}
