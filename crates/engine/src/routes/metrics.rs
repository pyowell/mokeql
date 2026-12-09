//! `GET /metrics` (#166): MokeQL's own code. The node's counters in the
//! Prometheus text format: today the verified-token cache's
//! (`authn_jwt::metrics`). The engine exports no other metrics yet
//! (its OpenTelemetry export carries traces only), so this route is the
//! smallest path to them. Like `/health`, it reads no body and needs no
//! authentication: it names no token, user or role.

use axum::http::header;
use axum::response::IntoResponse;

pub async fn handle_metrics() -> impl IntoResponse {
    let mut body = String::new();
    authn_jwt::metrics::write_prometheus(&mut body);
    (
        [(header::CONTENT_TYPE, authn_jwt::metrics::CONTENT_TYPE)],
        body,
    )
}
