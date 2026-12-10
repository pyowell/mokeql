//! The tower layer that admits each request of the routes it wraps, or sheds
//! it with a `503`.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::response::Response;
use http::header::RETRY_AFTER;
use http::{HeaderMap, HeaderName, HeaderValue, Request, Uri};
use tokio::time::Instant;
use tower::{Layer, Service, ServiceExt as _};

use crate::{Admission, Admitted, Shed};

/// The `Server-Timing` stage of the time a request waited for its permit
/// (ADR 0020, section 7). Like the other stages, in milliseconds rounded
/// down to the microsecond (`tracing_util::server_timing`).
pub const ADMISSION_WAIT: &str = "admission_wait";

/// The message of every `503` body.
pub const OVERLOADED_MESSAGE: &str = "The server is overloaded: retry after 1 second";

const SERVER_TIMING: HeaderName = HeaderName::from_static("server-timing");
const RETRY_AFTER_SECONDS: HeaderValue = HeaderValue::from_static("1");
const TOTAL: &str = "total;dur=";
const REASON_HEADER: HeaderName = HeaderName::from_static(mokeql_brand::OVERLOAD_REASON_HEADER);

/// Builds the `503` of a route in its own shape (a GraphQL error, a JSON-RPC
/// error); the layer adds the headers.
pub type ShedResponse = fn(Shed) -> Response;

/// Which requests take a permit: `None` for an exempt path (health,
/// metadata), else how that path's `503` looks.
pub type Classify = fn(&Uri) -> Option<ShedResponse>;

/// Admission control on every route it wraps ([`crate::Admission`]).
#[derive(Clone)]
pub struct AdmissionLayer {
    admission: Arc<Admission>,
    classify: Classify,
}

impl AdmissionLayer {
    pub fn new(admission: Arc<Admission>, classify: Classify) -> Self {
        Self {
            admission,
            classify,
        }
    }
}

impl<S> Layer<S> for AdmissionLayer {
    type Service = AdmissionService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AdmissionService {
            inner,
            admission: Arc::clone(&self.admission),
            classify: self.classify,
        }
    }
}

#[derive(Clone)]
pub struct AdmissionService<S> {
    inner: S,
    admission: Arc<Admission>,
    classify: Classify,
}

impl<S, B> Service<Request<B>> for AdmissionService<S>
where
    S: Service<Request<B>, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = ResponseFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let Some(shed_response) = (self.classify)(request.uri()) else {
            return ResponseFuture::Exempt {
                inner: self.inner.call(request),
            };
        };
        if request.extensions().get::<ConnectionRefused>().is_some() {
            return ResponseFuture::Ready {
                response: Some(shed_with_headers(
                    shed_response,
                    Shed::ConnectionBound,
                    None,
                    Instant::now(),
                )),
            };
        }
        if let Some(admitted) = self.admission.try_admit() {
            return ResponseFuture::Admitted {
                inner: self.inner.call(request),
                permit: Some(admitted),
            };
        }
        let since = Instant::now();
        let place = match self.admission.enqueue() {
            Ok(place) => place,
            Err(shed) => {
                return ResponseFuture::Ready {
                    response: Some(shed_with_headers(shed_response, shed, None, since)),
                };
            }
        };
        // The service polled ready goes with the request; this one stays.
        let clone = self.inner.clone();
        let inner = std::mem::replace(&mut self.inner, clone);
        let admission = Arc::clone(&self.admission);
        ResponseFuture::Queued {
            inner: Box::pin(async move {
                match admission.wait(place, since).await {
                    Ok((admitted, waited)) => {
                        let mut response = inner.oneshot(request).await?;
                        drop(admitted);
                        prepend_admission_wait(response.headers_mut(), waited);
                        Ok(response)
                    }
                    Err((shed, waited)) => {
                        Ok(shed_with_headers(shed_response, shed, Some(waited), since))
                    }
                }
            }),
        }
    }
}

pin_project_lite::pin_project! {
    /// The response of one request: passed through, admitted at once (the
    /// permit held until the routes answer), after a wait, or shed at once.
    #[project = Projection]
    pub enum ResponseFuture<F> {
        Exempt { #[pin] inner: F },
        Admitted { #[pin] inner: F, permit: Option<Admitted> },
        Queued { inner: Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>> },
        Ready { response: Option<Response> },
    }
}

impl<F> Future for ResponseFuture<F>
where
    F: Future<Output = Result<Response, Infallible>>,
{
    type Output = Result<Response, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.project() {
            Projection::Exempt { inner } => inner.poll(cx),
            Projection::Admitted { inner, permit } => {
                let response = std::task::ready!(inner.poll(cx));
                permit.take();
                Poll::Ready(response)
            }
            Projection::Queued { inner } => inner.as_mut().poll(cx),
            Projection::Ready { response } => {
                Poll::Ready(Ok(response.take().expect("a shed response is polled once")))
            }
        }
    }
}

/// A request extension that marks the first request of a connection past
/// the node's connection bound ([`crate::connections`]): the layer answers
/// it with the `503` of [`Shed::ConnectionBound`] in the route's shape, so
/// it passes the same outer layers as the others (CORS, compression). An
/// exempt path is served as usual; the engine's `/health` reads the mark and
/// answers the `503` of a full node itself (#175).
#[derive(Debug, Clone, Copy)]
pub struct ConnectionRefused;

/// The headers of every `503` that sheds a request or a connection:
/// `Retry-After: 1` and the reason header with `shed`'s reason. Static
/// values: nothing is formatted.
pub fn insert_overload_headers(headers: &mut HeaderMap, shed: Shed) {
    headers.insert(RETRY_AFTER, RETRY_AFTER_SECONDS);
    headers.insert(REASON_HEADER, HeaderValue::from_static(shed.reason()));
}

/// The route's `503` with `Retry-After: 1`, the reason header and
/// `Server-Timing`: the wait, if any, and the time since the request came
/// to the layer (`since`).
fn shed_with_headers(
    shed_response: ShedResponse,
    shed: Shed,
    waited: Option<Duration>,
    since: Instant,
) -> Response {
    let mut response = shed_response(shed);
    let headers = response.headers_mut();
    insert_overload_headers(headers, shed);
    let mut timing = String::with_capacity(48);
    if let Some(waited) = waited {
        push_metric(&mut timing, ADMISSION_WAIT, waited);
    }
    push_metric(&mut timing, "total", since.elapsed());
    if let Ok(value) = HeaderValue::try_from(timing) {
        headers.insert(SERVER_TIMING, value);
    }
    response
}

/// Puts the [`ADMISSION_WAIT`] stage first in a response's `Server-Timing`
/// and adds the wait to its `total`, so that the stages still sum to at most
/// `total`. A response without the header gets the stage alone.
pub fn prepend_admission_wait(headers: &mut HeaderMap, waited: Duration) {
    let mut value = String::with_capacity(64);
    push_metric(&mut value, ADMISSION_WAIT, waited);
    if let Some(rest) = headers.get(SERVER_TIMING).and_then(|v| v.to_str().ok()) {
        value.push_str(", ");
        match rest.rfind(TOTAL).and_then(|at| {
            let total = parse_milliseconds(&rest[at + TOTAL.len()..])?;
            Some((at, total))
        }) {
            Some((at, total)) => {
                value.push_str(&rest[..at]);
                push_metric(&mut value, "total", total + waited);
                // Whatever follows `total`, should a writer put it before others.
                let after = &rest[at + TOTAL.len()..];
                if let Some(comma) = after.find(',') {
                    value.push_str(&after[comma..]);
                }
            }
            None => value.push_str(rest),
        }
    }
    if let Ok(value) = HeaderValue::try_from(value) {
        headers.insert(SERVER_TIMING, value);
    }
}

/// Appends `name;dur=<ms>`, after a `, ` unless `value` is empty or ends one.
fn push_metric(value: &mut String, name: &str, duration: Duration) {
    if !value.is_empty() && !value.ends_with(", ") {
        value.push_str(", ");
    }
    let micros = duration.as_micros();
    let _ = write!(value, "{name};dur={}.{:03}", micros / 1000, micros % 1000);
}

/// `<ms>.<µs>` as written by [`push_metric`], up to the end or a `,`.
fn parse_milliseconds(text: &str) -> Option<Duration> {
    let text = text.split(',').next()?.trim();
    let (ms, us) = text.split_once('.')?;
    if us.len() != 3 {
        return None;
    }
    let ms: u64 = ms.parse().ok()?;
    let us: u64 = us.parse().ok()?;
    Some(Duration::from_micros(ms * 1000 + us))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::body::Body;
    use http::StatusCode;
    use http_body_util::BodyExt as _;
    use tokio::sync::Notify;

    use super::*;
    use crate::Limits;

    /// The stub routes: each request records its `id` header on arrival,
    /// then holds its permit until `release` is notified, unless its id
    /// starts with `quick`. Its response says which request it answers.
    #[derive(Clone)]
    struct Stub {
        arrived: Arc<Mutex<Vec<String>>>,
        release: Arc<Notify>,
    }

    impl Stub {
        fn new() -> Self {
            Self {
                arrived: Arc::default(),
                release: Arc::new(Notify::new()),
            }
        }

        fn service(
            &self,
        ) -> impl Service<
            Request<Body>,
            Response = Response,
            Error = Infallible,
            Future: Send + 'static,
        > + Clone
        + Send
        + 'static {
            let stub = self.clone();
            tower::service_fn(move |request: Request<Body>| {
                let stub = stub.clone();
                async move {
                    let id = request.headers()["id"].to_str().unwrap().to_owned();
                    stub.arrived.lock().unwrap().push(id.clone());
                    if !id.starts_with("quick") {
                        stub.release.notified().await;
                    }
                    let mut response = Response::new(Body::from(id));
                    response.headers_mut().insert(
                        SERVER_TIMING,
                        HeaderValue::from_static("parse;dur=0.010, total;dur=1.000"),
                    );
                    Ok::<_, Infallible>(response)
                }
            })
        }

        fn arrived(&self) -> Vec<String> {
            self.arrived.lock().unwrap().clone()
        }
    }

    fn graphql_shed(_: Shed) -> Response {
        let mut response = Response::new(Body::from(r#"{"errors":[{"message":"overloaded"}]}"#));
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        response
    }

    fn classify(uri: &Uri) -> Option<ShedResponse> {
        (uri.path() != "/health").then_some(graphql_shed as ShedResponse)
    }

    fn request(path: &str, id: &str) -> Request<Body> {
        Request::builder()
            .uri(path)
            .header("id", id)
            .body(Body::empty())
            .unwrap()
    }

    /// The layer around the stub, with these bounds.
    fn routes(
        stub: &Stub,
        in_flight: usize,
        queue: usize,
        wait_ms: u64,
    ) -> (
        Arc<Admission>,
        impl Service<Request<Body>, Response = Response, Error = Infallible, Future: Send + 'static>
        + Clone
        + Send
        + 'static,
    ) {
        let admission = Admission::new(Limits {
            in_flight,
            queue,
            wait: Duration::from_millis(wait_ms),
        });
        let layer = AdmissionLayer::new(Arc::clone(&admission), classify);
        (admission, layer.layer(stub.service()))
    }

    /// Sends a request in a task of its own and lets it run until it waits.
    async fn send<S>(service: &S, path: &str, id: &str) -> tokio::task::JoinHandle<Response>
    where
        S: Service<Request<Body>, Response = Response, Error = Infallible, Future: Send + 'static>
            + Clone
            + Send
            + 'static,
    {
        let service = service.clone();
        let request = request(path, id);
        let handle = tokio::spawn(async move { service.oneshot(request).await.unwrap() });
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        handle
    }

    fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
        response.headers().get(name).map(|v| v.to_str().unwrap())
    }

    async fn body(response: Response) -> String {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn waiters_are_admitted_in_the_order_they_came() {
        let stub = Stub::new();
        let (admission, routes) = routes(&stub, 1, 8, 1_000);
        let first = send(&routes, "/graphql", "0").await;
        let waiters = [
            send(&routes, "/graphql", "quick-1").await,
            send(&routes, "/graphql", "quick-2").await,
            send(&routes, "/graphql", "quick-3").await,
        ];
        assert_eq!(admission.waiting(), 3);
        stub.release.notify_one();
        assert_eq!(body(first.await.unwrap()).await, "0");
        for (k, waiter) in waiters.into_iter().enumerate() {
            let response = waiter.await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body(response).await, format!("quick-{}", k + 1));
        }
        assert_eq!(stub.arrived(), ["0", "quick-1", "quick-2", "quick-3"]);
    }

    #[tokio::test(start_paused = true)]
    async fn past_the_queue_bound_the_503_comes_at_once_with_its_headers() {
        let stub = Stub::new();
        let (admission, routes) = routes(&stub, 1, 2, 1_000);
        let _held = send(&routes, "/graphql", "0").await;
        let _one = send(&routes, "/graphql", "1").await;
        let _two = send(&routes, "/graphql", "2").await;
        let before = Instant::now();
        let shed = routes
            .clone()
            .oneshot(request("/graphql", "3"))
            .await
            .unwrap();
        assert_eq!(before.elapsed(), Duration::ZERO);
        assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(header(&shed, "retry-after"), Some("1"));
        assert_eq!(
            header(&shed, mokeql_brand::OVERLOAD_REASON_HEADER),
            Some("queue_full")
        );
        assert_eq!(header(&shed, "server-timing"), Some("total;dur=0.000"));
        assert_eq!(body(shed).await, r#"{"errors":[{"message":"overloaded"}]}"#);
        assert_eq!(admission.waiting(), 2);
        assert_eq!(stub.arrived(), ["0"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_waits_w_is_shed_with_its_wait() {
        let stub = Stub::new();
        let (admission, routes) = routes(&stub, 1, 4, 10);
        let _held = send(&routes, "/graphql", "0").await;
        let shed = routes
            .clone()
            .oneshot(request("/graphql", "1"))
            .await
            .unwrap();
        assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(header(&shed, "retry-after"), Some("1"));
        assert_eq!(
            header(&shed, mokeql_brand::OVERLOAD_REASON_HEADER),
            Some("wait_timeout")
        );
        let timing = timing(&shed);
        assert_eq!(names(&timing), ["admission_wait", "total"]);
        // tokio's paused clock moves in whole milliseconds.
        let waited = timing[0].1;
        assert!(
            (Duration::from_millis(10)..=Duration::from_millis(11)).contains(&waited),
            "{timing:?}"
        );
        assert_eq!(timing[1].1, waited);
        assert_eq!(admission.waiting(), 0);
        assert_eq!(stub.arrived(), ["0"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_waited_gets_the_stage_and_a_longer_total() {
        let stub = Stub::new();
        let (_, routes) = routes(&stub, 1, 4, 10);
        let held = send(&routes, "/graphql", "0").await;
        let waiter = send(&routes, "/graphql", "quick-1").await;
        tokio::time::sleep(Duration::from_millis(4)).await;
        stub.release.notify_one();
        let _ = held.await.unwrap();
        let response = waiter.await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let timing = timing(&response);
        assert_eq!(names(&timing), ["admission_wait", "parse", "total"]);
        let waited = timing[0].1;
        assert!(
            (Duration::from_millis(4)..=Duration::from_millis(5)).contains(&waited),
            "{timing:?}"
        );
        // The stub's own total was 1 ms.
        assert_eq!(timing[2].1, waited + Duration::from_millis(1));
        assert_eq!(header(&response, "retry-after"), None);
    }

    /// A request handed the permit within W but polled only after W gets the
    /// `wait_timeout` `503` with its whole wait, and never reaches the
    /// routes (#173).
    #[tokio::test(start_paused = true)]
    async fn a_request_woken_after_w_gets_the_wait_timeout_503() {
        let stub = Stub::new();
        let (admission, routes) = routes(&stub, 1, 4, 10);
        let held = send(&routes, "/graphql", "0").await;
        let late = routes.clone().oneshot(request("/graphql", "quick-1"));
        let mut late = std::pin::pin!(late);
        assert!(crate::tests::poll_once(late.as_mut()).is_pending());
        assert_eq!(admission.waiting(), 1);
        tokio::time::advance(Duration::from_millis(4)).await;
        stub.release.notify_one();
        assert_eq!(body(held.await.unwrap()).await, "0");
        tokio::time::advance(Duration::from_millis(20)).await;
        let shed = late.await.unwrap();
        assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(header(&shed, "retry-after"), Some("1"));
        assert_eq!(
            header(&shed, mokeql_brand::OVERLOAD_REASON_HEADER),
            Some("wait_timeout")
        );
        let timing = timing(&shed);
        assert_eq!(names(&timing), ["admission_wait", "total"]);
        assert!(timing[0].1 > Duration::from_millis(10), "{timing:?}");
        assert_eq!(stub.arrived(), ["0"]);
        assert_eq!((admission.in_flight(), admission.waiting()), (0, 0));
    }

    /// The response's `Server-Timing` as (name, duration).
    fn timing(response: &Response) -> Vec<(String, Duration)> {
        header(response, "server-timing")
            .expect("server-timing")
            .split(", ")
            .map(|metric| {
                let (name, ms) = metric.split_once(";dur=").expect("name;dur=ms");
                (name.to_owned(), parse_milliseconds(ms).expect("ms"))
            })
            .collect()
    }

    fn names(timing: &[(String, Duration)]) -> Vec<&str> {
        timing.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn an_exempt_route_takes_no_permit_and_is_never_shed() {
        let stub = Stub::new();
        let (admission, routes) = routes(&stub, 1, 0, 10);
        let _held = send(&routes, "/graphql", "0").await;
        let shed = routes
            .clone()
            .oneshot(request("/graphql", "1"))
            .await
            .unwrap();
        assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
        let health = routes
            .clone()
            .oneshot(request("/health", "quick-h"))
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(admission.in_flight(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_permit_is_released_when_the_routes_answer() {
        let stub = Stub::new();
        let (admission, routes) = routes(&stub, 1, 0, 10);
        let ok = routes
            .clone()
            .oneshot(request("/graphql", "quick-0"))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(admission.in_flight(), 0);
        let m = admission.metrics();
        assert_eq!((m.admitted, m.shed_queue_full), (1, 0));
    }

    #[test]
    fn the_wait_goes_first_and_into_total() {
        let mut headers = HeaderMap::new();
        prepend_admission_wait(&mut headers, Duration::from_micros(1_500));
        assert_eq!(headers[SERVER_TIMING], "admission_wait;dur=1.500");
        headers.insert(
            SERVER_TIMING,
            HeaderValue::from_static("authentication_middleware;dur=0.012, total;dur=1.497"),
        );
        prepend_admission_wait(&mut headers, Duration::from_micros(2_003));
        assert_eq!(
            headers[SERVER_TIMING],
            "admission_wait;dur=2.003, authentication_middleware;dur=0.012, total;dur=3.500"
        );
        headers.insert(
            SERVER_TIMING,
            HeaderValue::from_static("parse;dur=0.010, total;dur=1.000, extra;dur=0.500"),
        );
        prepend_admission_wait(&mut headers, Duration::from_micros(250));
        assert_eq!(
            headers[SERVER_TIMING],
            "admission_wait;dur=0.250, parse;dur=0.010, total;dur=1.250, extra;dur=0.500"
        );
    }

    #[test]
    fn milliseconds_read_back_as_written() {
        for us in [0, 12, 1_000, 12_345_678] {
            let mut value = String::new();
            push_metric(&mut value, "x", Duration::from_micros(us));
            let written = value.strip_prefix("x;dur=").unwrap();
            assert_eq!(parse_milliseconds(written), Some(Duration::from_micros(us)));
        }
        assert_eq!(parse_milliseconds("1.5"), None);
    }
}
