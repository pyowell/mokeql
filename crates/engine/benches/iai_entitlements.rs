//! JWT authentication through session merge. The adapter returns a fixed
//! list, with no source or entitlement cache. Hit/miss refer to verification.
#[path = "../tests/entitlements/fixture.rs"]
mod fixture;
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
    fn run(&self) {
        let request = std::pin::pin!(fixture::authorize(&self.state, &self.headers));
        let Poll::Ready(result) = request.poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("fixed-key JWT and local adapter must be ready immediately");
        };
        black_box(result.unwrap());
    }
}

fn setup(enabled: bool, warm: bool) -> &'static Input {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", fixture::token(1)).parse().unwrap(),
    );
    let state = fixture::state(&fixture::jwt_config(true), enabled.then(fixture::stage));
    let input = Box::leak(Box::new(Input { state, headers }));
    if warm {
        input.run();
    }
    input
}

#[library_benchmark]
#[bench::absent(setup(false, true))]
#[bench::hit(setup(true, true))]
#[bench::miss(setup(true, false))]
fn entitlement(input: &'static Input) {
    black_box(input).run();
}

library_benchmark_group!(name = stage; benchmarks = entitlement);
main!(library_benchmark_groups = stage);
