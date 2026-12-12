//! Local child process transport. No listener, HTTP middleware or stdout tracer.
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::PathBuf;

use anyhow::{Result, ensure};
use clap::Parser;
use hasura_authn::{AuthConfig, AuthModeConfigV3};
use hasura_authn_core::{Role, Session};
use hasura_authn_noauth::identity_from_config;

use super::{ServerOptions, load_state};

/// Serve read-only MCP over stdin and stdout for one trusted local role.
#[derive(Parser)]
#[command(name = "mcp-stdio")]
pub(super) struct Args {
    /// The server's metadata file.
    #[arg(long, value_name = "PATH", env = "METADATA_PATH")]
    metadata_path: PathBuf,
    /// Local v3 or v4 noAuth config with the fixed role and session variables.
    #[arg(long, value_name = "PATH", env = "AUTHN_CONFIG_PATH")]
    authn_config_path: PathBuf,
    /// Must match the role in the local config.
    #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    role: String,
}

#[allow(clippy::print_stderr)]
pub(super) async fn run(args: Args) {
    if let Err(error) = serve(args).await {
        eprintln!("mcp-stdio: {error:#}");
        std::process::exit(1);
    }
}

fn session(config: &AuthConfig, role: &str) -> Result<Session> {
    let mode = match config {
        AuthConfig::V3(config) => &config.mode,
        AuthConfig::V4(config) => &config.mode,
        _ => anyhow::bail!("expected a v3 or v4 noAuth config"),
    };
    let AuthModeConfigV3::NoAuth(local) = mode else {
        anyhow::bail!("mcp-stdio requires a local noAuth config");
    };
    for name in local.session_variables.keys() {
        let key = name.to_string();
        ensure!(
            key.starts_with(mokeql_brand::NAME_PREFIX)
                && key.len() > mokeql_brand::NAME_PREFIX.len()
                && key != mokeql_brand::ROLE_SESSION_VARIABLE,
            "use x-mokeql-* session variables and set the role with --role"
        );
    }
    let identity = identity_from_config(local);
    let authorization = identity
        .get_role_authorization(Some(&Role::new(role)))
        .map_err(|_| anyhow::anyhow!("--role must match the noAuth role"))?;
    Ok(authorization.build_session(std::collections::BTreeMap::new()))
}

async fn serve(args: Args) -> Result<()> {
    // Use the server's own defaults, limits and loader without exposing its
    // listener or tracing flags on the subcommand.
    let options = ServerOptions::try_parse_from([
        "mokeql".into(),
        "--metadata-path".into(),
        args.metadata_path.into_os_string(),
        "--authn-config-path".into(),
        args.authn_config_path.into_os_string(),
    ])?;
    let state = load_state(&options)?;
    let session = session(&state.auth_config.auth_config, &args.role)?;
    let engine = mcp::EngineContext {
        metadata: &state.resolved_metadata,
        http_context: &state.http_context,
        expose_internal_errors: state.expose_internal_errors,
    };

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let limit = options.request_body_limit as u64;
    loop {
        let mut line = Vec::new();
        let count = input
            .by_ref()
            .take(limit.saturating_add(1))
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(());
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        ensure!(
            line.len() <= options.request_body_limit,
            "request exceeds the request body limit"
        );
        if let Some(bytes) = mcp::handle_stdio(&state.mcp_catalog, engine, &session, &line).await {
            // Raw connector cells may contain formatting between JSON tokens.
            // Literal CR/LF are whitespace there. Newlines inside strings are
            // escaped, so this preserves them and never reserializes numbers.
            for part in bytes.split(|byte| matches!(byte, b'\r' | b'\n')) {
                output.write_all(part)?;
            }
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}
