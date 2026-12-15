// MokeQL modified this upstream file: the auth mode header defaults to X-MokeQL-Auth-Mode, from mokeql-brand; names the command mokeql in --help and --version; adds the migrate subcommand; serves the /mcp route; adds admission control (ADR 0020) and its settings --max-in-flight, --max-queued and --max-queue-wait-ms; serves through hyper-util with a connection bound per node, --max-connections (ADR 0020, section 4); configures request coalescing with --coalesce (ADR 0018) and result caching with --cache (ADR 0008), with opt-in role labels on result-cache metrics (ADR 0020); resolves entitlement files relative to metadata and opts HTTP startup into private preview
use clap::builder::{OsStringValueParser, TypedValueParser as _};
use clap::{CommandFactory, FromArgMatches, Parser};
use engine::{
    StartupError, VERSION, admission_layer_with, get_cors_layer, get_jsonapi_route, get_mcp_route,
    get_metadata_routes,
    internal_flags::{UnstableFeature, resolve_unstable_features},
};
use engine_types::ExposeInternalErrors;
use serde::Serialize;
use std::net;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use tower_http::compression::CompressionLayer;
use tracing_util::{SpanVisibility, add_event_on_active_span, set_attribute_on_active_span};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

static MB: usize = 1_048_576;

static DEFAULT_OTEL_SERVICE_NAME: &str = "ddn-engine";
const DEFAULT_PORT: u16 = 3000;

#[allow(clippy::struct_excessive_bools)] // booleans are pretty useful here
#[derive(Parser, Serialize)]
#[command(name = env!("CARGO_BIN_NAME"), version = VERSION)]
struct ServerOptions {
    /// The path to the OpenDD metadata file, used to construct the schema.
    #[arg(long, value_name = "PATH", env = "METADATA_PATH")]
    metadata_path: PathBuf,
    // Capture the independent approval path once, including on stdio.
    #[arg(skip = std::env::var_os("MOKEQL_APPROVED_RELEASE_FILE").map(PathBuf::from))]
    #[serde(skip)]
    approved_release_file: Option<PathBuf>,
    /// Emergency restart only. UTC Unix milliseconds when rollback was decided.
    #[arg(long, requires = "rollback_probes")]
    #[serde(skip)]
    rollback_decision_ms: Option<u64>,
    /// Private release validation cases for the restored entitlement provider.
    #[arg(long, requires = "rollback_decision_ms")]
    #[serde(skip)]
    rollback_probes: Option<PathBuf>,
    /// An introspection metadata file, served over `/metadata` if provided.
    #[arg(long, value_name = "PATH", env = "INTROSPECTION_METADATA_FILE")]
    introspection_metadata: Option<PathBuf>,
    /// The OpenTelemetry collector endpoint.
    #[arg(long, value_name = "URL", env = "OTLP_ENDPOINT")]
    otlp_endpoint: Option<String>,
    /// The configuration file used for authentication.
    #[arg(long, value_name = "PATH", env = "AUTHN_CONFIG_PATH")]
    authn_config_path: PathBuf,
    /// The host IP on which the server listens, defaulting to all IPv4 and IPv6 addresses.
    #[arg(long, value_name = "HOST", env = "HOST", default_value_t = net::IpAddr::V6(net::Ipv6Addr::UNSPECIFIED))]
    host: net::IpAddr,
    /// The port on which the server listens.
    #[arg(long, value_name = "PORT", env = "PORT", default_value_t = DEFAULT_PORT)]
    port: u16,
    /// Enable CORS. Support preflight request and include related headers in responses.
    #[arg(long, env = "ENABLE_CORS")]
    enable_cors: bool,
    /// The list of allowed origins for CORS. If not provided, all origins are allowed.
    /// Requires `--enable-cors` to be set.
    #[arg(
        long,
        value_name = "ORIGIN_LIST",
        env = "CORS_ALLOW_ORIGIN",
        requires = "enable_cors",
        value_delimiter = ','
    )]
    cors_allow_origin: Vec<String>,
    /// List of internal unstable features to enable, separated by commas
    #[arg(
        long = "unstable-feature",
        value_name = "UNSTABLE_FEATURES",
        env = "UNSTABLE_FEATURES",
        value_delimiter = ','
    )]
    unstable_features: Vec<UnstableFeature>,

    /// Whether internal errors should be shown or censored.
    /// It is recommended to only show errors while developing since internal errors may contain
    /// sensitve information.
    #[arg(long, env = "EXPOSE_INTERNAL_ERRORS")]
    expose_internal_errors: bool,

    /// Log traces to stdout.
    #[arg(long, env = "EXPORT_TRACES_STDOUT")]
    export_traces_stdout: bool,

    /// Service name output in OpenTelemetry traces
    #[arg(long, env = "OTEL_SERVICE_NAME")]
    otel_service_name: Option<String>,

    /// The name of the header used to specify the auth mode when using alternative Auth Modes.
    /// Defaults to "X-MokeQL-Auth-Mode" if not specified.
    #[arg(long, env = "AUTH_MODE_HEADER", default_value = mokeql_brand::AUTH_MODE_HEADER)]
    auth_mode_header: String,

    /// Maximum size of response for NDC responses in bytes
    #[arg(long, value_name = "NDC_RESPONSE_SIZE_LIMIT in bytes", env = "NDC_RESPONSE_SIZE_LIMIT", default_value_t = 30 * MB)]
    ndc_response_size_limit: usize,

    /// Share identical connector queries while they are in flight.
    /// Only the exact value "off" disables request coalescing.
    #[arg(
        long,
        env = "MOKEQL_COALESCE",
        default_value = "on",
        action = clap::ArgAction::Set,
        value_parser = OsStringValueParser::new().map(|value| value != "off")
    )]
    coalesce: bool,

    /// Allow metadata CachePolicy for MCP reads. Only the exact value "off" disables it.
    #[arg(
        long,
        env = "MOKEQL_CACHE",
        default_value = "on",
        action = clap::ArgAction::Set,
        value_parser = OsStringValueParser::new().map(|value| value != "off")
    )]
    cache: bool,

    /// Include configured role names in result-cache counters. Enable only
    /// when a network allow list or authentication protects /metrics.
    #[arg(
        long,
        env = "MOKEQL_METRICS_ROLE_LABELS",
        default_value = "off",
        action = clap::ArgAction::Set,
        value_parser = clap::builder::PossibleValuesParser::new(["off", "on"]).map(|value| value == "on")
    )]
    metrics_role_labels: bool,

    /// Maximum size of request body in bytes
    #[arg(long, value_name = "REQUEST_BODY_LIMIT in bytes", env = "REQUEST_BODY_LIMIT", default_value_t = 10 * MB)]
    request_body_limit: usize,

    // Connection settings (ADR 0020, section 4). Their names are provisional
    // until operator settings are named (ADR 0020, open question 5).
    /// The most connections the node holds open at once. Past it, a new
    /// connection's first request is answered 503 with Retry-After and the
    /// connection is closed. 0 is rejected (it does not mean unlimited): raise
    /// the bound to allow more connections, and the open-files limit with it.
    #[arg(
        long,
        value_name = "COUNT",
        env = "MOKEQL_MAX_CONNECTIONS",
        default_value_t = engine::DEFAULT_MAX_CONNECTIONS,
        value_parser = engine::parse_max_connections
    )]
    max_connections: NonZeroUsize,

    // Admission control settings (ADR 0020, section 7): L, Q and W. Their
    // names are provisional until operator settings are named (ADR 0020,
    // open question 5).
    #[command(flatten)]
    #[serde(flatten)]
    admission: engine::AdmissionSettings,
}

impl ServerOptions {
    fn approval_notice(&self) -> &'static str {
        if self.approved_release_file.is_some() {
            ", release approval matched"
        } else {
            ""
        }
    }
}

mod mcp_stdio;

/// What the command line asks for: run the engine (no subcommand), or one of
/// MokeQL's subcommands.
enum CommandLine {
    Serve(Box<ServerOptions>),
    /// `mokeql migrate`: convert metadata written for the upstream engine
    /// (ADR 0011).
    Migrate(mokeql_migrate::Args),
    Release(engine::release::Args),
    #[cfg(all(unix, feature = "private-preview"))]
    Preview(engine::preview::Args),
    McpStdio(mcp_stdio::Args),
}

/// Parses the command line. The engine's options are required only without
/// a subcommand, so `mokeql migrate` needs none of them.
fn parse_command_line() -> CommandLine {
    let mut command = ServerOptions::command()
        .subcommand(mokeql_migrate::Args::command())
        .subcommand(engine::release::Args::command())
        .subcommand(mcp_stdio::Args::command())
        .subcommand_negates_reqs(true)
        .disable_help_subcommand(true);
    #[cfg(all(unix, feature = "private-preview"))]
    {
        command = command.subcommand(engine::preview::Args::command());
    }
    let matches = command.get_matches_mut();
    let parsed = match matches.subcommand() {
        #[cfg(all(unix, feature = "private-preview"))]
        Some(("preview", args)) => {
            engine::preview::Args::from_arg_matches(args).map(CommandLine::Preview)
        }
        Some(("release", args)) => {
            engine::release::Args::from_arg_matches(args).map(CommandLine::Release)
        }
        Some(("mcp-stdio", args)) => {
            mcp_stdio::Args::from_arg_matches(args).map(CommandLine::McpStdio)
        }
        Some((_, migrate)) => {
            mokeql_migrate::Args::from_arg_matches(migrate).map(CommandLine::Migrate)
        }
        None => ServerOptions::from_arg_matches(&matches)
            .map(Box::new)
            .map(CommandLine::Serve),
    };
    parsed.unwrap_or_else(|error| error.format(&mut command).exit())
}

#[tokio::main]
#[allow(clippy::print_stdout)]
async fn main() {
    let server_options = match parse_command_line() {
        CommandLine::Serve(server_options) => server_options,
        CommandLine::Migrate(args) => std::process::exit(mokeql_migrate::main(&args)),
        #[cfg(all(unix, feature = "private-preview"))]
        CommandLine::Preview(args) => {
            match args.run().await {
                Ok(output) => println!("{output}"),
                Err(reason) => {
                    println!("{reason}");
                    std::process::exit(1);
                }
            }
            return;
        }
        CommandLine::Release(args) => {
            let result = args.run().await;
            println!("{}", result.as_deref().unwrap_or_else(|class| class));
            std::process::exit(i32::from(result.is_err()));
        }
        CommandLine::McpStdio(args) => return mcp_stdio::run(args).await,
    };
    let export_traces_stdout = if server_options.export_traces_stdout {
        tracing_util::ExportTracesStdout::Enable
    } else {
        tracing_util::ExportTracesStdout::Disable
    };

    let otel_service_name = match &server_options.otel_service_name {
        Some(otel_service_name) => otel_service_name,
        None => DEFAULT_OTEL_SERVICE_NAME,
    };

    tracing_util::initialize_tracing(
        server_options.otlp_endpoint.as_deref(),
        otel_service_name.to_string(),
        Some(VERSION),
        tracing_util::PropagateBaggage::Disable,
        export_traces_stdout,
    )
    .unwrap();

    let result = tracing_util::global_tracer()
        .in_span_async(
            "app init",
            "App initialization",
            SpanVisibility::Internal,
            || Box::pin(start_engine(&server_options)),
        )
        .await;

    tracing_util::shutdown_tracer();
    if let Err(e) = result {
        println!("Error while starting up the engine: {e}");
        std::process::exit(1);
    }
}

fn load_state(server: &ServerOptions) -> Result<engine::EngineState, StartupError> {
    load_state_for_http(server, None)
}

fn load_state_for_http(
    server: &ServerOptions,
    preview: Option<&mut Option<engine::preview::Generation>>,
) -> Result<engine::EngineState, StartupError> {
    let metadata_resolve_configuration = metadata_resolve::configuration::Configuration {
        unstable_features: resolve_unstable_features(&server.unstable_features),
    };

    let expose_internal_errors = if server.expose_internal_errors {
        ExposeInternalErrors::Expose
    } else {
        ExposeInternalErrors::Censor
    };

    let raw_auth_config =
        std::fs::read_to_string(&server.authn_config_path).expect("could not read auth config");
    let opendd_metadata_json =
        std::fs::read_to_string(&server.metadata_path).expect("could not read metadata");

    let mut publication = engine::release::Publication::new(
        &server.metadata_path,
        server.approved_release_file.as_deref(),
    );
    if let Some(slot) = preview {
        publication = publication.capture(slot);
    }
    if let Some(probes) = &server.rollback_probes {
        publication = publication.rollback(probes);
    }
    let mut state = engine::EngineState::from_metadata_at(
        &opendd_metadata_json,
        publication,
        &raw_auth_config,
        &metadata_resolve_configuration,
        expose_internal_errors,
        server.auth_mode_header.clone(),
        server.ndc_response_size_limit,
        server.cache,
    )
    .map_err(StartupError::ReadSchema)?;

    if !server.coalesce {
        state.http_context.ndc_flights = None;
    }
    Ok(state)
}

mod reload;
mod rollback;

#[allow(clippy::print_stdout)]
async fn start_engine(server: &ServerOptions) -> Result<(), StartupError> {
    let deadline = server
        .rollback_decision_ms
        .map(rollback::Deadline::new)
        .transpose()?;
    // Never inspect this setting in stdio or a release command.
    let path = std::env::var_os("MOKEQL_PREVIEW_CONFIG").map(PathBuf::from);
    let mut prepared = None;
    let state = load_state_for_http(
        server,
        path.as_ref()
            .filter(|_| cfg!(all(unix, feature = "private-preview")))
            .map(|_| &mut prepared),
    )?;
    let introspection = match &server.introspection_metadata {
        Some(path) => Some(get_metadata_routes(path).await?),
        None => None,
    };

    let (mut app, shutdown) = reload::install(
        server,
        state,
        introspection,
        path.map(|path| (path, prepared)),
    )?;

    // If `--enable-cors` is specified, we add a CORS layer to the app.
    if server.enable_cors {
        app = app.layer(get_cors_layer(&server.cors_allow_origin));
    }

    // Add compression layer to support zstd and gzip response compression
    // Use fastest compression level (1) based on experiments in crates/cloud/build-artifacts/src/encode.rs
    // which showed level 1 provides good compression with minimal performance impact
    // NOTE: Fastest can't be used here, see: https://github.com/tower-rs/tower-http/issues/590
    app = app.layer(CompressionLayer::new().quality(tower_http::CompressionLevel::Precise(1)));

    let address = net::SocketAddr::new(server.host, server.port);
    if let Some(deadline) = &deadline {
        deadline.check()?;
    }
    let log = format!("starting server on {address}{}", server.approval_notice());
    println!("{log}");
    add_event_on_active_span(log);

    set_attribute_on_active_span(
        tracing_util::AttributeVisibility::Internal,
        "server_options",
        serde_json::to_string_pretty(server).unwrap_or_else(|err| err.to_string()),
    );

    // Serve it with hyper-util on `addr`, under the connection bound (ADR
    // 0020, section 4).
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();

    // Binding or startup diagnostics can stall. Never accept a late restore.
    if let Some(deadline) = deadline {
        deadline.check()?;
    }
    engine::serve(
        listener,
        app,
        engine::node_connection_bound(server.max_connections),
        shutdown,
    )
    .await
    .unwrap();

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_flights(extra: &[&str]) -> bool {
        // Exercise the default even on a node with MOKEQL_COALESCE set.
        let matches = ServerOptions::command()
            .mut_arg("coalesce", |arg| arg.env(None::<&str>))
            .try_get_matches_from(
                [
                    "mokeql",
                    "--metadata-path",
                    "tests/mokeql_names/metadata.json",
                    "--authn-config-path",
                    "tests/mokeql_names/auth_config.json",
                ]
                .into_iter()
                .chain(extra.iter().copied()),
            )
            .unwrap();
        let options = ServerOptions::from_arg_matches(&matches).unwrap();
        load_state(&options)
            .unwrap()
            .http_context
            .ndc_flights
            .is_some()
    }

    #[test]
    fn metrics_role_labels_reject_unknown_values() {
        for value in ["ON", "true", "1", ""] {
            let error = ServerOptions::try_parse_from([
                "mokeql",
                "--metadata-path",
                "metadata.json",
                "--authn-config-path",
                "auth.json",
                "--metrics-role-labels",
                value,
            ])
            .err()
            .expect("only on or off are valid");
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
        }
    }

    #[test]
    fn only_exact_off_disables_result_cache() {
        let command = ServerOptions::command();
        let arg = command
            .get_arguments()
            .find(|a| a.get_id() == "cache")
            .unwrap();
        assert_eq!(arg.get_env(), Some(std::ffi::OsStr::new("MOKEQL_CACHE")));
        for (value, enabled) in [("off", false), ("OFF", true), ("false", true), ("on", true)] {
            let options = ServerOptions::try_parse_from([
                "mokeql",
                "--metadata-path",
                "metadata.json",
                "--authn-config-path",
                "auth.json",
                "--cache",
                value,
            ])
            .unwrap();
            assert_eq!(options.cache, enabled);
        }
    }

    #[test]
    fn coalescing_has_its_own_environment_variable() {
        let command = ServerOptions::command();
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_id() == "coalesce")
            .unwrap();
        assert_eq!(arg.get_env(), Some(std::ffi::OsStr::new("MOKEQL_COALESCE")));
    }

    #[test]
    fn coalescing_is_on_by_default() {
        assert!(has_flights(&[]));
    }

    #[test]
    fn only_lowercase_off_disables_coalescing() {
        for value in ["on", "OFF", "false", "0", ""] {
            assert!(has_flights(&["--coalesce", value]), "{value:?}");
        }
    }

    #[test]
    fn coalesce_off_leaves_no_flights() {
        assert!(!has_flights(&["--coalesce", "off"]));
    }
}
