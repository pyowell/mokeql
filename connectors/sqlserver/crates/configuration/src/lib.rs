// MokeQL modified this upstream file: load the unchanged secret module from connection_secret.rs so the boat private-file guard can distinguish Rust source
mod configuration;
pub mod environment;
mod error;
pub mod introspection;
#[path = "connection_secret.rs"]
pub mod secret;
pub mod uri;
pub mod version1;

pub use error::Error;
pub use uri::ConnectionUri;

pub use configuration::{
    CONFIGURATION_FILENAME, CONFIGURATION_JSONSCHEMA_FILENAME, DEFAULT_CONNECTION_URI_VARIABLE,
};

pub use version1::{
    configure, create_state, occurring_scalar_types, validate_raw_configuration, Configuration,
    InitializationError, RawConfiguration, State,
};
