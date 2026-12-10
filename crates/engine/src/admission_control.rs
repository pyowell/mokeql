//! Admission control on the engine's routes (ADR 0020, section 7): the
//! `admission` crate's layer, with which paths are exempt and how each
//! route's `503` looks, and its bounds as engine settings.

use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Arc, OnceLock};

use admission::settings::{
    DEFAULT_IN_FLIGHT, DEFAULT_QUEUE, DEFAULT_WAIT_MS, parse_in_flight, parse_queue, parse_wait_ms,
};
use admission::{
    Admission, AdmissionLayer, LIMITS, Limits, OVERLOADED_MESSAGE, Shed, ShedResponse,
};
use axum::http::{StatusCode, Uri};
use axum::response::Response;
use engine_types::MiddlewareError;

/// The paths that take no permit and are never shed: health, the node's
/// metrics, and the metadata routes when `--introspection-metadata` serves
/// them. Health answers `503` only for the connection bound
/// (`routes/health.rs`, #175), never for admission's sheds.
const EXEMPT: [&str; 4] = ["/health", "/metrics", "/metadata", "/metadata-hash"];

/// Admission control's bounds, L, Q and W (ADR 0020, section 7), as flags
/// and environment variables of the engine. Their names are provisional
/// until operator settings are named (ADR 0020, open question 5). A value of
/// 0 is rejected at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::Args, serde::Serialize)]
pub struct AdmissionSettings {
    /// The most requests the node serves at once (L). Past it, a request
    /// waits for admission in a queue; 0 is rejected.
    #[arg(
        long,
        value_name = "COUNT",
        env = "MOKEQL_MAX_IN_FLIGHT",
        default_value_t = DEFAULT_IN_FLIGHT,
        value_parser = parse_in_flight
    )]
    pub max_in_flight: NonZeroUsize,
    /// The most requests that may wait for admission at once (Q). Past it, a
    /// request is answered 503 with Retry-After at once; 0 is rejected (it
    /// does not mean unlimited).
    #[arg(
        long,
        value_name = "COUNT",
        env = "MOKEQL_MAX_QUEUED",
        default_value_t = DEFAULT_QUEUE,
        value_parser = parse_queue
    )]
    pub max_queued: NonZeroUsize,
    /// The longest a request waits for admission, in milliseconds (W). A
    /// request not admitted by then is answered 503 with Retry-After; 0 is
    /// rejected.
    #[arg(
        long,
        value_name = "MILLISECONDS",
        env = "MOKEQL_MAX_QUEUE_WAIT_MS",
        default_value_t = DEFAULT_WAIT_MS,
        value_parser = parse_wait_ms
    )]
    pub max_queue_wait_ms: NonZeroU64,
}

impl AdmissionSettings {
    /// The bounds these settings give.
    pub const fn limits(&self) -> Limits {
        Limits::of(self.max_in_flight, self.max_queued, self.max_queue_wait_ms)
    }
}

/// The node's admission control: the layer's, which `/metrics` reads.
static ADMISSION: OnceLock<Arc<Admission>> = OnceLock::new();

/// The node's admission control, made with `limits` the first time.
fn node_admission(limits: Limits) -> &'static Arc<Admission> {
    ADMISSION.get_or_init(|| Admission::new(limits))
}

fn admission() -> &'static Arc<Admission> {
    node_admission(LIMITS)
}

/// The layer, outermost on the request routes (`bin/engine/main.rs`), with
/// the node's bounds: `limits` if this is the first call, else those it
/// was made with. The node has one admission control, which `/metrics`
/// reports.
pub fn admission_layer_with(limits: Limits) -> AdmissionLayer {
    let admission = node_admission(limits);
    // The settings must not be lost to an earlier call with other limits.
    debug_assert_eq!(admission.limits(), limits, "admission control made twice");
    AdmissionLayer::new(Arc::clone(admission), classify)
}

/// [`admission_layer_with`] the defaults ([`admission::LIMITS`]).
pub fn admission_layer() -> AdmissionLayer {
    admission_layer_with(LIMITS)
}

/// Appends the node's admission metrics to `/metrics`' text.
pub(crate) fn write_prometheus(out: &mut String) {
    admission::metrics::render(&admission().metrics(), out);
}

/// `None` for an exempt path; else the path's `503`: a JSON-RPC error on
/// `/mcp`, a GraphQL error everywhere else (`/graphql`, JSON:API, explain).
fn classify(uri: &Uri) -> Option<ShedResponse> {
    let path = uri.path();
    if EXEMPT.contains(&path) {
        None
    } else if path == crate::mcp_route::PATH {
        Some(mcp_overloaded)
    } else {
        Some(graphql_overloaded)
    }
}

fn overloaded() -> MiddlewareError {
    MiddlewareError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: OVERLOADED_MESSAGE.to_owned(),
        is_internal: false,
    }
}

/// `{"errors":[{"message": …}]}`, as the GraphQL routes' middleware errors.
fn graphql_overloaded(_: Shed) -> Response {
    graphql_frontend::build_state_with_middleware_error_converter(()).handle_error(overloaded())
}

/// A JSON-RPC error with no id and the server-defined code
/// [`mcp::OVERLOADED`] (-32001), decided by Paul for #164.
fn mcp_overloaded(_: Shed) -> Response {
    mcp::overloaded_response(overloaded())
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::{get, post};
    use http_body_util::BodyExt as _;
    use tokio::sync::Notify;
    use tower::ServiceExt as _;

    use super::*;

    /// Every route of the app the layer sees, with a handler that holds its
    /// permit until `release` is notified on `/graphql`.
    fn app(admission: Arc<Admission>, release: Arc<Notify>) -> Router {
        let held = move || {
            let release = Arc::clone(&release);
            async move {
                release.notified().await;
                "held"
            }
        };
        Router::new()
            .route("/graphql", post(held))
            .route("/mcp", post(|| async { "mcp" }))
            .route("/v1/rest/Album", get(|| async { "rest" }))
            .route("/health", get(crate::routes::health::handle_health))
            .route("/metrics", get(|| async { "metrics" }))
            .route("/metadata", get(|| async { "metadata" }))
            .route("/metadata-hash", get(|| async { "hash" }))
            .layer(AdmissionLayer::new(admission, classify))
    }

    fn request(method: &str, path: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap()
    }

    /// An app whose one permit is held by a `/graphql` request and whose
    /// queue holds nothing, so every other admitted request is shed.
    async fn full_app() -> (
        Router,
        tokio::task::JoinHandle<Result<Response, Infallible>>,
    ) {
        let admission = Admission::new(admission::Limits {
            in_flight: 1,
            queue: 0,
            wait: std::time::Duration::from_millis(10),
        });
        let app = app(Arc::clone(&admission), Arc::new(Notify::new()));
        let holder = tokio::spawn(app.clone().oneshot(request("POST", "/graphql")));
        while admission.in_flight() == 0 {
            tokio::task::yield_now().await;
        }
        (app, holder)
    }

    async fn json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).expect("a JSON body")
    }

    fn assert_overloaded_headers(response: &Response) {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let header = |name: &str| response.headers().get(name).map(|v| v.to_str().unwrap());
        assert_eq!(header("retry-after"), Some("1"));
        assert_eq!(
            header(mokeql_brand::OVERLOAD_REASON_HEADER),
            Some("queue_full")
        );
        assert!(
            response.headers().keys().all(|name| !name
                .as_str()
                .starts_with(mokeql_brand::UPSTREAM_NAME_PREFIX)),
            "{:?}",
            response.headers()
        );
    }

    #[tokio::test]
    async fn graphql_and_json_api_get_a_graphql_error() {
        let (app, _holder) = full_app().await;
        for (method, path) in [("POST", "/graphql"), ("GET", "/v1/rest/Album")] {
            let response = app.clone().oneshot(request(method, path)).await.unwrap();
            assert_overloaded_headers(&response);
            let body = json(response).await;
            assert_eq!(
                body["errors"],
                serde_json::json!([{"message": OVERLOADED_MESSAGE}]),
                "{path}: {body}"
            );
        }
    }

    #[tokio::test]
    async fn mcp_gets_a_json_rpc_error_with_no_id() {
        let (app, _holder) = full_app().await;
        let response = app.oneshot(request("POST", "/mcp")).await.unwrap();
        assert_overloaded_headers(&response);
        let body = json(response).await;
        assert_eq!(body["jsonrpc"], "2.0", "{body}");
        assert_eq!(body["id"], serde_json::Value::Null, "{body}");
        assert_eq!(body["error"]["message"], OVERLOADED_MESSAGE, "{body}");
        assert_eq!(body["error"]["code"], mcp::OVERLOADED, "{body}");
        assert_eq!(mcp::OVERLOADED, -32001);
    }

    /// The first request of a connection past the connection bound
    /// (`crate::serve`) gets the same `503` in its route's shape, with the
    /// reason `connection_bound`, though permits are free; an exempt path is
    /// served.
    #[tokio::test]
    async fn a_request_past_the_connection_bound_gets_the_503_of_its_route() {
        let app = app(Admission::new(LIMITS), Arc::new(Notify::new()));
        let refused = |method, path| {
            let mut request = request(method, path);
            request
                .extensions_mut()
                .insert(admission::ConnectionRefused);
            request
        };
        for path in ["/graphql", "/mcp"] {
            let response = app.clone().oneshot(refused("POST", path)).await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let header = |name: &str| response.headers().get(name).map(|v| v.to_str().unwrap());
            assert_eq!(header("retry-after"), Some("1"));
            assert_eq!(
                header(mokeql_brand::OVERLOAD_REASON_HEADER),
                Some("connection_bound")
            );
            let body = json(response).await;
            if path == "/mcp" {
                assert_eq!(body["error"]["code"], mcp::OVERLOADED, "{body}");
            } else {
                assert_eq!(body["errors"][0]["message"], OVERLOADED_MESSAGE, "{body}");
            }
        }
        // `/health` says the node is full (#175); the others are served.
        let health = app
            .clone()
            .oneshot(refused("GET", "/health"))
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            health.headers()[mokeql_brand::OVERLOAD_REASON_HEADER],
            "connection_bound"
        );
        for path in ["/metrics", "/metadata", "/metadata-hash"] {
            let response = app.clone().oneshot(refused("GET", path)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
    }

    /// A node shedding by admission control (`queue_full` here) still
    /// answers `/health` with `200` while it is below its connection bound:
    /// overload is shed per request, not by taking the node out of rotation
    /// (#175).
    #[tokio::test]
    async fn a_node_shedding_by_admission_is_still_healthy() {
        let bound = crate::node_connection_bound(crate::DEFAULT_MAX_CONNECTIONS);
        assert!(!bound.full());
        let (app, _holder) = full_app().await;
        let shed = app
            .clone()
            .oneshot(request("POST", "/graphql"))
            .await
            .unwrap();
        assert_overloaded_headers(&shed);
        let health = app.oneshot(request("GET", "/health")).await.unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        assert!(
            !health
                .headers()
                .contains_key(mokeql_brand::OVERLOAD_REASON_HEADER)
        );
    }

    #[tokio::test]
    async fn health_metrics_and_metadata_are_exempt() {
        let (app, _holder) = full_app().await;
        for path in EXEMPT {
            let response = app.clone().oneshot(request("GET", path)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
    }

    #[test]
    fn the_engine_uses_the_proposed_limits() {
        assert_eq!(admission().limits(), LIMITS);
    }

    /// The settings as the engine binary flattens them into its options.
    #[derive(Debug, clap::Parser)]
    struct Options {
        #[command(flatten)]
        admission: AdmissionSettings,
    }

    fn parse(args: &[&str]) -> Result<Limits, clap::Error> {
        use clap::Parser as _;
        Options::try_parse_from(std::iter::once("mokeql").chain(args.iter().copied()))
            .map(|options| options.admission.limits())
    }

    #[test]
    fn without_settings_the_limits_are_the_defaults() {
        assert_eq!(parse(&[]).unwrap(), LIMITS);
    }

    #[test]
    fn each_setting_sets_its_bound() {
        assert_eq!(
            parse(&[
                "--max-in-flight",
                "96",
                "--max-queued",
                "128",
                "--max-queue-wait-ms",
                "5"
            ])
            .unwrap(),
            Limits {
                in_flight: 96,
                queue: 128,
                wait: std::time::Duration::from_millis(5),
            }
        );
        let only_l = parse(&["--max-in-flight=64"]).unwrap();
        assert_eq!((only_l.in_flight, only_l.queue), (64, LIMITS.queue));
    }

    #[test]
    fn zero_and_what_is_not_a_number_are_rejected_at_start() {
        for flag in ["--max-in-flight", "--max-queued", "--max-queue-wait-ms"] {
            for value in ["0", "-1", "ten"] {
                let error = parse(&[&format!("{flag}={value}")]).unwrap_err();
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::ValueValidation,
                    "{flag} {value}: {error}"
                );
            }
        }
        let zero = parse(&["--max-queue-wait-ms", "0"])
            .unwrap_err()
            .to_string();
        assert!(zero.contains("0 is not allowed"), "{zero}");
    }

    #[test]
    fn each_setting_has_its_environment_variable() {
        use clap::CommandFactory as _;
        let command = Options::command();
        let env: Vec<(&str, Option<&str>)> = command
            .get_arguments()
            .map(|arg| {
                (
                    arg.get_id().as_str(),
                    arg.get_env().and_then(|env| env.to_str()),
                )
            })
            .collect();
        assert_eq!(
            env,
            [
                ("max_in_flight", Some("MOKEQL_MAX_IN_FLIGHT")),
                ("max_queued", Some("MOKEQL_MAX_QUEUED")),
                ("max_queue_wait_ms", Some("MOKEQL_MAX_QUEUE_WAIT_MS")),
            ]
        );
    }

    #[test]
    fn metrics_carry_the_nodes_admission_counters() {
        let mut out = String::new();
        write_prometheus(&mut out);
        for family in [
            "# TYPE mokeql_admission_in_flight gauge",
            "# TYPE mokeql_admission_shed_total counter",
            "# TYPE mokeql_admission_wait_seconds histogram",
        ] {
            assert!(out.contains(family), "{out}");
        }
    }
}
