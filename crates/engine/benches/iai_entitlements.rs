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
        let AuthConfig::V4(config) = self.state.auth_config.auth_config() else {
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

#[path = "../tests/entitlements/sources.rs"]
mod sources;

struct SourceInput {
    runtime: tokio::runtime::Runtime,
    input: Input,
}

fn source_setup(database: bool) -> &'static SourceInput {
    // Preserve the two original uncached source measurements.
    prepare(database, false, false)
}

fn prepare(database: bool, cached: bool, cold: bool) -> &'static SourceInput {
    maintenance_clock::freeze();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut graph = if database {
        let mut graph = sources::model_input(runtime.block_on(sources::connector()));
        // Valgrind instruments both the loopback connector and client.
        graph["supergraph"]["objects"][0]["definition"]["timeoutMs"] = 10_000.into();
        graph
    } else {
        sources::file_input()
    };
    if !cached {
        graph["supergraph"]["objects"][0]["definition"]["cacheBytes"] = 0.into();
    }
    let input = Input {
        state: sources::state(&graph).unwrap(),
        headers: sources::headers(),
    };
    let mut warmup = input.state.clone();
    if cold {
        warmup.auth_config = std::sync::Arc::new(input.state.auth_config.verification_policy());
    }
    runtime
        .block_on(fixture::authorize(&warmup, &input.headers))
        .unwrap();
    input.jwt().run_verified_token_cache_maintenance();
    Box::leak(Box::new(SourceInput { runtime, input }))
}

fn api_setup() -> &'static SourceInput {
    maintenance_clock::freeze();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let address = runtime.block_on(sources::api_server());
    let mut graph = sources::graph(&sources::api_source());
    let provider = &mut graph["supergraph"]["objects"][0]["definition"];
    provider["cacheBytes"] = 0.into();
    provider["timeoutMs"] = 10_000.into();
    let input = Input {
        state: sources::api_state(&graph, address),
        headers: sources::headers(),
    };
    runtime
        .block_on(fixture::authorize(&input.state, &input.headers))
        .unwrap();
    input.jwt().run_verified_token_cache_maintenance();
    Box::leak(Box::new(SourceInput { runtime, input }))
}

#[library_benchmark]
#[bench::file(source_setup(false))]
#[bench::model(source_setup(true))]
#[bench::api(api_setup())]
fn source(fixture: &'static SourceInput) {
    let input = black_box(&fixture.input);
    black_box(
        fixture
            .runtime
            .block_on(fixture::authorize(&input.state, &input.headers))
            .unwrap(),
    );
}

library_benchmark_group!(name = adapters; benchmarks = source);

#[library_benchmark]
#[bench::hit(prepare(false, true, false))]
#[bench::miss(prepare(false, true, true))]
fn cached(fixture: &'static SourceInput) {
    let input = black_box(&fixture.input);
    black_box(
        fixture
            .runtime
            .block_on(fixture::authorize(&input.state, &input.headers))
            .unwrap(),
    );
}

#[library_benchmark]
#[bench::coalesce(prepare(true, true, true))]
fn concurrent(fixture: &'static SourceInput) {
    fixture
        .runtime
        .block_on(authorize_pair(black_box(&fixture.input)));
}

// Keep the async state machine out of the Callgrind toggle symbol.
async fn authorize_pair(input: &Input) {
    let read = || fixture::authorize(&input.state, &input.headers);
    let (a, b) = tokio::join!(read(), read());
    black_box((a.unwrap(), b.unwrap()));
}

library_benchmark_group!(name = reuse; benchmarks = cached, concurrent);
// Return the fixture so temporary files and the runtime drop outside the
// measured operation. Both arms include the durable acknowledgement.
struct AuditInput {
    source: SourceInput,
    _files: [tempfile::NamedTempFile; 2],
}

fn audit_setup(cold: bool) -> Box<AuditInput> {
    maintenance_clock::freeze();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let files = std::array::from_fn(|_| tempfile::NamedTempFile::new().unwrap());
    let mut graph = sources::file_input();
    graph["supergraph"]["objects"][0]["definition"]["accessAudit"] = serde_json::json!({
        "journal":files[0].path(),"checkpoint":files[1].path()
    });
    let input = Input {
        state: sources::state(&graph).unwrap(),
        headers: sources::headers(),
    };
    let mut warmup = input.state.clone();
    if cold {
        warmup.auth_config = std::sync::Arc::new(input.state.auth_config.verification_policy());
    }
    runtime
        .block_on(fixture::authorize(&warmup, &input.headers))
        .unwrap();
    input.jwt().run_verified_token_cache_maintenance();
    Box::new(AuditInput {
        source: SourceInput { runtime, input },
        _files: files,
    })
}

#[library_benchmark]
#[bench::hit(audit_setup(false))]
#[bench::fill(audit_setup(true))]
fn audited(fixture: Box<AuditInput>) -> Box<AuditInput> {
    let input = black_box(&fixture.source.input);
    black_box(
        fixture
            .source
            .runtime
            .block_on(fixture::authorize(&input.state, &input.headers))
            .unwrap(),
    );
    fixture
}

library_benchmark_group!(name = access; benchmarks = audited);
main!(library_benchmark_groups = stage, adapters, reuse, access);
