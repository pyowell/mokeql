//! Local child process transport. No listener, HTTP middleware or stdout tracer.
use std::io::{self, BufRead as _, Read as _};
use std::path::PathBuf;

use anyhow::{Result, ensure};
use clap::Parser;
use hasura_authn::{self as auth, AuthConfig, AuthModeConfigV3};
use hasura_authn_core::{Identity, Role};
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

fn local_identity(config: &AuthConfig, role: &str) -> Result<Identity> {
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
    ensure!(
        local.role == Role::new(role),
        "--role must match the noAuth role"
    );
    Ok(identity)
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
    serve_lines(
        &state,
        &args.role,
        options.request_body_limit,
        io::stdin().lock(),
        io::stdout().lock(),
    )
    .await
}

async fn serve_lines(
    state: &engine::EngineState,
    role: &str,
    request_body_limit: usize,
    input: impl io::BufRead,
    output: impl io::Write,
) -> Result<()> {
    if state.mcp_catalog.working_sets.is_some() {
        serve_transport::<true>(state, role, request_body_limit, input, output).await
    } else {
        serve_transport::<false>(state, role, request_body_limit, input, output).await
    }
}

async fn serve_transport<const PRIVATE_ERRORS: bool>(
    state: &engine::EngineState,
    role: &str,
    request_body_limit: usize,
    mut input: impl io::BufRead,
    mut output: impl io::Write,
) -> Result<()> {
    let identity = local_identity(state.auth_config.auth_config(), role)?;
    let fixed = if state.auth_config.has_entitlements() {
        None
    } else {
        Some(
            identity
                .get_role_authorization(None)?
                .build_session(std::collections::BTreeMap::new()),
        )
    };
    let engine = mcp::EngineContext {
        metadata: &state.resolved_metadata,
        http_context: &state.http_context,
        expose_internal_errors: state.expose_internal_errors,
    };

    let limit = request_body_limit as u64;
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
            line.len() <= request_body_limit,
            "request exceeds the request body limit"
        );
        // A configured provider must run for every message, even discovery.
        let current;
        let session = if let Some(session) = &fixed {
            session
        } else {
            let response = auth::authenticate(
                &axum::http::HeaderMap::new(),
                &state.http_context.client,
                &state.auth_config,
                &state.auth_mode_header,
            )
            .await?;
            current = response
                .identity
                .get_role_authorization(None)?
                .build_session(std::collections::BTreeMap::new());
            &current
        };
        if let Some(bytes) =
            mcp::handle_stdio_line::<PRIVATE_ERRORS>(&state.mcp_catalog, engine, session, &line)
                .await
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use auth::entitlements::{EntitlementResolver, EntitlementStage, Lookup, Resolution};

    struct Memberships;

    impl EntitlementResolver for Memberships {
        fn resolve(&self, _: Lookup<'_>) -> Resolution<'_> {
            panic!("a fixed role cannot establish a principal")
        }
    }

    #[tokio::test]
    async fn stdio_denies_before_discovery_without_a_local_principal() {
        let (metadata, config) = engine::resolve_metadata(
            include_str!("../../tests/mokeql_names/metadata.json"),
            include_str!("../../tests/mcp_stdio/user.json"),
            &metadata_resolve::configuration::Configuration::default(),
        )
        .unwrap();
        let stage = EntitlementStage::new(1, ["x-mokeql-projects"], Memberships).unwrap();
        let state = engine::build_state(
            engine_types::ExposeInternalErrors::Expose,
            config.with_entitlements(stage).unwrap().0,
            metadata,
            mokeql_brand::AUTH_MODE_HEADER.into(),
            4096,
        )
        .unwrap();
        let mut output = Vec::new();
        let message = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;
        let error = serve_lines(&state, "user", 4096, message.as_slice(), &mut output)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Entitlement resolution denied");
        assert!(output.is_empty());
    }
}
