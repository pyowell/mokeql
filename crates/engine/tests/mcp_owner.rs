//! HTTP working-set ownership (ADR 0029). No working-set tools or store.
#[path = "entitlements/fixture.rs"]
#[allow(dead_code)]
mod fixture;
mod in_process;
#[path = "entitlements/sources.rs"]
#[allow(dead_code)]
mod sources;

use axum::{Extension, Router, body::Body, http::Request, response::IntoResponse};
use engine::owner::{self, Authority, Credential, Lifetime, Principal, Signal};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tower::ServiceExt as _;

#[tokio::test]
async fn revocation_fences_publication_and_wakes_an_idle_owner() {
    let (revoke, token) = Signal::new(SystemTime::now() + Duration::from_secs(60));
    let owner = Lifetime::token(token);
    assert_eq!(owner.while_live(|| 7), Some(7));
    let idle = owner.ended();
    tokio::pin!(idle);
    assert!(futures_util::poll!(&mut idle).is_pending());
    revoke.close();
    assert!(futures_util::poll!(&mut idle).is_ready());
    assert_eq!(
        owner.while_live(|| panic!("published after revocation")),
        None
    );
    owner.ended().await;
}

#[tokio::test(start_paused = true)]
async fn enclosing_login_ends_every_token_on_logout_or_earlier_expiry() {
    let later = SystemTime::now() + Duration::from_secs(3600);
    let (_first, first) = Signal::new(later);
    let (_second, second) = Signal::new(later);
    let (logout, session) = Signal::new(later);
    let a = Lifetime::token(first.clone()).in_session([7; 32], session.clone());
    let b = Lifetime::token(second).in_session([7; 32], session);
    assert!(a.while_live(|| ()).is_some());
    drop(logout);
    for owner in [a, b] {
        assert!(owner.while_live(|| ()).is_none());
        owner.ended().await;
    }

    let earlier = SystemTime::now() + Duration::from_secs(10);
    let (_logout, session) = Signal::new(earlier);
    let owner = Lifetime::token(first).in_session([8; 32], session);
    assert_eq!(owner.expires(), earlier);
    tokio::time::timeout(Duration::from_secs(11), owner.ended())
        .await
        .unwrap();
    assert!(owner.while_live(|| ()).is_none());
}

struct Directory {
    marker: [u8; 32],
    lifetime: Lifetime,
}

impl Authority for Directory {
    fn lookup(&self, principal: &Principal, marker: &[u8; 32]) -> Option<Lifetime> {
        (principal.issuer() == "directory"
            && principal.subject() == "user-7"
            && marker == &self.marker)
            .then(|| self.lifetime.clone())
    }
}

fn route(state: engine::EngineState, directory: Arc<dyn Authority>) -> Router {
    owner::route(
        state,
        &[],
        4096,
        directory,
        |owner: Option<Extension<Credential>>| async move {
            let mut response = ().into_response();
            if let Some(Extension(owner)) = owner {
                response.extensions_mut().insert(owner);
            }
            response
        },
    )
}

async fn request(app: &Router, token: &str) -> Option<Credential> {
    let request = Request::post("/mcp")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let mut response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(
        response.status(),
        200,
        "ordinary requests remain authorized"
    );
    response.extensions_mut().remove()
}

#[tokio::test]
async fn revoked_replay_fails_on_both_cache_hits_even_after_reassignment() {
    let state = sources::state(&sources::file_input()).unwrap();
    let jwt = fixture::token(1);
    let (revoke, token) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let directory = Arc::new(Directory {
        marker: authn_jwt::auth::token_digest(&jwt),
        lifetime: Lifetime::token(token),
    });
    let app = route(state.clone(), directory.clone());
    let created = request(&app, &jwt).await.unwrap();
    let warm = request(&app, &jwt).await.unwrap();
    assert!(created.same_owner(&warm));
    revoke.close();
    assert!(created.lifetime().while_live(|| ()).is_none());
    assert!(request(&app, &jwt).await.is_none());
    drop(app);
    // Replace the route and its binding key. Only the authority knows the
    // credential has ended. Both caches are still warm in this engine.
    let replacement = route(state.clone(), directory);
    let hits = authn_jwt::metrics::stats().hits;
    assert!(request(&replacement, &jwt).await.is_none());
    assert!(authn_jwt::metrics::stats().hits > hits);
    let mut metrics = String::new();
    state.auth_config.write_entitlement_metrics(&mut metrics);
    assert!(
        metrics
            .lines()
            .any(|line| line == "mokeql_entitlement_hits_total 3")
    );
}

#[tokio::test]
async fn signed_exp_caps_the_authority_on_misses_and_hits_without_skew() {
    let state = fixture::state(&fixture::jwt_config(true), None);
    for seconds in [jsonwebtoken::get_current_timestamp() - 1, 4_102_444_800] {
        let jwt = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &serde_json::json!({
                "sub":"user-7", "iss":"directory", "exp":seconds,
                "claims":{"x-mokeql-allowed-roles":["user"],"x-mokeql-default-role":"user"}
            }),
            &jsonwebtoken::EncodingKey::from_secret(b"mokeql-names-test-secret"),
        )
        .unwrap();
        let (revoke, token) =
            Signal::new(SystemTime::UNIX_EPOCH + Duration::from_secs(4_102_444_900));
        let app = route(
            state.clone(),
            Arc::new(Directory {
                marker: authn_jwt::auth::token_digest(&jwt),
                lifetime: Lifetime::token(token),
            }),
        );
        for _ in 0..2 {
            let owner = request(&app, &jwt).await;
            if seconds == 4_102_444_800 {
                assert_eq!(
                    owner.unwrap().lifetime().expires(),
                    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
                );
            } else {
                assert!(owner.is_none(), "ordinary skew cannot extend ownership");
            }
        }
        revoke.close();
    }
}

#[tokio::test]
async fn no_identity_or_no_authoritative_record_leaves_ordinary_http_usable() {
    let jwt = fixture::token(1);
    let (_revoke, token) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let directory = Arc::new(Directory {
        marker: authn_jwt::auth::token_digest(&jwt),
        lifetime: Lifetime::token(token),
    });
    let mut unpinned = fixture::jwt_config(false);
    unpinned["definition"]["mode"]["jwt"]
        .as_object_mut()
        .unwrap()
        .remove("issuer");
    let no_auth = serde_json::json!({"version":"v4","definition":{"mode":{"noAuth":{
        "role":"user","sessionVariables":{"x-mokeql-user-id":"user-7"}
    }}}});
    for config in [no_auth, unpinned] {
        let app = route(fixture::state(&config, None), directory.clone());
        assert!(request(&app, &jwt).await.is_none());
    }
    let app = route(fixture::state(&fixture::jwt_config(false), None), directory);
    assert!(request(&app, &fixture::token(2)).await.is_none());
    assert!(request(&app, &jwt).await.is_some());
}

#[tokio::test]
async fn refresh_and_login_markers_are_independent_of_the_shared_grants() {
    struct Sessions {
        token: Signal,
        login: Signal,
        session_id: std::sync::atomic::AtomicU8,
    }
    impl Authority for Sessions {
        fn lookup(&self, _: &Principal, _: &[u8; 32]) -> Option<Lifetime> {
            let id = self.session_id.load(std::sync::atomic::Ordering::Relaxed);
            Some(Lifetime::token(self.token.clone()).in_session([id; 32], self.login.clone()))
        }
    }
    let state = sources::state(&sources::file_input()).unwrap();
    let expires = SystemTime::now() + Duration::from_secs(600);
    let (_revoke, token) = Signal::new(expires);
    let (logout, login) = Signal::new(expires);
    let sessions = Arc::new(Sessions {
        token,
        login,
        session_id: std::sync::atomic::AtomicU8::new(1),
    });
    let app = route(state, sessions.clone());
    let original = request(&app, &fixture::token(1)).await.unwrap();
    let refreshed = request(&app, &fixture::token(2)).await.unwrap();
    assert_eq!(original.principal(), refreshed.principal());
    assert!(!original.same_owner(&refreshed));
    sessions
        .session_id
        .store(2, std::sync::atomic::Ordering::Relaxed);
    let other_login = request(&app, &fixture::token(1)).await.unwrap();
    assert!(!original.same_owner(&other_login));
    logout.close();
    for owner in [original, refreshed, other_login] {
        assert!(owner.lifetime().while_live(|| ()).is_none());
    }
}

#[tokio::test]
async fn webhook_identity_and_marker_cannot_borrow_a_jwt_deadline_from_the_caller() {
    use serde_json::json;
    let hook = in_process::serve(Router::new().route(
        "/",
        axum::routing::get(|| async {
            axum::Json(
                json!({"x-mokeql-role":"user","x-mokeql-principal":{"subject":"user-7"},
            "x-mokeql-token-marker":"trusted"}),
            )
        }),
    ))
    .await;
    let config = json!({"version":"v3","definition":{"mode":{"webhook":{
        "method":"GET","principalIssuer":"directory","url":{"value":format!("http://{hook}/")}
    }}}});
    let jwt = fixture::token(1);
    let (_revoke, token) = Signal::new(SystemTime::now() + Duration::from_secs(600));
    let app = route(
        fixture::state(&config, Some(fixture::stage())),
        Arc::new(Directory {
            marker: authn_jwt::auth::token_digest(&jwt),
            lifetime: Lifetime::token(token),
        }),
    );
    assert!(request(&app, &jwt).await.is_none());
}
