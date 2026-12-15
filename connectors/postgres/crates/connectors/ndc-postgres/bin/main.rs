// Modified by MokeQL contributors: expose MokeQL options and version header and attach optional single-node leases to the SDK router
use std::{net::IpAddr, path::PathBuf, process::ExitCode};

use anyhow::{ensure, Result};
use clap::Parser;
use ndc_postgres::connector::PostgresSetup;
use ndc_postgres_configuration::environment::ProcessEnvironment;
use ndc_sdk::{default_main::create_router, state::init_server_state};

mod leases;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(version)]
enum Command {
    Serve {
        #[arg(long, env = "MOKEQL_CONFIGURATION_DIRECTORY")]
        configuration: PathBuf,
        #[arg(long, env = "MOKEQL_CONNECTOR_HOST", default_value = "::")]
        host: IpAddr,
        #[arg(long, env = "MOKEQL_CONNECTOR_PORT", default_value_t = 8080)]
        port: u16,
        #[arg(long, env = "MOKEQL_SERVICE_TOKEN_SECRET", hide_env_values = true)]
        service_token_secret: Option<String>,
        #[arg(long, env = "MOKEQL_MAX_REQUEST_SIZE")]
        max_request_size: Option<usize>,
        #[arg(long, env = "OTEL_EXPORTER_OTLP_ENDPOINT")]
        otlp_endpoint: Option<String>,
        #[arg(long, env = "OTEL_SERVICE_NAME")]
        service_name: Option<String>,
    },
    PrintSchemaAndCapabilities {
        #[arg(long, env = "MOKEQL_CONFIGURATION_DIRECTORY")]
        configuration: PathBuf,
    },
    CheckHealth {
        #[arg(long)]
        host: Option<String>,
        #[arg(long, env = "MOKEQL_CONNECTOR_PORT", default_value_t = 8080)]
        port: u16,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    if run(Command::parse()).await.is_ok() {
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "MokeQL Postgres connector failed. Check configuration, permissions and connectivity."
        );
        ExitCode::FAILURE
    }
}

async fn run(command: Command) -> Result<()> {
    let setup = PostgresSetup::new(ProcessEnvironment);
    match command {
        Command::Serve {
            configuration,
            host,
            port,
            service_token_secret,
            max_request_size,
            otlp_endpoint,
            service_name,
        } => {
            if let Some(token) = &service_token_secret {
                ensure!(
                    !token.is_empty()
                        && axum::http::HeaderValue::from_str(&format!("Bearer {token}")).is_ok()
                );
            }
            let provider = ndc_sdk::tracing::init_tracing(
                service_name.as_deref(),
                otlp_endpoint.as_deref(),
                "mokeql-postgres",
                env!("CARGO_PKG_VERSION"),
            )
            .map_err(|_| anyhow::anyhow!("tracing configuration"))?;
            let state = init_server_state(setup, &configuration)
                .await
                .map_err(|_| anyhow::anyhow!("configuration"))?;
            let listener = tokio::net::TcpListener::bind((host, port)).await?;
            let lease_server =
                leases::Server::configured(&state.configuration().connection_settings).await?;
            let mut router = create_router(state, service_token_secret, max_request_size).layer(
                axum::middleware::map_request(async |request| protocol(request)),
            );
            if lease_server.is_some() {
                router = router.layer(axum::middleware::from_fn(leases::advertise));
            }
            let http = axum::serve(listener, router).with_graceful_shutdown(shutdown());
            if let Some(server) = lease_server {
                tokio::select! {
                    result = async { http.await } => result?,
                    result = server.run() => result?,
                }
            } else {
                http.await?;
            }
            if let Some(provider) = provider {
                let _ = provider.shutdown();
            }
        }
        Command::CheckHealth { host, port } => {
            ndc_sdk::check_health::check_health(host, port).await?;
        }
        Command::PrintSchemaAndCapabilities { configuration } => {
            ndc_sdk_core::schema::print_schema_and_capabilities(
                setup,
                &configuration,
                std::io::stdout(),
            )
            .await
            .map_err(|_| anyhow::anyhow!("schema"))?;
        }
    }
    Ok(())
}

async fn shutdown() {
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = term.recv() => (),
        }
    }
}

// The SDK would otherwise consume its own branded version header and echo
// that name in validation errors. Apply its caret comparison to our name only.
fn protocol(
    mut request: axum::extract::Request,
) -> Result<axum::extract::Request, axum::http::StatusCode> {
    const BAD_REQUEST: axum::http::StatusCode = axum::http::StatusCode::BAD_REQUEST;
    const VERSION: &str = "x-mokeql-ndc-version";
    let headers = request.headers_mut();
    headers.remove(ndc_sdk::models::VERSION_HEADER_NAME);
    if let Some(header) = headers.get(VERSION) {
        let wanted = header.to_str().map_err(|_| BAD_REQUEST)?;
        let version = semver::Version::parse(wanted).map_err(|_| BAD_REQUEST)?;
        let requirement = semver::Comparator {
            op: semver::Op::Caret,
            major: version.major,
            minor: Some(version.minor),
            patch: Some(version.patch),
            pre: version.pre,
        };
        if headers.get_all(VERSION).iter().count() != 1
            || !requirement.matches(
                &semver::Version::parse(ndc_sdk::models::VERSION).map_err(|_| BAD_REQUEST)?,
            )
        {
            return Err(BAD_REQUEST);
        }
    }
    // No NDC route uses URL parameters. Keep them out of SDK request spans.
    if request.uri().query().is_some() {
        *request.uri_mut() = request.uri().path().parse().map_err(|_| BAD_REQUEST)?;
    }
    Ok(request)
}
