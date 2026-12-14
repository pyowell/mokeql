//! Authorization through the same configuration used by HTTP and WebSocket routes.
#[path = "entitlements/fixture.rs"]
mod fixture;
mod in_process;
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use fixture::{
    Memberships, authorize,
    entitlements::{
        Denied, EntitlementResolver, EntitlementStage, Lookup, Resolution, TokenMarker,
    },
    jwt_config, stage, state, token,
};
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt as _;

#[tokio::test]
async fn alternative_noauth_cannot_supply_its_own_memberships() {
    let mut config: Value =
        serde_json::from_str(include_str!("mokeql_names/auth_config.json")).unwrap();
    config["definition"]["alternativeModes"] = json!([{
        "identifier":"guest", "config":{"noAuth":{"role":"user","sessionVariables":{
            "x-mokeql-user-id":"untrusted", "x-mokeql-projects":[7,9]
        }}}
    }]);
    let router = engine::get_base_routes(state(&config, Some(stage())), 1_000_000);
    let request = Request::post("/graphql")
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))))
        .header("content-type", "application/json")
        .header("x-mokeql-auth-mode", "guest")
        .body(Body::from(r#"{"query":"{ __typename }"}"#))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["errors"][0]["message"],
        "Entitlement resolution denied"
    );
    assert!(!body.to_string().contains("untrusted"));
}

async fn session(state: &engine::EngineState, headers: &axum::http::HeaderMap) -> Value {
    let session = authorize(state, headers).await.unwrap();
    serde_json::to_value(session.variables).unwrap()
}

#[tokio::test]
async fn jwt_on_each_role_uses_the_complete_stage_result_only_when_configured() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", token(1)).parse().unwrap(),
    );
    headers.insert("x-mokeql-projects", "[9]".parse().unwrap());
    let legacy = state(&jwt_config(true), None);
    let protected = state(&jwt_config(true), Some(stage()));
    let before = session(&legacy, &headers).await;
    assert_eq!(before["x-mokeql-projects"]["Parsed"], json!([7, 9]));
    for role in ["editor", "user"] {
        headers.insert("x-mokeql-role", role.parse().unwrap());
        let vars = session(&protected, &headers).await;
        assert_eq!(vars["x-mokeql-projects"]["Parsed"], json!([7]));
        assert_eq!(vars["x-mokeql-user-id"]["Parsed"], "user-7");
        assert!(vars.get("x-mokeql-extra").is_none());
    }
}

#[derive(Clone, Default)]
struct Markers(std::sync::Arc<std::sync::Mutex<Vec<Option<TokenMarker>>>>);

impl EntitlementResolver for Markers {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        assert_eq!(lookup.principal.issuer(), "directory");
        assert_eq!(lookup.principal.subject(), "user-7");
        assert_eq!(lookup.metadata_version, 42);
        self.0.lock().unwrap().push(lookup.marker.clone());
        Memberships.resolve(lookup)
    }
}

#[tokio::test]
async fn verification_hits_misses_and_disabled_cache_identify_the_same_full_token() {
    let markers = Markers::default();
    for cache in [true, false] {
        let stage = EntitlementStage::new(42, ["x-mokeql-projects"], markers.clone()).unwrap();
        let engine = state(&jwt_config(cache), Some(stage));
        for nonce in [1, 1, 2] {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                "authorization",
                format!("Bearer {}", token(nonce)).parse().unwrap(),
            );
            let vars = session(&engine, &headers).await;
            assert!(vars.get("x-mokeql-token-marker").is_none());
        }
    }
    let seen = markers.0.lock().unwrap();
    assert_eq!(seen.len(), 6);
    assert!(seen[0].is_some());
    assert_eq!(seen[0], seen[1]);
    assert_ne!(seen[1], seen[2]);
    assert_eq!(seen[..3], seen[3..]);
}

#[test]
fn loading_a_provider_rejects_permission_mappings_in_any_jwt_mode() {
    let mut config = jwt_config(true);
    config["definition"]["mode"]["jwt"]["claimsConfig"] = json!({"locations":{
        "x-mokeql-default-role":{"literal":"user"},
        "x-mokeql-allowed-roles":{"literal":["user"]},
        "x-mokeql-user-id":{"path":{"path":"/sub"}},
        "x-mokeql-projects":{"path":{"path":"/projects"}}
    }});
    for alternative in [false, true] {
        let mut auth = jwt_config(true);
        let mode = config["definition"]["mode"].clone();
        if alternative {
            auth["definition"]["mode"]["jwt"]["issuer"] = json!("primary");
            auth["definition"]["alternativeModes"] = json!([{"identifier":"other","config":mode}]);
        } else {
            auth["definition"]["mode"] = mode;
        }
        let engine = state(&auth, None);
        let result = (*engine.auth_config).clone().with_entitlements(stage());
        assert!(result.is_err_and(|error| error.contains("JWT claim")));
    }
}

#[test]
fn namespace_restrictions_are_reported_at_load() {
    let engine = state(&jwt_config(true), None);
    let (_, warnings) = (*engine.auth_config)
        .clone()
        .with_entitlements(stage())
        .unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].to_string().contains("JWT namespace"));
}

#[test]
fn targets_cannot_select_roles_or_identity_or_escape_into_baggage() {
    for key in [
        "x-other-list",
        "x-mokeql-",
        "X-MokeQL-Role",
        "x-mokeql-default-role",
        "x-mokeql-allowed-roles",
        "x-mokeql-principal",
        "x-mokeql-token-marker",
        "x-mokeql-user-id",
    ] {
        assert!(
            EntitlementStage::new(1, [key], Memberships).is_err(),
            "{key}"
        );
    }
    for variable in [
        "x-mokeql-projects",
        "x-mokeql-user-id",
        "x-mokeql-principal",
        "x-mokeql-token-marker",
    ] {
        let mut config = jwt_config(true);
        config["definition"]["sessionVariableToTraceAttributeMap"] = json!([{
            "sessionVariable":variable,"traceAttribute":"projects"
        }]);
        let engine = state(&config, None);
        assert!(
            (*engine.auth_config)
                .clone()
                .with_entitlements(stage())
                .is_err(),
            "{variable}"
        );
    }
}

#[tokio::test]
async fn webhook_marker_is_trusted_and_separate_even_during_role_emulation() {
    for emulated in [false, true] {
        let mut reply = json!({"x-mokeql-role":"user", "x-mokeql-projects":[7,9],
            "x-mokeql-principal":{"subject":"user-7"}});
        if emulated {
            reply["x-mokeql-token-marker"] = json!("revision-1");
        }
        let address = in_process::serve(axum::Router::new().route(
            "/",
            axum::routing::get(move || async move { axum::Json(reply) }),
        ))
        .await;
        let url = format!("http://{address}/");
        let config = if emulated {
            json!({"version":"v1","definition":{"allowRoleEmulationBy":"user","mode":{"webhook":{"method":"Get","principalIssuer":"directory","url":url}}}})
        } else {
            json!({"version":"v3","definition":{"mode":{"webhook":{"method":"GET","principalIssuer":"directory","url":{"value":url}}}}})
        };
        let markers = Markers::default();
        let engine = state(
            &config,
            Some(EntitlementStage::new(42, ["x-mokeql-projects"], markers.clone()).unwrap()),
        );
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-mokeql-projects", "[9]".parse().unwrap());
        if emulated {
            headers.insert("x-mokeql-role", "editor".parse().unwrap());
        }
        let vars = session(&engine, &headers).await;
        assert_eq!(vars["x-mokeql-projects"]["Parsed"], json!([7]));
        assert!(vars.get("x-mokeql-token-marker").is_none());
        assert!(vars.get("x-mokeql-principal").is_none());
        assert_eq!(
            markers.0.lock().unwrap().as_slice(),
            &[emulated.then(|| TokenMarker::Webhook("revision-1".into()))]
        );
        headers.insert("x-mokeql-token-marker", "spoof".parse().unwrap());
        assert!(authorize(&engine, &headers).await.is_err());
    }
}

#[tokio::test]
async fn webhook_variables_cannot_supply_reserved_fields() {
    for (name, value) in [
        (" X-MokeQL-Principal ", json!({"subject":"another"})),
        (" X-MokeQL-Token-Marker ", json!("forged")),
        ("x-mo\u{212a}eql-token-marker", json!("forged")),
        ("x-mokeql-token-marker", Value::Null),
        ("x-mokeql-token-marker", json!(" ")),
        (
            "x-mokeql-principal",
            json!({"issuer":"foreign","subject":"user-7"}),
        ),
    ] {
        let mut reply = json!({"x-mokeql-role":"user","x-mokeql-principal":{"subject":"user-7"}});
        reply[name] = value;
        let address = in_process::serve(axum::Router::new().route(
            "/",
            axum::routing::get(move || async move { axum::Json(reply) }),
        ))
        .await;
        let config = json!({"version":"v3","definition":{"mode":{"webhook":{
            "method":"GET","principalIssuer":"directory","url":{"value":format!("http://{address}")}
        }}}});
        let engine = state(&config, Some(stage()));
        assert!(
            authorize(&engine, &axum::http::HeaderMap::new())
                .await
                .is_err(),
            "{name}"
        );
    }
}

mod websocket {
    use super::*;
    use futures_util::{SinkExt as _, StreamExt as _};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    struct Revocable(Arc<AtomicBool>);
    impl EntitlementResolver for Revocable {
        fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
            if self.0.load(Ordering::SeqCst) {
                Box::pin(async { Err(Denied::Invalid) })
            } else {
                Memberships.resolve(lookup)
            }
        }
    }
    type Socket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn open(revoked: &Arc<AtomicBool>, metadata: &str) -> Socket {
        let stage =
            EntitlementStage::new(1, ["x-mokeql-projects"], Revocable(revoked.clone())).unwrap();
        let mut config = jwt_config(true);
        config["definition"]["alternativeModes"] = json!([{"identifier":"guest","config":{"noAuth":{"role":"user","sessionVariables":{}}}}]);
        let app = engine::get_base_routes(
            fixture::state_with_metadata(metadata, &config, Some(stage)),
            1_000_000,
        );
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
        let mut request = format!("ws://{address}/graphql")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "sec-websocket-protocol",
            "graphql-transport-ws".parse().unwrap(),
        );
        tokio_tungstenite::connect_async(request).await.unwrap().0
    }

    async fn connect(revoked: &Arc<AtomicBool>, guest: bool, metadata: &str) -> Socket {
        let mut socket = open(revoked, metadata).await;
        let headers = if guest {
            json!({"x-mokeql-auth-mode":"guest"})
        } else {
            json!({"authorization":format!("Bearer {}",token(1)), "x-mokeql-projects":"[9]"})
        };
        socket
            .send(Message::text(
                json!({"type":"connection_init","payload":{"headers":headers}}).to_string(),
            ))
            .await
            .unwrap();
        if !guest {
            let ack = socket.next().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap()["type"],
                "connection_ack"
            );
        }
        socket
    }

    async fn expect_denied(socket: &mut Socket) {
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            matches!(message, Message::Close(Some(frame)) if u16::from(frame.code)==4403 && frame.reason=="Forbidden")
        );
    }

    async fn subscribe(socket: &mut Socket, query: &str) {
        socket
            .send(Message::text(
                json!({"type":"subscribe","id":"1","payload":{"query":query}}).to_string(),
            ))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn subscribe_before_init_is_unauthorized() {
        let revoked = Arc::new(AtomicBool::new(false));
        let mut socket = open(&revoked, include_str!("mokeql_names/metadata.json")).await;
        subscribe(&mut socket, "{ __typename }").await;
        let Some(Ok(Message::Close(Some(frame)))) = socket.next().await else {
            panic!("expected a protocol close");
        };
        assert_eq!(u16::from(frame.code), 4401);
        assert_eq!(frame.reason, "Unauthorized");
    }

    #[tokio::test]
    async fn connection_init_cannot_widen_the_planned_membership_filter() {
        let observed = Arc::new(std::sync::OnceLock::new());
        let captured = observed.clone();
        let address = in_process::serve(axum::Router::new().route(
            "/query",
            axum::routing::post(move |axum::Json(request): axum::Json<Value>| async move {
                captured.set(request).unwrap();
                axum::Json(json!([{"rows":[]}]))
            }),
        ))
        .await;
        let mut graph: Value = serde_json::from_str(include_str!(
            "execute/session_variables/json_enabled/array_session_variable/metadata.json"
        ))
        .unwrap();
        let mut schema: Value = serde_json::from_str(include_str!(
            "execute/common_metadata/postgres_connector_ndc_v01_schema.json"
        ))
        .unwrap();
        let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
        for object in &mut *objects {
            if object["kind"] == "ModelPermissions" {
                object["definition"]["permissions"][0]["select"]["filter"]["fieldComparison"]["value"]
                    ["sessionVariable"] = json!("x-mokeql-projects");
            }
        }
        let connector = schema["subgraphs"][0]["objects"].as_array_mut().unwrap();
        connector[0]["definition"]["url"]["singleUrl"]["value"] =
            json!(format!("http://{address}"));
        objects.append(connector);

        let revoked = Arc::new(AtomicBool::new(false));
        let mut socket = connect(&revoked, false, &graph.to_string()).await;
        subscribe(&mut socket, "{ AuthorMany { author_id } }").await;
        let message = socket.next().await.unwrap().unwrap();
        let result: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_eq!(
            result["payload"]["data"]["AuthorMany"],
            json!([]),
            "{result}"
        );
        // The token grants [7, 9], connection_init sent [9], and the stage grants [7].
        let predicate = &observed.get().unwrap()["query"]["predicate"];
        assert_eq!(predicate["value"]["value"], json!([7]), "{predicate}");
    }

    #[tokio::test]
    async fn missing_identity_and_revocation_before_an_operation() {
        let revoked = Arc::new(AtomicBool::new(false));
        let graph = include_str!("mokeql_names/metadata.json");
        let mut guest = connect(&revoked, true, graph).await;
        expect_denied(&mut guest).await;
        let mut socket = connect(&revoked, false, graph).await;
        revoked.store(true, Ordering::SeqCst);
        subscribe(&mut socket, "{ __typename }").await;
        expect_denied(&mut socket).await;
    }

    #[tokio::test]
    async fn a_subscription_stops_before_fetching_again_after_revocation() {
        let revoked = Arc::new(AtomicBool::new(false));
        let flag = revoked.clone();
        let connector = in_process::serve(axum::Router::new().route(
            "/query",
            axum::routing::post(move || async move {
                // Revoke in the first fetch, before the client receives the row.
                assert!(
                    !flag.swap(true, Ordering::SeqCst),
                    "fetched after revocation"
                );
                axum::Json(json!([{"rows":[]}]))
            }),
        ))
        .await;
        let mut graph: Value =
            serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap();
        let config: Value = serde_json::from_str(include_str!(
            "execute/subscriptions/introspection/metadata.json"
        ))
        .unwrap();
        graph["supergraph"] = config["supergraph"].clone();
        for object in graph["subgraphs"][0]["objects"].as_array_mut().unwrap() {
            match object["kind"].as_str() {
                Some("DataConnectorLink") => {
                    object["definition"]["url"]["singleUrl"]["value"] =
                        json!(format!("http://{connector}"));
                }
                Some("Model") if object["definition"]["name"] == "Notes" => {
                    object["definition"]["graphql"]["selectMany"]["subscription"] =
                        json!({"rootField":"watchNotes","pollingIntervalMs":20});
                }
                Some("ModelPermissions") if object["definition"]["modelName"] == "Notes" => {
                    object["definition"]["permissions"][0]["select"]["allowSubscriptions"] =
                        json!(true);
                }
                _ => (),
            }
        }
        let mut socket = connect(&revoked, false, &graph.to_string()).await;
        subscribe(&mut socket, "subscription { watchNotes { id } }").await;
        let first = socket.next().await.unwrap().unwrap();
        let result: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
        assert_eq!(
            result["payload"]["data"]["watchNotes"],
            json!([]),
            "{result}"
        );
        expect_denied(&mut socket).await;
    }
}

#[tokio::test]
async fn incomplete_resolution_denies_every_http_frontend_before_dispatch() {
    let incomplete =
        EntitlementStage::new(42, ["x-mokeql-projects", "x-mokeql-region"], Memberships).unwrap();
    let state = state(&jwt_config(true), Some(incomplete));
    let app = engine::get_base_routes(state.clone(), 4096)
        .merge(engine::get_jsonapi_route(state.clone()))
        .merge(engine::get_mcp_route(state, &[], 4096));
    for path in [
        "/graphql",
        "/v1/explain",
        "/mcp",
        "/v1/jsonapi/__schema",
        "/v1/rest/Notes",
    ] {
        let request = if path.starts_with("/v1/jsonapi") || path.starts_with("/v1/rest") {
            Request::get(path)
        } else {
            Request::post(path)
        }
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))))
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", token(1)))
        .header("x-mokeql-region", "all")
        .body(Body::from("{}"))
        .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body = std::str::from_utf8(&bytes).unwrap();
        assert!(body.contains("Entitlement resolution denied"));
        assert!(!body.contains("user-7") && !body.contains("projects"));
    }
}
