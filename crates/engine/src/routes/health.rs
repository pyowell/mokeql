//! `GET /health` (#175): MokeQL's own code. `200` while the node takes new
//! connections; once it holds as many as its connection bound allows
//! (ADR 0020 section 4, #165), the same `503` a refused connection gets:
//! `Retry-After: 1` and the reason `connection_bound`, with no body. So a
//! balancer's health check, on a connection of its own or a kept-alive one,
//! takes a full node out of rotation instead of seeing it healthy while it
//! refuses every new connection.
//!
//! Admission control's sheds (`queue_full`, `wait_timeout`) do not change
//! it: ADR 0020 sheds overload per request, and a burst should not take a
//! node out of rotation. Like `/metrics` and the metadata routes, `/health`
//! takes no permit; unlike them, a full node answers it `503`, while
//! `/metrics` and the metadata routes stay answered so a full node can be
//! read.

use admission::connections::ConnectionBound;
use admission::{ConnectionRefused, Shed};
use axum::Extension;
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};

/// The node is full if its bound is ([`ConnectionBound::full`], one relaxed
/// load) or this request came on a connection past it, marked
/// [`ConnectionRefused`] by the server, which closes it after the answer.
pub async fn handle_health(refused: Option<Extension<ConnectionRefused>>) -> Response {
    answer(crate::serve::node_bound(), refused.is_some())
}

/// `bound` is `None` until the server has made the node's bound (a router
/// used without `serve`, as some tests do).
fn answer(bound: Option<&ConnectionBound>, refused: bool) -> Response {
    if refused || bound.is_some_and(ConnectionBound::full) {
        let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
        admission::insert_overload_headers(response.headers_mut(), Shed::ConnectionBound);
        response
    } else {
        StatusCode::OK.into_response()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::Arc;

    use http_body_util::BodyExt as _;

    use super::*;

    fn bound(max: usize) -> Arc<ConnectionBound> {
        ConnectionBound::new(NonZeroUsize::new(max).unwrap())
    }

    fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
        response.headers().get(name).map(|v| v.to_str().unwrap())
    }

    async fn assert_full(response: Response) {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(header(&response, "retry-after"), Some("1"));
        assert_eq!(
            header(&response, mokeql_brand::OVERLOAD_REASON_HEADER),
            Some("connection_bound")
        );
        assert!(body_is_empty(response).await);
    }

    async fn body_is_empty(response: Response) -> bool {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        bytes.is_empty()
    }

    #[tokio::test]
    async fn below_the_bound_the_node_is_healthy() {
        let bound = bound(2);
        let _one = bound.try_open();
        let response = answer(Some(&bound), false);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header(&response, "retry-after"), None);
        assert_eq!(
            header(&response, mokeql_brand::OVERLOAD_REASON_HEADER),
            None
        );
        assert!(body_is_empty(response).await);
    }

    #[tokio::test]
    async fn at_the_bound_the_node_is_full() {
        let bound = bound(2);
        let _slots = (bound.try_open(), bound.try_open());
        assert_full(answer(Some(&bound), false)).await;
    }

    /// The bound may have freed a slot since the connection was refused; it
    /// is closed after this answer all the same.
    #[tokio::test]
    async fn on_a_connection_past_the_bound_the_node_is_full() {
        assert_full(answer(Some(&bound(2)), true)).await;
        assert_full(answer(None, true)).await;
    }

    #[tokio::test]
    async fn before_the_server_makes_its_bound_the_node_is_healthy() {
        assert_eq!(answer(None, false).status(), StatusCode::OK);
    }
}
