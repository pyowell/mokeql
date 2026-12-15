use super::super::authn::entitlements::{Principal, TokenMarker};
use super::super::{FileSource, audit::Audited, cache::Cache};
use super::*;
use crate::write_journal::access::preview::{Operation, Request};
use open_dds::permissions::Role;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

fn identity(name: &str) -> VerifiedIdentity {
    VerifiedIdentity {
        principal: Principal::from_verified("issuer", name).unwrap(),
        tenant: "north".into(),
        role: Role::new("analyst"),
        scopes: vec!["reports:read".into()],
        user_id: "trusted-user-variable".into(),
    }
}

pub(super) fn lines(log: &NamedTempFile) -> Vec<Value> {
    std::fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn both_target_decisions_are_exclusive_to_preview_even_when_access_audit_is_on() {
    let [access, checks, preview, checkpoint] =
        std::array::from_fn(|_| NamedTempFile::new().unwrap());
    let provider: Provider = serde_json::from_value(json!({
        "name":"directory", "key":"principal.userId", "source":{"file":{"path":"grants"}},
        "mapping":[{"field":"id","type":"Int","collect":true,"sessionVariable":"x-mokeql-projects"}],
        "accessAudit":{"journal":access.path(),"checkpoint":checks.path()}
    })).unwrap();
    let source = || FileSource {
        issuer: "issuer".into(),
        users: FileSource::index(
            br#"{"operator":[{"id":1}],"reader":[{"id":1}]}"#,
            &provider.mapping,
            super::super::limits(&provider),
        )
        .unwrap(),
    };
    let ordinary = Audited::new(
        Cache::new(Box::new(source()), "file", &provider),
        provider.access_audit.as_ref().unwrap(),
    )
    .unwrap();
    let targets = Target::new(source(), &provider, 4).unwrap();
    let journal = Journal::open(preview.path(), checkpoint.path()).unwrap();
    let operator = identity("operator");
    for name in ["reader", "missing"] {
        let request = Request {
            operator: &operator.principal,
            role: "reviewer",
            target: name,
            grant_id: "reviewed-1",
            ticket: "OPS-1",
            expires_at_ms: 123456,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(60),
            certificate_sha256: [5; 32],
            grant_digest: [3; 32],
            release_digest: [4; 32],
            metadata_version: 4,
            operation: Operation::GraphqlQuery,
        };
        let result = targets
            .run(
                &journal,
                request,
                || async {
                    assert_eq!(lines(&preview).last().unwrap()["phase"], "intent");
                    ordinary
                        .resolve(Lookup {
                            principal: &operator.principal,
                            marker: Some(TokenMarker::Jwt([5; 32])),
                            metadata_version: 4,
                        })
                        .await
                        .map_err(|_| Stop::Denied(Reason::Operator))?;
                    Ok((identity("operator"), identity(name), ()))
                },
                |(), _, values| {
                    assert_eq!(values.values().next(), Some(&json!([1])));
                    assert_eq!(lines(&preview).last().unwrap()["phase"], "target_lookup");
                    (
                        vec![
                            "sales:Orders".into(),
                            "auth:Teams".into(),
                            "sales:Orders".into(),
                        ],
                        Ok(|| async {
                            assert_eq!(lines(&preview).last().unwrap()["phase"], "models");
                            Ok("private reply")
                        }),
                    )
                },
            )
            .await;
        assert_eq!(result.ok(), (name == "reader").then_some("private reply"));
    }
    let ordinary_lines = lines(&access);
    assert_eq!(ordinary_lines.len(), 2);
    assert!(
        ordinary_lines
            .iter()
            .all(|r| r["principal"]["subject"] == "operator")
    );
    let audit = lines(&preview);
    assert_eq!(
        audit
            .iter()
            .map(|r| r["phase"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "intent",
            "verified",
            "target_lookup",
            "models",
            "outcome",
            "intent",
            "verified",
            "target_lookup",
            "outcome"
        ]
    );
    assert_eq!(audit[2]["outcome"], "fill");
    assert_eq!(audit[7]["outcome"], "denied");
    assert_eq!(audit[8]["outcome"], "denied");
    assert_eq!(audit[8]["reason"], "source");
    let success = &audit[4];
    assert_eq!(success["outcome"], "success");
    assert_eq!(success["models"], json!(["auth:Teams", "sales:Orders"]));
    assert_eq!(success["operator_role"], "reviewer");
    assert_eq!(success["target_role"], "analyst");
    assert_eq!(
        success["target"],
        json!({"issuer":"issuer","subject":"reader"})
    );
    assert_eq!(success["grant_id"], "reviewed-1");
    assert_eq!(success["grant_digest"], json!(vec![3u8; 32]));
    assert_eq!(success["release_digest"], json!(vec![4u8; 32]));
    assert_eq!(success["metadata_version"], 4);
    assert!(
        audit[..5]
            .iter()
            .all(|v| v["attempt"] == success["attempt"])
    );
    assert_ne!(audit[5]["attempt"], success["attempt"]);
    assert!(
        !serde_json::to_string(&audit)
            .unwrap()
            .contains("private reply")
    );
}

pub(super) const RESOURCE: &str = "https://preview.example/mcp";
const PUBLIC: &str = "https://public.example/mcp";

pub(super) fn bearer(scope: &str, audience: &Value) -> String {
    let claims = json!({"iss":"issuer","sub":"operator","exp":jsonwebtoken::get_current_timestamp()+3600,
        "aud":audience, "scope":scope, "claims":{"x-mokeql-user-id":"trusted-operator",
        "x-mokeql-allowed-roles":["reviewer"],"x-mokeql-default-role":"reviewer","x-mokeql-projects":[99]}});
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"synthetic-signing-material"),
    )
    .unwrap()
}

fn policy() -> Value {
    json!({"version":"v4","definition":{"mode":{"jwt":{
        "issuer":"issuer","audience":[PUBLIC],
        "tokenLocation":{"type":"BearerAuthorization"},
        "claimsConfig":{"namespace":{"claimsFormat":"Json","location":"/claims"}},
        "key":{"fixed":{"algorithm":"HS256","key":{"value":"synthetic-signing-material"}}}
    }}}})
}

fn auth() -> super::super::ResolvedAuthConfig {
    let config = policy();
    let (_, auth) = crate::resolve_metadata(
        r#"{"version":"v2","flags":{"require_jwt_audience_validation_if_aud_claim_present":true}}"#,
        &config.to_string(),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .unwrap();
    auth
}

#[tokio::test]
async fn a_signed_preview_scope_and_exclusive_audience_are_required_even_on_hits() {
    let auth = auth();
    let client = reqwest::Client::new();
    let signing = operator::Verifier::new(&auth, RESOURCE).unwrap();
    assert!(operator::Verifier::new(&auth, PUBLIC).is_err());
    let super::super::authn::AuthConfig::V4(config) = auth.auth_config() else {
        unreachable!()
    };
    let super::super::authn::AuthModeConfigV3::Jwt(jwt) = &config.mode else {
        unreachable!()
    };
    for audience in [RESOURCE, PUBLIC] {
        let token = bearer("mokeql:read mokeql:preview", &json!(audience));
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        for _ in 0..2 {
            assert_eq!(
                signing.verify(&client, &token).await.is_ok(),
                audience == RESOURCE
            );
            let public = authn_jwt::auth::authenticate_request(
                &client,
                jwt,
                &headers,
                None,
                auth.auth_config_flags().require_audience_validation,
                false,
            )
            .await;
            assert_eq!(public.is_ok(), audience == PUBLIC);
        }
    }
    for (scopes, audience, allowed) in [
        ("mokeql:preview mokeql:read", json!(RESOURCE), true),
        ("mokeql:read", json!(RESOURCE), false),
        ("mokeql:previewing", json!(RESOURCE), false),
        ("mokeql:preview", json!(PUBLIC), false),
        ("mokeql:preview", json!([RESOURCE, PUBLIC]), false),
    ] {
        let token = bearer(scopes, &audience);
        for _ in 0..2 {
            assert_eq!(signing.verify(&client, &token).await.is_ok(), allowed);
        }
        assert!(signing.verify(&client, &format!("{token}x")).await.is_err());
    }
}

use super::super::release::operator_grants::runtime::OperatorGrants;
use super::gateway::{Gateway, Plan};
use crate::issuer_lookup::{Config, IssuerLookup};
use axum::{Json, Router, extract::Request as HttpRequest, http::StatusCode, routing::post};
use sha2::{Digest as _, Sha256};
use std::fs;

pub(super) struct Fixture {
    pub(super) gateway: Gateway,
    pub(super) preview: NamedTempFile,
    access: NamedTempFile,
    _files: [NamedTempFile; 2],
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::bound([3; 32]).await
    }
    pub(super) async fn bound(fingerprint: [u8; 32]) -> Self {
        let [access, checks, preview, checkpoint] =
            std::array::from_fn(|_| NamedTempFile::new().unwrap());
        let provider: Provider = serde_json::from_value(json!({
            "name":"directory","key":"principal.userId","source":{"file":{"path":"members"}},
            "mapping":[{"field":"id","type":"Int","collect":true,"sessionVariable":"x-mokeql-projects"}],
            "accessAudit":{"journal":access.path(),"checkpoint":checks.path()}
        })).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let members = br#"{"operator":[{"id":7}],"reader":[{"id":9}],"other":[{"id":10}]}"#;
        fs::write(dir.path().join("members"), members).unwrap();
        let (metadata, _) = crate::resolve_metadata(
            r#"{"version":"v2"}"#,
            include_str!("../../../../tests/mokeql_names/auth_config.json"),
            &metadata_resolve::configuration::Configuration::default(),
        )
        .unwrap();
        let (auth, _) =
            crate::EngineState::bind_entitlements(auth(), &provider, &metadata, dir.path(), 7)
                .unwrap();
        let users =
            FileSource::index(members, &provider.mapping, super::super::limits(&provider)).unwrap();
        let generation = Generation::bind(
            &auth,
            &metadata,
            provider,
            dir.path(),
            7,
            ("ab".repeat(32), users),
        )
        .unwrap();
        Self::serve(
            fingerprint,
            generation,
            dir,
            [access, checks, preview, checkpoint],
        )
        .await
    }

    async fn serve(
        fingerprint: [u8; 32],
        generation: Generation,
        dir: tempfile::TempDir,
        [access, checks, preview, checkpoint]: [NamedTempFile; 4],
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config=Config::parse(json!({"expectedTenant":"north","resource":RESOURCE,
            "roleScopes":{"reviewer":["mokeql:read"],"analyst":["mokeql:read"]},
            "endpoint":{"url":"https://issuer.example/lookup","bearerToken":{"valueFromEnv":"MOKEQL_TEST_PREVIEW"}}
        }).to_string().as_bytes()).unwrap();
        config.use_loopback(listener.local_addr().unwrap());
        let log = preview.path().to_owned();
        let app=Router::new().route("/memberships",post(move |Json(body):Json<Value>|{
            assert!(fs::read_to_string(&log).unwrap().contains("\"phase\":\"intent\""));
            async move {
                let name=body["userId"].as_str().unwrap();
                if name=="slow" { std::future::pending::<()>().await; }
                Json(json!({"issuer":"issuer","userId":name, "active":true,
                    "tenant":if name=="other" {"south"} else {"north"},
                    "defaultRole":if name=="operator" {"reviewer"} else {"analyst"},
                    "resource":RESOURCE,"scopes":["mokeql:read"],"x-mokeql-user-id":format!("trusted-{name}")}))
            }
        }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let grants = reviewed_grants(dir.path());
        #[cfg(feature = "private-preview")]
        let release_digest = generation.digest.clone();
        let gateway = Gateway::new(
            generation,
            IssuerLookup::bind("issuer", Some(config)).unwrap(),
            Journal::open(preview.path(), checkpoint.path()).unwrap(),
            grants,
            [(fingerprint, "operator".to_owned())].into(),
            #[cfg(feature = "private-preview")]
            Some(gateway::ReadOnly {
                release_digest,
                models: [
                    "default:Notes".to_owned(),
                    "default:Reports".to_owned(),
                    "default:Articles".to_owned(),
                ]
                .into(),
            }),
        )
        .unwrap();
        Self {
            gateway,
            preview,
            access,
            _files: [checks, checkpoint],
            dir,
        }
    }
}

fn reviewed_grants(dir: &std::path::Path) -> OperatorGrants {
    let mut grants = OperatorGrants::new("issuer", "north").unwrap();
    let contents = json!({"version":"v1","grants":(["mcp","graphql"].map(|frontend|json!({
        "operator":{"issuer":"issuer","subject":"operator"},"frontend":frontend,"tenant":"north",
        "id":frontend,"ticket":"OPS-42","targets":["reader","other","slow"],"expiresAtMs":(jsonwebtoken::get_current_timestamp()+3600)*1000
    })))});
    replace(&mut grants, dir, &contents);
    grants
}

fn replace(grants: &mut OperatorGrants, dir: &std::path::Path, contents: &Value) {
    let path = dir.join("grants");
    let pin = dir.join("pin");
    let bytes = contents.to_string();
    fs::write(&path, &bytes).unwrap();

    let mut hash = Sha256::new();
    for part in [b"grants".as_slice(), bytes.as_bytes()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    fs::write(&pin, format!("{:x}", hash.finalize())).unwrap();
    grants
        .reload(
            &path,
            &pin,
            &Principal::from_verified("issuer", "independent").unwrap(),
        )
        .unwrap();
}

fn post_request(path: &str, target: &str) -> HttpRequest {
    HttpRequest::post(path)
        .header(
            "authorization",
            format!(
                "Bearer {}",
                bearer("mokeql:preview mokeql:read", &json!(RESOURCE))
            ),
        )
        .body(axum::body::Body::from(json!({"target":target}).to_string()))
        .unwrap()
}

fn inspect(
    _: &Generation,
    selection: &gateway::Selection,
    operator: operator::Session,
    target: operator::Session,
) -> Plan {
    assert_eq!(operator.role.0, "reviewer");
    assert_eq!(target.role.0, "analyst");
    for (session, user, projects) in [
        (operator, "trusted-operator", 7),
        (target, "trusted-reader", 9),
    ] {
        let get = |key: &str| session.variables.get(&key.parse().unwrap()).unwrap();
        assert_eq!(get("x-mokeql-user-id").as_str(), Some(user));
        assert_eq!(
            get("x-mokeql-projects").as_value().unwrap(),
            json!([projects])
        );
    }
    let models = match selection.operation() {
        Operation::McpToolsList => vec![],
        Operation::GraphqlQuery => vec!["sales:Orders".to_owned()],
    };
    (
        models,
        Ok(Box::new(|| Box::pin(async { Ok(b"{}".to_vec()) }))),
    )
}

#[tokio::test]
async fn both_frontends_require_the_bound_pair_and_keep_the_target_out_of_access_audit() {
    let f = Fixture::new().await;
    for path in ["/graphql", "/mcp"] {
        let response = f
            .gateway
            .handle([3; 32], post_request(path, "reader"), inspect)
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
    }
    let audit = lines(&f.preview);
    assert_eq!(audit.len(), 10);
    assert_eq!(audit[0]["certificate_sha256"], json!(vec![3; 32]));
    assert_eq!(audit[0]["ticket"], "OPS-42");
    assert_eq!(audit[9]["outcome"], "success");
    let access = lines(&f.access);
    assert_eq!(access.len(), 2);
    assert!(
        access
            .iter()
            .all(|line| line["principal"]["subject"] == "operator")
    );
}

#[test]
fn a_flood_cannot_buy_more_issuer_lookups_or_fill_the_journal() {
    crate::write_journal::access::preview::isolated_node(async {
        let f = Fixture::new().await;
        for _ in 0..10 {
            let ok = f
                .gateway
                .handle([3; 32], post_request("/mcp", "reader"), inspect)
                .await;
            assert_eq!(ok.status(), StatusCode::OK);
        }
        let flood = (0..50).map(|_| {
            f.gateway
                .handle([3; 32], post_request("/graphql", "reader"), inspect)
        });
        for answer in futures_util::future::join_all(flood).await {
            assert_eq!(answer.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        let log = lines(&f.preview);
        assert_eq!(
            log.iter().filter(|line| line["phase"] == "intent").count(),
            10
        );
        assert_eq!(
            log.iter().filter(|line| line["phase"] == "refusal").count(),
            10
        );
        assert_eq!(lines(&f.access).len(), 10);
    });
}

#[test]
fn spoofing_and_missing_grants_stop_before_intent_and_cross_tenant_before_verification() {
    crate::write_journal::access::preview::isolated_node(async {
        let f = Fixture::new().await;
        for key in [
            "x-mokeql-role",
            "x-mokeql-user-id",
            "x-forwarded-user",
            "forwarded",
            "origin",
            "authorization",
        ] {
            let mut request = post_request("/mcp", "reader");
            request
                .headers_mut()
                .append(key, "injected".parse().unwrap());
            assert_eq!(
                f.gateway.handle([3; 32], request, inspect).await.status(),
                403
            );
        }
        for (certificate, target) in [([4; 32], "reader"), ([3; 32], "unknown")] {
            assert_eq!(
                f.gateway
                    .handle(certificate, post_request("/graphql", target), inspect)
                    .await
                    .status(),
                403
            );
        }
        assert!(lines(&f.preview).iter().all(|e| e["phase"] == "refusal"));
        assert_eq!(
            f.gateway
                .handle([3; 32], post_request("/graphql", "other"), inspect)
                .await
                .status(),
            403
        );
        let audit = lines(&f.preview);
        assert_eq!(audit.last().unwrap()["reason"], "issuer");
        assert!(!audit.iter().any(|e| e["phase"] == "verified"));
        assert!(lines(&f.access).is_empty());
    });
}

#[test]
fn pending_reads_are_fenced_by_grant_removal_and_metadata_retirement() {
    crate::write_journal::access::preview::isolated_node(async {
        for revoke in [true, false] {
            let f = Fixture::new().await;
            let response =
                f.gateway
                    .handle([3; 32], post_request("/mcp", "reader"), |_, _, _, _| {
                        (vec![], Ok(Box::new(|| Box::pin(std::future::pending()))))
                    });
            tokio::pin!(response);
            tokio::select! {
                _ = &mut response=>panic!("released before read"),
                () = async {
                    while !fs::read_to_string(f.preview.path()).unwrap().contains("\"phase\":\"models\"") {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                }=>()
            }
            if revoke {
                replace(
                    &mut f.gateway.grants.lock().unwrap(),
                    f.dir.path(),
                    &json!({"version":"v1","grants":[]}),
                );
            } else {
                f.gateway.retire();
            }
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(1), response)
                    .await
                    .unwrap()
                    .status(),
                403
            );
            assert_eq!(
                f.gateway
                    .handle([3; 32], post_request("/mcp", "reader"), inspect)
                    .await
                    .status(),
                403
            );
        }
    });
}

#[tokio::test]
async fn issuer_deadline_is_a_terminal_timeout_before_resolution() {
    let f = Fixture::new().await;
    let answer = f
        .gateway
        .handle([3; 32], post_request("/mcp", "slow"), inspect)
        .await;
    assert_eq!(answer.status(), 403);
    let audit = lines(&f.preview);
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[1]["outcome"], "timeout");
    assert!(lines(&f.access).is_empty());
}

#[test]
fn admission_bounds_incomplete_bodies_and_accounts_for_every_early_exit() {
    crate::write_journal::access::preview::isolated_node(async {
        let f = Fixture::new().await;
        let blocked = || {
            let request = post_request("/mcp", "reader").map(|_| {
                axum::body::Body::from_stream(futures_util::stream::pending::<
                    Result<axum::body::Bytes, std::io::Error>,
                >())
            });
            Box::pin(f.gateway.handle([3; 32], request, inspect))
        };
        let mut first = blocked();
        let mut second = blocked();
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut second).is_pending());
        assert_eq!(blocked().await.status(), 429);
        drop(first);
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(6)).await;
        tokio::time::resume();
        assert_eq!(second.await.status(), 403);
        f.gateway.retire();
        assert_eq!(blocked().await.status(), 403);
        // An acknowledged refusal fences the preceding nonblocking submissions.
        assert_eq!(lines(&f.preview).len(), 4);
        assert!(
            lines(&f.preview)
                .iter()
                .all(|record| record["phase"] == "refusal")
        );
        assert!(lines(&f.access).is_empty());
    });
}

#[tokio::test]
async fn repeated_preview_never_hits_the_ordinary_operator_cache() {
    let f = Fixture::new().await;
    let token = bearer("mokeql:preview mokeql:read", &json!(RESOURCE));
    for _ in 0..2 {
        let request = HttpRequest::post("/graphql")
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::from(r#"{"target":"reader"}"#))
            .unwrap();
        assert_eq!(
            f.gateway.handle([3; 32], request, inspect).await.status(),
            StatusCode::OK
        );
    }
    let records = lines(&f.access);
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["outcome"], "fill");
}

#[cfg(feature = "private-preview")]
mod reads;
