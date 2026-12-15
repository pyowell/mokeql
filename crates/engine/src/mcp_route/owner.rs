//! Single-node working-set ownership for HTTP MCP (ADR 0029).
pub use super::auth_core::Principal;
use super::{EngineState, auth_core::Identity};
use axum::{
    Router,
    extract::{Request, State},
    handler::Handler,
    middleware::{Next, from_fn_with_state},
    response::Response,
    routing::post,
};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::watch;
use tokio::time::Instant;

/// The authority holds the only sender. Losing coordination also ends access.
pub struct Revoker(watch::Sender<bool>);

impl Revoker {
    /// Wait for any synchronous commit, then permanently fence all readers.
    pub fn close(self) {
        drop(self);
    }
}

impl Drop for Revoker {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

/// Shared by all credentials subject to the same authenticated loss event.
#[derive(Clone)]
pub struct Signal {
    live: watch::Receiver<bool>,
    expires: SystemTime,
}

impl Signal {
    pub fn new(expires: SystemTime) -> (Revoker, Self) {
        let (sender, live) = watch::channel(true);
        (Revoker(sender), Self { live, expires })
    }
}

#[derive(Clone)]
pub struct Lifetime {
    token: Signal,
    session: Option<([u8; 32], Signal)>,
    deadline: Instant,
}

impl Lifetime {
    pub fn token(token: Signal) -> Self {
        let deadline = deadline(token.expires);
        Self {
            token,
            session: None,
            deadline,
        }
    }

    /// One issuer-scoped login may enclose several independently revocable tokens.
    pub fn in_session(mut self, marker: [u8; 32], session: Signal) -> Self {
        self.deadline = self.deadline.min(deadline(session.expires));
        self.session = Some((marker, session));
        self
    }

    pub fn expires(&self) -> SystemTime {
        self.session
            .as_ref()
            .map_or(self.token.expires, |(_, session)| {
                self.token.expires.min(session.expires)
            })
    }

    /// The watch read guard serializes this commit with close. Keep the
    /// closure short and synchronous. Never re-enter the authority here.
    pub fn while_live<T>(&self, commit: impl FnOnce() -> T) -> Option<T> {
        let live = self.token.live.borrow();
        // Never take a second read lock on the same channel behind a waiting close.
        let session = self
            .session
            .as_ref()
            .filter(|(_, session)| !session.live.same_channel(&self.token.live))
            .map(|(_, session)| session.live.borrow());
        (*live && session.as_deref().copied().unwrap_or(true) && self.unexpired(Instant::now()))
            .then(commit)
    }

    // Recheck time inside a commit without recursively acquiring the watch locks.
    fn unexpired(&self, now: Instant) -> bool {
        now < self.deadline && SystemTime::now() < self.expires()
    }

    /// Sticky even when the event preceded registration.
    pub async fn ended(&self) {
        if self.while_live(|| ()).is_none() {
            return;
        }
        let mut token = self.token.live.clone();
        let logout = async {
            if let Some((_, session)) = &self.session {
                let _ = session.live.clone().wait_for(|live| !live).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = token.wait_for(|live| !live) => (),
            () = logout => (),
            () = tokio::time::sleep_until(self.deadline) => (),
        }
    }
}

// A backwards wall-clock adjustment must never extend the original lifetime.
fn deadline(expires: SystemTime) -> Instant {
    let now = Instant::now();
    now.checked_add(
        expires
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
    .unwrap_or(now)
}

/// Trusted, synchronized view of this issuer's effective revocations. Return
/// None for unknown or revoked tokens, incomplete login information, or while
/// catching up after reassignment. Never mint a signal on a lookup miss.
/// Before acknowledging owner loss close the affected signals, including
/// all outstanding ones on loss of coordination. Lookup is local and
/// synchronous. The marker is the SHA-256 digest of the full verified JWT.
pub trait Authority: Send + Sync {
    fn lookup(&self, principal: &Principal, marker: &[u8; 32]) -> Option<Lifetime>;
}

/// Private HTTP request extension. It contains no bearer token.
#[derive(Clone)]
pub struct Credential {
    principal: Principal,
    binding: blake3::Hash,
    lifetime: Lifetime,
}

impl Credential {
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// Binding comparison only. Check the stored lifetime at commit as well.
    pub fn same_owner(&self, other: &Self) -> bool {
        self.principal == other.principal && self.binding == other.binding
    }

    pub fn lifetime(&self) -> &Lifetime {
        &self.lifetime
    }
}

struct Context {
    state: EngineState,
    authority: Arc<dyn Authority>,
    key: [u8; 32],
}

/// Mount a POST handler with an optional Credential extension, after the
/// ordinary authentication, entitlement and session checks. No current
/// configuration installs an authority. The default router pays no cost.
pub fn route<T: 'static>(
    state: EngineState,
    origins: &[String],
    request_body_limit: usize,
    authority: Arc<dyn Authority>,
    handler: impl Handler<T, EngineState>,
) -> Router {
    mount::<T, false>(state, origins, request_body_limit, authority, handler)
}

fn mount<T: 'static, const PRIVATE: bool>(
    state: EngineState,
    origins: &[String],
    request_body_limit: usize,
    authority: Arc<dyn Authority>,
    handler: impl Handler<T, EngineState>,
) -> Router {
    let context = Arc::new(Context {
        state: state.clone(),
        authority,
        key: rand::random(),
    });
    let method = post(handler).route_layer(from_fn_with_state(context, bind));
    super::mount::<true, PRIVATE>(state, origins, request_body_limit, method)
}

async fn bind(State(context): State<Arc<Context>>, mut request: Request, next: Next) -> Response {
    request.extensions_mut().remove::<Credential>();
    if let Some(owner) = context.credential(&request) {
        request.extensions_mut().insert(owner);
    }
    next.run(request).await
}

impl Context {
    fn credential(&self, request: &Request) -> Option<Credential> {
        let principal = request.extensions().get::<Identity>()?.principal()?;
        let Token { marker, expires } = if self.state.auth_config.mcp_oauth().is_some() {
            request.extensions().get::<Option<Token>>()?.clone()?
        } else {
            let jwt = self
                .state
                .auth_config
                .authenticated_jwt(principal, request.headers())?;
            Token::verified(&jwt)?
        };
        let mut lifetime = self.authority.lookup(principal, &marker)?;
        lifetime.token.expires = lifetime.token.expires.min(expires);
        lifetime.deadline = lifetime.deadline.min(deadline(expires));
        let mut binding = blake3::Hasher::new_keyed(&self.key);
        binding.update(&marker);
        if let Some((session, _)) = &lifetime.session {
            binding.update(session);
        }
        lifetime.while_live(|| ())?;
        Some(Credential {
            principal: principal.clone(),
            binding: binding.finalize(),
            lifetime,
        })
    }
}

#[derive(Clone)]
pub(super) struct Token {
    marker: [u8; 32],
    expires: SystemTime,
}

impl Token {
    /// Only on the opt-in route, from the exact bytes already authenticated.
    /// The verifier's cached claims omit exp. Keep its hot path and entry size
    /// unchanged, reading only the signed deadline here on both hits and misses.
    pub(super) fn verified(jwt: &str) -> Option<Self> {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        #[derive(serde::Deserialize)]
        struct Expiry {
            exp: u64,
        }
        let payload = URL_SAFE_NO_PAD.decode(jwt.split('.').nth(1)?).ok()?;
        let Expiry { exp } = serde_json::from_slice(&payload).ok()?;
        Some(Self {
            marker: authn_jwt::auth::token_digest(jwt),
            expires: SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(exp))?,
        })
    }
}

mod pages;
pub use pages::Node;
pub(crate) mod store;
