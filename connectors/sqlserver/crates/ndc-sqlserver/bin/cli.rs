// MokeQL modified this upstream file: adapt ndc-sdk-rs v0.5.0 default_main.rs (15840777b3700112a508bb116f1131804e800c13) for MOKEQL_* settings, hide the token and reuse the SDK router
use std::path::PathBuf;
use std::{io, net};

use clap::{Parser, Subcommand};
use ndc_sdk::check_health;
use ndc_sdk::connector::{Connector, ConnectorSetup, ErrorResponse, Result};
use ndc_sdk::default_main::create_router;
use ndc_sdk::state::init_server_state;
use ndc_sdk::tracing::init_tracing;
use ndc_sdk_core::schema::{get_capabilities, print_schema_and_capabilities};

#[derive(Parser)]
#[command(name = "mokeql-sqlserver")]
struct CliArgs {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Subcommand)]
enum Command {
    #[command()]
    Serve(ServeCommand),
    #[command()]
    PrintSchemaAndCapabilities(PrintSchemaAndCapabilitiesCommand),
    #[command()]
    Test(TestCommand),
    #[command()]
    Replay(ReplayCommand),
    #[command()]
    Bench(BenchCommand),
    #[command()]
    CheckHealth(CheckHealthCommand),
}

#[derive(Clone, Parser)]
struct ServeCommand {
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(long, value_name = "ENDPOINT", env = "OTEL_EXPORTER_OTLP_ENDPOINT")]
    otlp_endpoint: Option<String>,
    #[arg(
        long,
        value_name = "HOST IP",
        env = "MOKEQL_CONNECTOR_HOST",
        // listen on "::" defaulting to all IPv4 and IPv6 addresses
        default_value_t = net::IpAddr::V6(net::Ipv6Addr::UNSPECIFIED),
    )]
    host: net::IpAddr,
    #[arg(
        long,
        value_name = "PORT",
        env = "MOKEQL_CONNECTOR_PORT",
        default_value_t = 8080
    )]
    port: u16,
    #[arg(
        long,
        value_name = "TOKEN",
        env = "MOKEQL_SERVICE_TOKEN_SECRET",
        hide_env_values = true
    )]
    service_token_secret: Option<String>,
    #[arg(long, value_name = "NAME", env = "OTEL_SERVICE_NAME")]
    service_name: Option<String>,
    #[arg(long, value_name = "MAX_REQUEST_SIZE", env = "MOKEQL_MAX_REQUEST_SIZE")]
    max_request_size: Option<usize>,
}

#[derive(Clone, Parser)]
struct PrintSchemaAndCapabilitiesCommand {
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
}

#[derive(Clone, Parser)]
struct TestCommand {
    #[arg(long, value_name = "SEED", env = "SEED")]
    seed: Option<String>,
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_SNAPSHOTS_DIR")]
    snapshots_dir: Option<PathBuf>,
    #[arg(long, help = "Turn off validations for query responses")]
    no_validate_responses: bool,
}

#[derive(Clone, Parser)]
struct ReplayCommand {
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_SNAPSHOTS_DIR")]
    snapshots_dir: PathBuf,
    #[arg(long, help = "Turn off validations for query responses")]
    no_validate_responses: bool,
}

#[derive(Clone, Parser)]
struct BenchCommand {
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(
        long,
        value_name = "COUNT",
        help = "the number of samples to collect per test",
        default_value = "100"
    )]
    samples: u32,
    #[arg(
        long,
        value_name = "TOLERANCE",
        help = "tolerable deviation from previous report, in standard deviations from the mean"
    )]
    tolerance: Option<f64>,
    #[arg(long, value_name = "DIRECTORY", env = "MOKEQL_SNAPSHOTS_DIR")]
    snapshots_dir: PathBuf,
}

#[derive(Clone, Parser)]
struct CheckHealthCommand {
    #[arg(long, value_name = "HOST")]
    host: Option<String>,
    #[arg(
        long,
        value_name = "PORT",
        env = "MOKEQL_CONNECTOR_PORT",
        default_value_t = 8080
    )]
    port: u16,
}

pub async fn default_main_with<Setup>(setup: Setup) -> Result<()>
where
    Setup: ConnectorSetup,
    Setup::Connector: Connector + 'static,
    <Setup::Connector as Connector>::Configuration: Clone,
    <Setup::Connector as Connector>::State: Clone,
{
    let CliArgs { command } = CliArgs::parse();

    match command {
        Command::Serve(serve_command) => serve(setup, serve_command).await,
        Command::PrintSchemaAndCapabilities(command) => {
            let mut stdout = io::stdout().lock();
            print_schema_and_capabilities(setup, &command.configuration, &mut stdout).await
        }
        Command::CheckHealth(check_health_command) => check_health(check_health_command).await,
        Command::Test(test_command) => Ok(ndc_test_commands::test(setup, test_command).await?),
        Command::Bench(bench_command) => Ok(ndc_test_commands::bench(setup, bench_command).await?),
        Command::Replay(replay_command) => {
            Ok(ndc_test_commands::replay(setup, replay_command).await?)
        }
    }
}

async fn serve<Setup>(setup: Setup, serve_command: ServeCommand) -> Result<()>
where
    Setup: ConnectorSetup,
    Setup::Connector: Connector + 'static,
    <Setup::Connector as Connector>::Configuration: Clone,
    <Setup::Connector as Connector>::State: Clone,
{
    init_tracing(
        serve_command.service_name.as_deref(),
        serve_command.otlp_endpoint.as_deref(),
    )
    .expect("Unable to initialize tracing");

    let server_state = init_server_state(setup, &serve_command.configuration).await?;

    let router = create_router::<Setup::Connector>(
        server_state,
        serve_command.service_token_secret,
        serve_command.max_request_size,
    );

    let address = net::SocketAddr::new(serve_command.host, serve_command.port);
    println!("Starting server on {address}");
    axum::Server::bind(&address)
        .serve(router.into_make_service())
        .with_graceful_shutdown(async {
            // wait for a SIGINT, i.e. a Ctrl+C from the keyboard
            let sigint = async {
                tokio::signal::ctrl_c()
                    .await
                    .expect("unable to install signal handler");
            };
            // wait for a SIGTERM, i.e. a normal `kill` command
            #[cfg(unix)]
            let sigterm = async {
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("failed to install signal handler")
                    .recv()
                    .await
            };
            // block until either of the above happens
            #[cfg(unix)]
            tokio::select! {
                () = sigint => (),
                _ = sigterm => (),
            }
            #[cfg(windows)]
            tokio::select! {
                _ = sigint => (),
            }

            opentelemetry::global::shutdown_tracer_provider();
        })
        .await
        .map_err(ErrorResponse::from_error)?;

    Ok(())
}

mod ndc_test_commands {
    use async_trait::async_trait;
    use ndc_test::reporter::{ConsoleReporter, TestResults};
    use prometheus::Registry;
    use std::error::Error;
    use std::path::PathBuf;
    use std::process::exit;

    use ndc_sdk::json_response::JsonResponse;

    use super::{BenchCommand, Connector, ConnectorSetup};

    struct ConnectorAdapter<C: Connector> {
        configuration: C::Configuration,
        state: C::State,
    }

    #[async_trait(?Send)]
    impl<C: Connector> ndc_test::connector::Connector for ConnectorAdapter<C> {
        async fn get_capabilities(
            &self,
        ) -> Result<ndc_models::CapabilitiesResponse, ndc_test::error::Error> {
            super::get_capabilities::<C>()
                .await
                .into_value::<Box<dyn std::error::Error + Send + Sync>>()
                .map_err(ndc_test::error::Error::OtherError)
        }

        async fn get_schema(&self) -> Result<ndc_models::SchemaResponse, ndc_test::error::Error> {
            Ok(C::get_schema(&self.configuration)
                .await
                .and_then(JsonResponse::into_value)?)
        }

        async fn query(
            &self,
            request: ndc_models::QueryRequest,
        ) -> Result<ndc_models::QueryResponse, ndc_test::error::Error> {
            Ok(C::query(&self.configuration, &self.state, request)
                .await
                .and_then(JsonResponse::into_value)?)
        }

        async fn mutation(
            &self,
            request: ndc_models::MutationRequest,
        ) -> Result<ndc_models::MutationResponse, ndc_test::error::Error> {
            Ok(C::mutation(&self.configuration, &self.state, request)
                .await
                .and_then(JsonResponse::into_value)?)
        }
    }

    pub(super) async fn test<Setup: ConnectorSetup>(
        setup: Setup,
        command: super::TestCommand,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let test_configuration = ndc_test::configuration::TestConfiguration {
            seed: command.seed.map(|s| s.as_bytes().try_into()).transpose()?,
            snapshots_dir: command.snapshots_dir,
            options: ndc_test::configuration::TestOptions {
                validate_responses: !command.no_validate_responses,
            },
            gen_config: ndc_test::configuration::TestGenerationConfiguration::default(),
        };

        let connector = make_connector_adapter(setup, command.configuration).await?;
        let mut reporter = (ConsoleReporter::new(), TestResults::default());

        ndc_test::test_connector(&test_configuration, &connector, &mut reporter).await;

        if !reporter.1.failures.is_empty() {
            println!();
            println!("{}", reporter.1.report());

            exit(1)
        }

        Ok(())
    }

    pub(super) async fn replay<Setup: ConnectorSetup>(
        setup: Setup,
        command: super::ReplayCommand,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let connector = make_connector_adapter(setup, command.configuration).await?;
        let options = ndc_test::configuration::TestOptions {
            validate_responses: !command.no_validate_responses,
        };
        let mut reporter = (ConsoleReporter::new(), TestResults::default());

        ndc_test::test_snapshots_in_directory(
            &options,
            &connector,
            &mut reporter,
            command.snapshots_dir,
        )
        .await;

        if !reporter.1.failures.is_empty() {
            println!();
            println!("{}", reporter.1.report());

            exit(1)
        }

        Ok(())
    }

    pub(super) async fn bench<Setup: ConnectorSetup>(
        setup: Setup,
        command: BenchCommand,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let configuration = ndc_test::ReportConfiguration {
            samples: command.samples,
            tolerance: command.tolerance,
        };

        let connector = make_connector_adapter(setup, command.configuration).await?;
        let mut reporter = (ConsoleReporter::new(), TestResults::default());

        let reports = ndc_test::bench_snapshots_in_directory(
            &configuration,
            &connector,
            &mut reporter,
            command.snapshots_dir,
        )
        .await
        .map_err(|e| e.to_string())?;

        println!();
        println!("{}", ndc_test::benchmark_report(&configuration, reports));

        if !reporter.1.failures.is_empty() {
            exit(1);
        }

        Ok(())
    }

    async fn make_connector_adapter<Setup: ConnectorSetup>(
        setup: Setup,
        configuration_path: PathBuf,
    ) -> Result<ConnectorAdapter<Setup::Connector>, Box<dyn Error + Send + Sync>> {
        let mut metrics = Registry::new();
        let configuration = setup.parse_configuration(&configuration_path).await?;
        let state = setup.try_init_state(&configuration, &mut metrics).await?;
        Ok(ConnectorAdapter {
            configuration,
            state,
        })
    }
}

async fn check_health(CheckHealthCommand { host, port }: CheckHealthCommand) -> Result<()> {
    match check_health::check_health(host, port).await {
        Ok(()) => {
            println!("Health check succeeded.");
            Ok(())
        }
        Err(err) => {
            println!("Health check failed.");
            Err(err.into())
        }
    }
}
