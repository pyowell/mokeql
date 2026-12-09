//! Instruction counts of admission control's uncontended path, which every
//! request below the limit pays (ADR 0020, "Tests and measurement": it must
//! cost less than 1 % of `build_ndc_request` for the reference query):
//!
//! - **admit and release**: taking a permit and giving it back;
//! - **through the layer**: the layer's `call` and one poll of its response
//!   future around a service that answers at once, against the same service
//!   called alone.
//!
//! Setups are not counted; what they build is leaked, so that nothing is
//! dropped inside a measured function.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target. Needs Linux,
//! valgrind and `iai-callgrind-runner` (`.github/boat/setup --bench`).

use std::convert::Infallible;
use std::future::{Future as _, Ready, ready};
use std::hint::black_box;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use admission::{Admission, AdmissionLayer, LIMITS, Shed, ShedResponse};
use axum::body::Body;
use axum::response::Response;
use http::{Request, Uri};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use tower::{Layer, Service};

fn admission() -> &'static Arc<Admission> {
    Box::leak(Box::new(Admission::new(LIMITS)))
}

#[library_benchmark]
#[bench::uncontended(setup = admission)]
fn admit_and_release(admission: &'static Arc<Admission>) {
    let admitted = admission.try_admit();
    assert!(admitted.is_some());
    drop(black_box(admitted));
}

/// The routes: a response at once.
#[derive(Clone)]
struct Answer;

impl Service<Request<Body>> for Answer {
    type Response = Response;
    type Error = Infallible;
    type Future = Ready<Result<Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Request<Body>) -> Self::Future {
        ready(Ok(Response::new(Body::empty())))
    }
}

fn shed(_: Shed) -> Response {
    Response::new(Body::empty())
}

#[allow(clippy::unnecessary_wraps, reason = "the layer's `Classify` signature")]
fn classify(_: &Uri) -> Option<ShedResponse> {
    Some(shed)
}

/// Calls `service` with a request to `/graphql` and polls its response once.
fn call<S>(service: &mut S, request: Request<Body>) -> Response
where
    S: Service<Request<Body>, Response = Response, Error = Infallible>,
{
    let mut cx = Context::from_waker(Waker::noop());
    assert!(service.poll_ready(&mut cx).is_ready());
    let future = pin!(service.call(request));
    match future.poll(&mut cx) {
        Poll::Ready(Ok(response)) => response,
        Poll::Ready(Err(never)) => match never {},
        Poll::Pending => panic!("the routes answer at once"),
    }
}

fn request() -> Request<Body> {
    Request::builder()
        .uri("/graphql")
        .body(Body::empty())
        .expect("a request")
}

fn layered() -> (
    &'static mut admission::AdmissionService<Answer>,
    Request<Body>,
) {
    let layer = AdmissionLayer::new(Admission::new(LIMITS), classify);
    (Box::leak(Box::new(layer.layer(Answer))), request())
}

fn alone() -> (&'static mut Answer, Request<Body>) {
    (Box::leak(Box::new(Answer)), request())
}

#[library_benchmark]
#[bench::uncontended(setup = layered)]
fn through_the_layer(
    input: (
        &'static mut admission::AdmissionService<Answer>,
        Request<Body>,
    ),
) -> Response {
    let (service, request) = input;
    black_box(call(service, request))
}

#[library_benchmark]
#[bench::baseline(setup = alone)]
fn without_the_layer(input: (&'static mut Answer, Request<Body>)) -> Response {
    let (service, request) = input;
    black_box(call(service, request))
}

library_benchmark_group!(
    name = admission_control;
    benchmarks = admit_and_release, through_the_layer, without_the_layer
);

main!(library_benchmark_groups = admission_control);
