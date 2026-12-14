//! `GET /metrics` (#166): MokeQL's own code. The node's counters in the
//! Prometheus text format: the verified-token cache's (`authn_jwt::metrics`),
//! admission control's (`admission::metrics`, ADR 0020 section 7, #164), request coalescing's
//! (`coalesce::ndc`, ADR 0018, #84) and
//! the connection bound's (`admission::connections`, section 4, #165).
//! The engine exports no other metrics yet (its OpenTelemetry export
//! carries traces only), so this route is the smallest path to them. Like
//! `/health`, it reads no body, needs no authentication and is exempt from
//! admission control. Result-cache labels name configured models and, only
//! by explicit opt-in, roles. They never include tokens or session values.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;

#[derive(Clone)]
pub(super) struct Metrics {
    pub auth: Arc<crate::state::ResolvedAuthConfig>,
    pub flights: Option<Arc<coalesce::ndc::NdcFlights>>,
    pub cache: Option<Arc<mcp::ResultCache>>,
    pub role_labels: bool,
}

pub(super) async fn handle_metrics(State(metrics): State<Metrics>) -> impl IntoResponse {
    let mut body = String::new();
    authn_jwt::metrics::write_prometheus(&mut body);
    metrics.auth.write_entitlement_metrics(&mut body);
    crate::admission_control::write_prometheus(&mut body);
    crate::serve::write_prometheus(&mut body);
    crate::serve::audit::write_prometheus(&mut body);
    let failures = crate::write_journal::failures();
    if failures != 0 {
        writeln!(body, "# TYPE mokeql_write_audit_failures_total counter").unwrap();
        writeln!(body, "mokeql_write_audit_failures_total {failures}").unwrap();
    }
    if let Some(cache) = metrics.cache {
        cache.write_prometheus(&mut body, metrics.role_labels);
    }
    if let Some(flights) = metrics.flights {
        let counts = flights.counts();
        for (role, count) in [("led", counts.led), ("joined", counts.joined)] {
            writeln!(body, "# TYPE mokeql_ndc_flights_{role}_total counter").unwrap();
            writeln!(body, "mokeql_ndc_flights_{role}_total {count}").unwrap();
        }
    }
    (
        [(header::CONTENT_TYPE, authn_jwt::metrics::CONTENT_TYPE)],
        body,
    )
}
