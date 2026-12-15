// MokeQL modified this upstream file: adds the /mcp route; adds admission control on the request routes (ADR 0020); serves through hyper-util with a connection bound per node (ADR 0020, section 4), and exposes the write journal and private preview listener
mod admission_control;
mod cors;
pub mod internal_flags;
mod mcp_route;
mod middleware;

mod routes;
mod serve;
mod state;
mod types;
pub mod write_journal;
pub use admission_control::{AdmissionSettings, admission_layer, admission_layer_with};
pub use cors::build_cors_layer;
pub use mcp_route::{get_mcp_route, owner};
pub use middleware::{
    authentication_middleware, explain_request_tracing_middleware,
    graphql_request_tracing_middleware, plugins_middleware,
};
pub use routes::{get_base_routes, get_cors_layer, get_jsonapi_route, get_metadata_routes};
pub use serve::{
    DEFAULT_MAX_CONNECTIONS, HTTP2_KEEP_ALIVE_INTERVAL, HTTP2_KEEP_ALIVE_TIMEOUT,
    HTTP2_MAX_CONCURRENT_STREAMS, REFUSED_CONNECTION_TIMEOUT, node_connection_bound,
    parse_max_connections, serve,
};
pub use state::{build_state, issuer_lookup, preview, print_warnings, release, resolve_metadata};
pub use types::{EngineState, RequestType, StartupError};

// This is set by the build.rs script.
/// The version of the v3-engine release.
pub static VERSION: &str = env!(
    "CARGO_V3_ENGINE_VERSION",
    "Unable to start engine: unable to fetch the current git hash to use as version in traces"
);
