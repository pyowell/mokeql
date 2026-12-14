//! JWT authentication through session merge. The adapter returns a fixed
//! list, with no source or entitlement cache. Hit/miss refer to verification.
//! Drain the warmup's pending insert outside the request count. The separate
//! maintenance case measures that same insert's bookkeeping and timer update.
#[path = "../tests/entitlements/fixture.rs"]
mod fixture;
#[path = "../../auth/maintenance_clock.rs"]
mod maintenance_clock;
use authn_jwt::jwt::JWTConfig;
use fixture::authn::{AuthConfig, AuthModeConfigV3};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use std::{
    hint::black_box,
    task::{Context, Poll, Waker},
};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

struct Input {
    state: engine::EngineState,
    headers: axum::http::HeaderMap,
}

impl Input {
    fn jwt(&self) -> &JWTConfig {
        let AuthConfig::V4(config) = &self.state.auth_config.auth_config else {
            panic!("expected the v4 fixture");
        };
        let AuthModeConfigV3::Jwt(jwt) = &config.mode else {
            panic!("expected JWT authentication");
        };
        jwt
    }

    fn run(&self) {
        let request = std::pin::pin!(fixture::authorize(&self.state, &self.headers));
        let Poll::Ready(result) = request.poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("fixed-key JWT and local adapter must be ready immediately");
        };
        black_box(result.unwrap());
    }
}

fn request(enabled: bool) -> &'static Input {
    maintenance_clock::freeze();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", fixture::token(1)).parse().unwrap(),
    );
    let state = fixture::state(&fixture::jwt_config(true), enabled.then(fixture::stage));
    Box::leak(Box::new(Input { state, headers }))
}

fn setup(enabled: bool, warm: bool) -> &'static Input {
    let input = request(enabled);
    if warm {
        input.run();
    }
    input.jwt().run_verified_token_cache_maintenance();
    input
}

#[library_benchmark]
#[bench::absent(setup(false, true))]
#[bench::hit(setup(true, true))]
#[bench::miss(setup(true, false))]
fn entitlement(input: &'static Input) {
    black_box(input).run();
}

fn pending_insert() -> &'static JWTConfig {
    let input = request(false);
    input.run();
    input.jwt()
}

#[library_benchmark]
#[bench::pending_token(pending_insert())]
fn jwt_cache_maintenance(jwt: &'static JWTConfig) {
    black_box(jwt).run_verified_token_cache_maintenance();
}

library_benchmark_group!(name = stage; benchmarks = entitlement, jwt_cache_maintenance);
main!(library_benchmark_groups = stage);
