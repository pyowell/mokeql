// MokeQL modified this upstream file: builds the MCP catalog and optional result cache beside the JSON:API catalog, and the tier 1 caches beside the schema they belong to (ADR 0015); builds the NDC request coalescing flights into the HttpContext; binds entitlement sources before publication and exports the private preview listener
mod entitlements;
use crate::{EngineState, StartupError};
pub(crate) use authn::{ResolvedAuthConfig, entitlements::SourceKind};
use engine_types::{ExposeInternalErrors, HttpContext};
pub use entitlements::{issuer_lookup, preview, release};
use hasura_authn as authn;
use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;

#[allow(clippy::print_stderr)]
/// Keep startup diagnostics off the MCP stdio protocol stream.
pub fn print_warnings<T: Display>(warnings: Vec<T>) {
    for warning in warnings {
        eprintln!("Warning: {warning}");
    }
}

impl EngineState {
    /// The server's startup path. Resolve MokeQL references before building any catalog.
    pub fn from_metadata(
        metadata_json: &str,
        raw_auth_config: &str,
        configuration: &metadata_resolve::configuration::Configuration,
        expose_internal_errors: ExposeInternalErrors,
        auth_mode_header: String,
        ndc_response_size_limit: usize,
    ) -> anyhow::Result<Self> {
        Self::from_metadata_with_cache(
            metadata_json,
            raw_auth_config,
            configuration,
            expose_internal_errors,
            auth_mode_header,
            ndc_response_size_limit,
            true,
        )
    }

    /// The process switch controls installation. Metadata is validated even when disabled.
    pub fn from_metadata_with_cache(
        metadata_json: &str,
        raw_auth_config: &str,
        configuration: &metadata_resolve::configuration::Configuration,
        expose_internal_errors: ExposeInternalErrors,
        auth_mode_header: String,
        ndc_response_size_limit: usize,
        cache_enabled: bool,
    ) -> anyhow::Result<Self> {
        Self::from_metadata_at(
            metadata_json,
            Path::new("."),
            raw_auth_config,
            configuration,
            expose_internal_errors,
            auth_mode_header,
            ndc_response_size_limit,
            cache_enabled,
        )
    }

    pub fn from_metadata_at<'a>(
        metadata_json: &str,
        publication: impl Into<release::Publication<'a>>,
        raw_auth_config: &str,
        configuration: &metadata_resolve::configuration::Configuration,
        expose_internal_errors: ExposeInternalErrors,
        auth_mode_header: String,
        ndc_response_size_limit: usize,
        cache_enabled: bool,
    ) -> anyhow::Result<Self> {
        let (resolved, auth, settings) = resolve(
            metadata_json,
            publication.into(),
            raw_auth_config,
            configuration,
        )?;
        build_state_with_settings(
            expose_internal_errors,
            auth,
            resolved,
            auth_mode_header,
            ndc_response_size_limit,
            settings,
            cache_enabled,
        )
    }

    /// Startup and reload each build an empty cache for their own metadata.
    pub fn build_mcp_catalog(
        metadata: &Arc<metadata_resolve::Metadata>,
        settings: mokeql_metadata::Resolved,
        cache_enabled: bool,
    ) -> mcp::Catalog {
        let (mut catalog, _) =
            mcp::Catalog::with_role_settings(metadata, &settings.defaults, &settings.roles);
        if cache_enabled && !settings.cache_policies.is_empty() {
            catalog.install_result_cache(
                metadata,
                settings.cache_policies.into_iter().map(|(model, p)| {
                    (
                        model,
                        mcp::ResultPolicy {
                            ttl: p.ttl,
                            ttl_jitter_percent: p.ttl_jitter_percent,
                            max_entry_bytes: p.max_entry_bytes,
                            headers: p.key_by.headers,
                            coalesce: p.coalesce,
                        },
                    )
                }),
            );
        }
        catalog
    }
}

pub fn resolve_metadata(
    opendd_metadata_json: &str,
    raw_auth_config: &str,
    metadata_resolve_configuration: &metadata_resolve::configuration::Configuration,
) -> Result<(metadata_resolve::Metadata, ResolvedAuthConfig), anyhow::Error> {
    let (metadata, auth, _) = resolve(
        opendd_metadata_json,
        Path::new(".").into(),
        raw_auth_config,
        metadata_resolve_configuration,
    )?;
    Ok((metadata, auth))
}

fn resolve(
    opendd_metadata_json: &str,
    publication: release::Publication<'_>,
    raw_auth_config: &str,
    metadata_resolve_configuration: &metadata_resolve::configuration::Configuration,
) -> anyhow::Result<(
    metadata_resolve::Metadata,
    ResolvedAuthConfig,
    mokeql_metadata::Resolved,
)> {
    let (metadata, extensions, binding) = publication.parse(opendd_metadata_json)?;
    let flags = metadata.get_flags();

    // Auth Config
    let auth_config =
        hasura_authn::parse_auth_config(raw_auth_config).map_err(StartupError::ReadAuth)?;
    let (resolved_auth_config, auth_warnings) =
        hasura_authn::resolve_auth_config(auth_config, flags.as_ref())?;

    let (resolved_metadata, warnings) =
        metadata_resolve::resolve(metadata, metadata_resolve_configuration).map_err(|error| {
            let reports = metadata_resolve::to_fancy_errors(
                opendd_metadata_json,
                &error,
                ariadne::Config::new(),
            );
            for report in reports {
                report
                    .eprint(ariadne::Source::from(opendd_metadata_json))
                    .unwrap();
            }
            // return empty error to stop printing twice
            anyhow::anyhow!("error building metadata")
        })?;

    print_warnings(auth_warnings);
    print_warnings(warnings);

    let auth = if let Some(binding) = binding {
        let (configured, warnings) = binding.bind(resolved_auth_config, &resolved_metadata, 1)?;
        print_warnings(warnings);
        configured
    } else {
        resolved_auth_config
    };
    let settings = extensions.resolve(&resolved_metadata)?;
    Ok((resolved_metadata, auth, settings))
}

/// Build the engine state - include auth, metadata, and jsonapi context.
pub fn build_state(
    expose_internal_errors: ExposeInternalErrors,
    auth_config: ResolvedAuthConfig,
    resolved_metadata: metadata_resolve::Metadata,
    auth_mode_header: String,
    ndc_response_size_limit: usize,
) -> Result<EngineState, anyhow::Error> {
    build_state_with_settings(
        expose_internal_errors,
        auth_config,
        resolved_metadata,
        auth_mode_header,
        ndc_response_size_limit,
        mokeql_metadata::Resolved::default(),
        true,
    )
}

fn build_state_with_settings(
    expose_internal_errors: ExposeInternalErrors,
    auth_config: ResolvedAuthConfig,
    resolved_metadata: metadata_resolve::Metadata,
    auth_mode_header: String,
    ndc_response_size_limit: usize,
    settings: mokeql_metadata::Resolved,
    cache_enabled: bool,
) -> anyhow::Result<EngineState> {
    let resolved_metadata = Arc::new(resolved_metadata);

    let http_context = HttpContext {
        client: reqwest::Client::builder()
            .pool_max_idle_per_host(engine_types::ConnectorLimits::DEFAULT.max_concurrency)
            .build()?,
        ndc_response_size_limit: Some(ndc_response_size_limit),
        // Request coalescing is on (docs/adr/0018-request-coalescing-at-the-connector-client.md).
        ndc_flights: Some(Arc::new(coalesce::ndc::NdcFlights::default())),
    };

    let schema = graphql_schema::GDS {
        metadata: resolved_metadata.clone(),
    }
    .build_schema()?;

    let schema = Arc::new(schema);
    // A new metadata version comes with new, empty caches.
    let tier1 = tier1_cache::Tier1Caches::for_schema(&schema).map(Arc::new);

    let (jsonapi_catalog, _json_api_warnings) = jsonapi::Catalog::new(&resolved_metadata);
    let mcp_catalog = EngineState::build_mcp_catalog(&resolved_metadata, settings, cache_enabled);

    let state = EngineState {
        expose_internal_errors,
        http_context,
        graphql_state: schema,
        jsonapi_catalog: Arc::new(jsonapi_catalog),
        mcp_catalog: Arc::new(mcp_catalog),
        resolved_metadata,
        auth_config: Arc::new(auth_config),
        graphql_websocket_server: Arc::new(graphql_ws::WebSocketServer::new()),
        auth_mode_header,
        tier1,
    };
    Ok(state)
}
