//! `GET /metrics` (#166): MokeQL's own code. The node's counters in the
//! Prometheus text format: the verified-token cache's (`authn_jwt::metrics`),
//! admission control's (`admission::metrics`, ADR 0020 section 7, #164) and
//! the connection bound's (`admission::connections`, section 4, #165).
//! The engine exports no other metrics yet (its OpenTelemetry export
//! carries traces only), so this route is the smallest path to them. Like
//! `/health`, it reads no body, needs no authentication and is exempt from
//! admission control: it names no token, user or role.

use axum::http::header;
use axum::response::IntoResponse;

pub async fn handle_metrics() -> impl IntoResponse {
    let mut body = String::new();
    authn_jwt::metrics::write_prometheus(&mut body);
    crate::admission_control::write_prometheus(&mut body);
    crate::serve::write_prometheus(&mut body);
    (
        [(header::CONTENT_TYPE, authn_jwt::metrics::CONTENT_TYPE)],
        body,
    )
}
