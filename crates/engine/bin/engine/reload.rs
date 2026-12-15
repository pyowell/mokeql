//! One writer publishes a complete set of bound routes. Only the dispatcher
//! survives across requests on a connection.

use axum::Router;
use engine::{EngineState, StartupError};

use super::{ServerOptions, admission_layer_with, get_jsonapi_route, get_mcp_route};

type Preview = Option<(std::path::PathBuf, Option<engine::preview::Generation>)>;

pub(super) fn install(
    server: &ServerOptions,
    state: EngineState,
    introspection: Option<Router>,
    preview: Preview,
) -> Result<(Router, impl Future<Output = ()> + Send + 'static), StartupError> {
    // Admission control (ADR 0020, section 7): outermost on the request
    // routes, before authentication and before any body is read; inside CORS,
    // so a preflight takes no permit and a `503` carries the CORS headers.
    let admission = admission_layer_with(server.admission.limits());
    let limit = server.request_body_limit;
    let origins = server.cors_allow_origin.clone();
    let metrics_role_labels = server.metrics_role_labels;
    let bind = move |state: EngineState| {
        let mut app = state
            .clone()
            .into_base_routes(limit, metrics_role_labels)
            .merge(get_jsonapi_route(state.clone()))
            .merge(get_mcp_route(state, &origins, limit));
        if let Some(routes) = &introspection {
            app = app.merge(routes.clone());
        }
        app.layer(admission.clone())
    };

    #[cfg(unix)]
    {
        unix::install(server, state, bind, preview)
    }
    #[cfg(not(unix))]
    {
        drop(preview);
        let routes = bind(state.clone());
        let shutdown = axum_ext::shutdown_signal_with_handler(|| async move {
            state
                .graphql_websocket_server
                .shutdown("Shutting server down")
                .await;
        });
        Ok((routes, shutdown))
    }
}

#[cfg(all(unix, test))]
#[allow(dead_code)]
#[path = "../../tests/entitlements/fixture.rs"]
mod entitlement_fixture;

#[cfg(unix)]
mod unix {
    use std::collections::HashSet;
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{SyncSender, sync_channel};
    use std::time::{Duration, Instant};

    use arc_swap::ArcSwapOption;
    use authn_jwt::jwt::AudienceValidationMode;
    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::extract::{Request, ws};
    use axum::http::{Method, StatusCode, header};
    use axum::response::IntoResponse as _;
    use engine::{EngineState, StartupError};
    use open_dds::data_connector::{DataConnectorLink, DataConnectorUrl};
    use open_dds::flags::Flag;
    use open_dds::{Metadata, MetadataWithVersion, OpenDdSubgraphObject};
    use tokio::signal::unix::{SignalKind, signal};
    use tokio::sync::watch;
    use tokio::task::JoinSet;
    use tokio::time::{sleep, timeout};
    use tower::Service as _;

    use super::super::{ServerOptions, resolve_unstable_features};

    struct Generation {
        number: u64,
        state: EngineState,
        routes: Router,
    }

    fn publish(current: &ArcSwapOption<Generation>, next: Generation) -> (Arc<Generation>, bool) {
        // Each generation owns its cache. Publish before retirement so
        // dispatch cannot route new requests to a closed cache.
        let has_provider = next.state.auth_config.has_entitlements();
        let retired = current
            .swap(Some(Arc::new(next)))
            .expect("single publisher");
        let immediate = has_provider || retired.state.auth_config.has_entitlements();
        retired.state.auth_config.retire_entitlements();
        (retired, immediate)
    }

    const WEBSOCKET_DRAIN: Duration = Duration::from_secs(60);

    // An operator can stop reading stderr indefinitely. Keep at most eight
    // pending diagnostics per node and never block publication or shutdown
    // on a pipe. A duplicate descriptor avoids holding the stderr lock.
    fn diagnostics() -> std::io::Result<SyncSender<String>> {
        let (send, receive) = sync_channel(8);
        let Ok(fd) = std::io::stderr().as_fd().try_clone_to_owned() else {
            return Ok(send);
        };
        std::thread::Builder::new()
            .name("reload-log".into())
            .spawn(move || {
                let mut output = std::fs::File::from(fd);
                for message in receive {
                    let _ = writeln!(output, "{message}");
                }
            })?;
        Ok(send)
    }

    // Observe late upgrades without pinning the schema. Do not remove
    // connections here: their normal teardown owns metrics and cleanup.
    fn watch_sockets(
        drains: &mut JoinSet<()>,
        connections: &graphql_ws::Connections<graphql_ws::NoOpWebSocketMetrics>,
        mut drain: watch::Receiver<()>,
    ) -> tokio::task::AbortHandle {
        let sockets = Arc::downgrade(&connections.0);
        let deadline = tokio::time::Instant::now() + WEBSOCKET_DRAIN;
        drains.spawn(async move {
            let mut stopping = tokio::select! {
                // A notification ends the grace period for all prior
                // generations. Dropping the sender means server shutdown.
                result = drain.changed() => result.is_err(),
                () = tokio::time::sleep_until(deadline) => false,
            };
            // Only sockets currently closing have a task, keyed by WebSocketId
            // and bounded by the number of live sockets in this generation.
            let mut closing = HashSet::new();
            let mut tasks = JoinSet::new();
            while let Some(registry) = sockets.upgrade() {
                while let Some(Ok(id)) = tasks.try_join_next() {
                    closing.remove(&id);
                }
                for (id, connection) in registry.read().await.iter() {
                    if connection.send_channel.is_closed() || !closing.insert(id.clone()) {
                        continue;
                    }
                    let frame = if stopping {
                        graphql_ws::Message::force_reconnect("Shutting server down")
                    } else {
                        graphql_ws::Message::Raw(ws::Message::Close(Some(ws::CloseFrame {
                            code: ws::close_code::NORMAL,
                            reason: "Metadata reloaded".into(),
                        })))
                    };
                    let id = id.clone();
                    let sender = connection.send_channel.clone();
                    let session = Arc::clone(&connection.protocol_init_state);
                    let pollers = Arc::clone(&connection.pollers);
                    tasks.spawn(async move {
                        let close = async {
                            let _ = sender.send(frame).await;
                            sender.closed().await;
                        };
                        // A full queue or blocked writer must not extend old
                        // permissions. Subscribe reads the session before
                        // starting a poller. Take the write side until the
                        // outgoing task exits, and stop all current pollers.
                        let stop_pollers = || async {
                            for (_, poller) in pollers.write().await.drain() {
                                poller.stop();
                            }
                        };
                        let expire = async {
                            let _expired = if let Ok(guard) = session.try_write() {
                                guard
                            } else {
                                // A subscribe handler can hold the read
                                // lock while waiting on this same queue.
                                stop_pollers().await;
                                session.write().await
                            };
                            // Include any operation that beat the write lock.
                            stop_pollers().await;
                            sender.closed().await;
                        };
                        tokio::select! {
                            () = close => (),
                            () = expire => (),
                        }
                        id
                    });
                }
                tokio::select! {
                    result = drain.changed(), if !stopping => stopping = result.is_err(),
                    () = sleep(Duration::from_millis(50)) => (),
                }
            }
        })
    }

    fn dispatch(current: Arc<ArcSwapOption<Generation>>, failures: Arc<AtomicU64>) -> Router {
        let metrics = Arc::clone(&current);
        // Extend only the metrics response, inside compression. Forward the
        // original request so the node's admission and method handling still run.
        let metrics = tower::service_fn(move |request: Request| {
            let generation = metrics.load_full();
            let get = request.method() == Method::GET;
            let failures = failures.load(Ordering::Relaxed);
            async move {
                let Some(generation) = generation else {
                    return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
                };
                let mut response = generation.routes.clone().call(request).await?;
                if get && response.status().is_success() {
                    let mut body = to_bytes(std::mem::take(response.body_mut()), usize::MAX)
                        .await
                        .expect("metrics is an in-memory string")
                        .to_vec();
                    let extra = format!(
                        "# TYPE mokeql_metadata_generation gauge\n\
                         mokeql_metadata_generation {}\n\
                         # TYPE mokeql_metadata_reload_failures_total counter\n\
                         mokeql_metadata_reload_failures_total {failures}\n",
                        generation.number
                    );
                    body.extend_from_slice(extra.as_bytes());
                    response.headers_mut().remove(header::CONTENT_LENGTH);
                    *response.body_mut() = Body::from(body);
                }
                Ok(response)
            }
        });
        Router::new()
            .route_service("/metrics", metrics)
            .fallback_service(tower::service_fn(move |request| {
                // Drop the short-lived guard before polling the request future.
                let mut routes = current.load().as_ref().map_or_else(
                    || Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE }),
                    |generation| generation.routes.clone(),
                );
                routes.call(request)
            }))
    }

    /// NdcFlights owns the node's write epoch and counters (ADR 0018). The key
    /// includes the full request URL, before HTTP removes its fragment. The
    /// connector semaphore also explicitly ignores fragments (ndc/limits.rs).
    /// Allocate a prefix absent from every startup read URL so even an operator
    /// fragment that looks like our tag cannot collide with a later generation.
    struct FlightNamespace(String);

    impl FlightNamespace {
        fn new(initial: &metadata_resolve::Metadata) -> Self {
            let models = initial
                .models
                .values()
                .filter_map(|m| Some(&m.model.source.as_ref()?.data_connector));
            let commands = initial
                .commands
                .values()
                .filter_map(|c| Some(&c.command.source.as_ref()?.data_connector));
            let used: HashSet<_> = models
                .chain(commands)
                .filter_map(|link| {
                    link.url
                        .get_url(lang_graphql::ast::common::OperationType::Query)
                        .fragment()?
                        .split(':')
                        .next()
                })
                .collect();
            let mut index = 0;
            loop {
                let prefix = format!("mokeql-{index}");
                if !used.contains(prefix.as_str()) {
                    return Self(prefix);
                }
                index += 1;
            }
        }

        fn isolate(&self, input: &mut Metadata, number: u64) {
            use MetadataWithVersion::{V1, V2, V3};
            let scope = |objects: &mut [OpenDdSubgraphObject]| {
                for object in objects {
                    let OpenDdSubgraphObject::DataConnectorLink(link) = object else {
                        continue;
                    };
                    let DataConnectorLink::V1(config) = &mut link.value;
                    let read = match &mut config.url {
                        DataConnectorUrl::SingleUrl(single) => single,
                        DataConnectorUrl::ReadWriteUrls(pair) => &mut pair.read,
                    };
                    // Leave validation to the resolver, as at startup. An
                    // unused connector can have an unconfigured URL.
                    let Ok(mut url) = reqwest::Url::parse(&read.value) else {
                        continue;
                    };
                    let fragment =
                        format!("{}:{number}:{}", self.0, url.fragment().unwrap_or_default());
                    url.set_fragment(Some(&fragment));
                    read.value = url.into();
                }
            };
            match input {
                Metadata::WithoutNamespaces(objects) => scope(objects),
                Metadata::Versioned(V1(m)) => {
                    m.namespaces.iter_mut().for_each(|n| scope(&mut n.objects));
                }
                Metadata::Versioned(V2(m)) => {
                    m.subgraphs.iter_mut().for_each(|g| scope(&mut g.objects));
                }
                Metadata::Versioned(V3(m)) => {
                    m.subgraphs.iter_mut().for_each(|g| scope(&mut g.objects));
                }
            }
        }
    }

    // Inspect the already resolved provider once. Keep no extra copy of
    // the keys or header values. Only a primary v3/v4 webhook is subject
    // to header validation, but *every* JWT mode uses the metadata flags.
    struct ProviderModes {
        webhook_headers: bool,
        jwt: bool,
        fixed_keys: bool,
    }

    impl ProviderModes {
        fn inspect(state: &EngineState) -> Result<Self, serde_json::Error> {
            let provider = serde_json::to_value(state.auth_config.auth_config())?;
            let definition = &provider["definition"];
            let primary = &definition["mode"];
            let alternatives = definition["alternativeModes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|mode| &mode["config"]);
            let mut keys = std::iter::once(primary)
                .chain(alternatives)
                .filter_map(|mode| mode.get("jwt"))
                .peekable();
            Ok(Self {
                webhook_headers: matches!(provider["version"].as_str(), Some("v3" | "v4"))
                    && primary.get("webhook").is_some(),
                jwt: keys.peek().is_some(),
                fixed_keys: keys.all(|jwt| jwt["key"].get("fixed").is_some()),
            })
        }
    }

    // Only metadata flags can change on reload. Keep previously issued
    // private tokens unusable even if the release removes the provider.
    fn preserve_audience(active: bool, strict: bool) -> Result<(), &'static str> {
        if active && !strict {
            return Err("preview audience");
        }
        Ok(())
    }

    #[test]
    fn preview_rejects_a_public_audience_downgrade_before_publication() {
        assert!(preserve_audience(true, false).is_err());
        assert!(preserve_audience(true, true).is_ok());
        assert!(preserve_audience(false, false).is_ok());
    }

    // Startup's diagnostic adapter prints source lines on resolution errors.
    // Use the same loader and constructors here, returning only a failed stage.
    fn candidate<'a>(
        path: &'a Path,
        approval: Option<&'a Path>,
        configuration: &metadata_resolve::configuration::Configuration,
        namespace: &FlightNamespace,
        modes: &ProviderModes,
        number: u64,
        old: &EngineState,
        log: &SyncSender<String>,
        cache_enabled: bool,
        preview: Option<&'a mut Option<engine::preview::Generation>>,
    ) -> Result<(EngineState, Option<engine::release::Binding<'a>>), &'static str> {
        let input = std::fs::read_to_string(path).map_err(|_| "read")?;
        let mut publication = engine::release::Publication::new(path, approval);
        let active = preview.is_some();
        if let Some(slot) = preview {
            publication = publication.capture(slot);
        }
        let (mut metadata, extensions, binding) = publication.parse(&input).map_err(|err| {
            mokeql_metadata::validation_stage(
                &err,
                if approval.is_some() {
                    "release approval"
                } else {
                    "parse"
                },
            )
        })?;
        drop(input);
        if old.http_context.ndc_flights.is_some() {
            namespace.isolate(&mut metadata, number);
        }
        // The provider, keys and OAuth policy are fixed at startup. The two
        // runtime authentication flags come from OpenDD, just like permissions.
        let flags = metadata.get_flags();
        let strict = flags.contains(Flag::DisallowInvalidHeadersInAuthConfig);
        let allow_switch = flags.contains(Flag::AllowSwitchingRoleInJWTAuth);
        let check_aud = flags.contains(Flag::RequireJwtAudienceValidationIfAudClaimPresent);
        preserve_audience(active, check_aud)?;
        let (resolved, warnings) = metadata_resolve::resolve(metadata, configuration)
            .map_err(|_| "metadata validation")?;
        let settings = extensions
            .resolve(&resolved)
            .map_err(|err| mokeql_metadata::validation_stage(&err, "MokeQL kind validation"))?;
        let resolved_metadata = Arc::new(resolved);
        // Both catalog builders and GraphQL read the resolved metadata.
        // Overlap those independent walks within this one candidate. Scope
        // the helper to the build so even rejection joins it before retry.
        let (schema, jsonapi, mcp) = std::thread::scope(|scope| {
            let schema = std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    graphql_schema::GDS {
                        metadata: Arc::clone(&resolved_metadata),
                    }
                    .build_schema()
                })
                .map_err(|_| "schema worker")?;
            let (jsonapi, _) = jsonapi::Catalog::new(&resolved_metadata);
            let mcp = EngineState::build_mcp_catalog(&resolved_metadata, settings, cache_enabled);
            let schema = schema
                .join()
                .map_err(|_| "schema worker")?
                .map_err(|_| "schema build")?;
            Ok::<_, &'static str>((schema, jsonapi, mcp))
        })?;
        let graphql_state = Arc::new(schema);
        let tier1 = tier1_cache::Tier1Caches::for_schema(&graphql_state).map(Arc::new);
        let policy = old.auth_config.auth_config_flags();
        let changed = allow_switch != policy.allow_switching_role
            || check_aud
                != (policy.require_audience_validation == AudienceValidationMode::Required);
        let mut auth_config = Arc::clone(&old.auth_config);
        if (strict && modes.webhook_headers) || (changed && modes.jwt) {
            // Cloning JWT modes clears prepared keys. Rebuild on the worker
            // from the frozen provider. The startup adapter can print invalid
            // header values, so promote such warnings to errors here.
            let provider =
                serde_json::to_string(old.auth_config.auth_config()).map_err(|_| "auth config")?;
            let auth_flags = serde_json::json!({"version":"v2","flags":{
                "allow_switching_role_in_jwt_auth":allow_switch,
                "require_jwt_audience_validation_if_aud_claim_present":check_aud,
                "disallow_invalid_headers_in_auth_config":true
            }});
            let (_, prepared) =
                engine::resolve_metadata(&auth_flags.to_string(), &provider, configuration)
                    .map_err(|_| "auth validation")?;
            if prepared.auth_config() != old.auth_config.auth_config() {
                return Err("auth provider consistency");
            }
            if changed {
                auth_config = Arc::new(prepared);
            }
        }
        // Preserve ADR 0003 without logging names or rendering input.
        let obsolete = warnings
            .iter()
            .filter(|warning| matches!(warning, metadata_resolve::Warning::OldSessionVariable(_)))
            .count();
        if obsolete > 0 {
            let _ = log.try_send(format!(
                "metadata reload warning: {obsolete} obsolete session variable references in permissions, use x-mokeql-*"
            ));
        }
        Ok((
            EngineState {
                resolved_metadata,
                graphql_state,
                tier1,
                jsonapi_catalog: Arc::new(jsonapi),
                mcp_catalog: Arc::new(mcp),
                graphql_websocket_server: Arc::new(graphql_ws::WebSocketServer::new()),
                http_context: old.http_context.clone(),
                auth_config,
                auth_mode_header: old.auth_mode_header.clone(),
                expose_internal_errors: old.expose_internal_errors,
            },
            binding,
        ))
    }

    pub(super) fn install(
        server: &ServerOptions,
        state: EngineState,
        bind: impl Fn(EngineState) -> Router + Send + Sync + 'static,
        preview: super::Preview,
    ) -> Result<(Router, impl Future<Output = ()> + Send + 'static), StartupError> {
        let mut hangup =
            signal(SignalKind::hangup()).map_err(|e| StartupError::ReadSchema(e.into()))?;
        let path = server.metadata_path.clone();
        let approval = server.approved_release_file.clone();
        let notice = server.approval_notice();
        let configuration = metadata_resolve::configuration::Configuration {
            unstable_features: resolve_unstable_features(&server.unstable_features),
        };
        let namespace = FlightNamespace::new(&state.resolved_metadata);
        let modes = ProviderModes::inspect(&state).map_err(|e| StartupError::ReadAuth(e.into()))?;
        // A WebSocket can keep a fixed-key policy live. Reuse only that
        // exact policy while it lives (at most four flag combinations).
        // A retired remote key set could predate a rotation, so never
        // promote its keys or verified tokens back into active service.
        let policies = std::sync::Mutex::new(vec![state.auth_config.downgrade_policy()]);
        #[cfg(feature = "private-preview")]
        let preview = preview.map(|(path, mut prepared)| {
            if let Some(generation) = &mut prepared {
                generation.attach(&state);
            }
            (path, prepared)
        });
        let current = Arc::new(ArcSwapOption::from_pointee(Generation {
            number: 1,
            routes: bind(state.clone()),
            state,
        }));
        let failures = Arc::new(AtomicU64::new(0));
        let app = dispatch(Arc::clone(&current), Arc::clone(&failures));
        let log = diagnostics().map_err(|e| StartupError::ReadSchema(e.into()))?;
        let warnings = log.clone();
        let cache_enabled = server.cache;
        let build = Arc::new(
            move |old: Arc<Generation>, active: bool| -> Result<_, &'static str> {
                let number = old.number.checked_add(1).ok_or("generation overflow")?;
                let mut prepared = None;
                let (mut state, binding) = candidate(
                    &path,
                    approval.as_deref(),
                    &configuration,
                    &namespace,
                    &modes,
                    number,
                    &old.state,
                    &warnings,
                    cache_enabled,
                    active.then_some(&mut prepared),
                )?;
                if modes.fixed_keys && !Arc::ptr_eq(&state.auth_config, &old.state.auth_config) {
                    let mut live = policies.lock().map_err(|_| "auth policy")?;
                    live.retain(|p| p.upgrade().is_some());
                    if let Some(existing) = live.iter().find_map(|policy| {
                        policy.upgrade().filter(|p| {
                            p.auth_config_flags() == state.auth_config.auth_config_flags()
                        })
                    }) {
                        state.auth_config = Arc::new(existing);
                    } else {
                        live.push(state.auth_config.downgrade_policy());
                    }
                }
                // Reuse only verification. Bind the candidate's stage *after*
                // choosing the policy, including when its flags are unchanged.
                if let Some(binding) = binding {
                    let (auth, notices) = binding
                        .bind(
                            state.auth_config.verification_policy(),
                            &state.resolved_metadata,
                            number,
                        )
                        .map_err(|_| "entitlement validation")?;
                    for notice in notices {
                        let _ = warnings.try_send(notice.to_string());
                    }
                    state.auth_config = Arc::new(auth);
                } else if state.auth_config.has_entitlements() {
                    state.auth_config = Arc::new(state.auth_config.verification_policy());
                }
                #[cfg(feature = "private-preview")]
                if let Some(generation) = &mut prepared {
                    generation.attach(&state);
                }
                Ok((
                    Generation {
                        number,
                        routes: bind(state.clone()),
                        state,
                    },
                    prepared,
                ))
            },
        );

        let shutdown_grace = Duration::from_millis(server.admission.max_queue_wait_ms.get())
            + Duration::from_secs(1);
        let shutdown = async move {
            #[cfg(not(feature = "private-preview"))]
            let active = {
                if preview.is_some() {
                    let _ = log.try_send("private preview listener unavailable".into());
                }
                false
            };
            #[cfg(feature = "private-preview")]
            let listener = if let Some((path, generation)) = preview {
                let listener = engine::preview::Listener::start(path, generation).await;
                let _ = log.try_send(
                    if listener.is_some() {
                        "private preview listener ready"
                    } else {
                        "private preview listener unavailable"
                    }
                    .into(),
                );
                listener
            } else {
                None
            };
            #[cfg(feature = "private-preview")]
            let active = listener.is_some();
            let (stop, _) = watch::channel(());
            let mut drains = JoinSet::new();
            // Signal::recv coalesces all notifications between polls. Await a
            // single build before polling again, so there is one pending bit and
            // no later build can finish first. Workers never publish.
            let reloads = async {
                while hangup.recv().await.is_some() {
                    // Close preview before building. Even a rejected release
                    // leaves it closed while ordinary traffic retains its version.
                    #[cfg(feature = "private-preview")]
                    if let Some(preview) = &listener {
                        preview.retire();
                    }
                    let start = Instant::now();
                    let Some(old) = current.load_full() else {
                        break;
                    };
                    let build = Arc::clone(&build);
                    match tokio::task::spawn_blocking(move || build(old, active))
                        .await
                        .unwrap_or(Err("worker"))
                    {
                        Ok((next, prepared)) => {
                            #[cfg(not(feature = "private-preview"))]
                            drop(prepared);
                            let number = next.number;
                            let (retired, immediate) = publish(&current, next);
                            #[cfg(feature = "private-preview")]
                            if let Some(preview) = &listener {
                                preview.publish(prepared);
                            }
                            while drains.try_join_next().is_some() {}
                            let sockets =
                                retired.state.graphql_websocket_server.connections.clone();
                            let drain = watch_sockets(&mut drains, &sockets, stop.subscribe());
                            if immediate {
                                // Include older provider-free generations whose
                                // sockets are still in the normal grace period.
                                stop.send_replace(());
                            }
                            let _ = log.try_send(format!(
                                "published metadata generation {number} in {} us{notice}",
                                start.elapsed().as_micros()
                            ));
                            // Destroy an unused schema off the async path. Don't
                            // let old generations queue up behind the builder.
                            let _ = tokio::task::spawn_blocking(move || drop(retired)).await;
                            // No session, upgrade task or bound route can still
                            // register a socket if we own the only reference.
                            if Arc::strong_count(&sockets.0) == 1 {
                                drain.abort();
                            }
                        }
                        Err(stage) => {
                            failures.fetch_add(1, Ordering::Relaxed);
                            let _ = log.try_send(format!(
                                "metadata reload failed during {stage}, retaining current generation"
                            ));
                        }
                    }
                }
            };
            tokio::select! {
                biased;
                () = axum_ext::shutdown_signal() => (),
                () = reloads => (),
            }
            // Stop issuing snapshots first. A selected upgrade may still be
            // waiting for admission, with no entry in the registry yet. Keep
            // watching until the last route or session releases that registry.
            #[cfg(feature = "private-preview")]
            drop(listener);
            let active = current.swap(None).expect("running until shutdown");
            watch_sockets(
                &mut drains,
                &active.state.graphql_websocket_server.connections,
                stop.subscribe(),
            );
            drop(stop);
            let _ = tokio::task::spawn_blocking(move || drop(active)).await;
            // Let the outgoing tasks flush their restart frames without making
            // server shutdown depend on a peer that stopped reading.
            let _ = timeout(shutdown_grace, async {
                while drains.join_next().await.is_some() {}
            })
            .await;
        };
        Ok((app, shutdown))
    }

    #[cfg(test)]
    fn test_options() -> ServerOptions {
        use clap::Parser as _;
        ServerOptions::try_parse_from([
            "mokeql",
            "--metadata-path",
            "tests/mokeql_names/metadata.json",
            "--authn-config-path",
            "../../static/auth/noauth_config_v3.json",
        ])
        .unwrap()
    }

    #[cfg(test)]
    #[tokio::test]
    async fn dispatch_sees_the_successor_before_retiring_the_old_cache() {
        use super::entitlement_fixture as fixture;
        use fixture::entitlements::{EntitlementResolver, EntitlementStage, Lookup, Resolution};

        struct ObserveRetirement {
            current: std::sync::Weak<ArcSwapOption<Generation>>,
            observed: Arc<AtomicU64>,
        }

        impl EntitlementResolver for ObserveRetirement {
            fn resolve<'a>(&'a self, _: Lookup<'a>) -> Resolution<'a> {
                unreachable!("publication does not resolve grants")
            }

            fn retire(&self) {
                let active = self.current.upgrade().unwrap().load_full().unwrap();
                self.observed.store(active.number, Ordering::Relaxed);
            }
        }

        let current = Arc::new(ArcSwapOption::empty());
        let observed = Arc::new(AtomicU64::new(0));
        let stage = EntitlementStage::new(
            1,
            ["x-mokeql-projects"],
            ObserveRetirement {
                current: Arc::downgrade(&current),
                observed: Arc::clone(&observed),
            },
        )
        .unwrap();
        let generation = |number, provider| Generation {
            number,
            state: fixture::state(&fixture::jwt_config(true), provider),
            routes: Router::new(),
        };
        current.store(Some(Arc::new(generation(1, Some(stage)))));
        let (retired, immediate) = publish(&current, generation(2, None));
        assert!(immediate);
        assert_eq!(retired.number, 1);
        assert_eq!(observed.load(Ordering::Relaxed), 2);
    }

    // Fill the sender deterministically without relying on socket buffer sizes.
    #[cfg(test)]
    #[tokio::test(start_paused = true)]
    async fn a_full_websocket_channel_cannot_extend_old_permissions() {
        let state = super::super::load_state(&test_options()).unwrap();
        let sockets = &state.graphql_websocket_server.connections;
        let (send, mut receive) = tokio::sync::mpsc::channel(1);
        send.try_send(graphql_ws::Message::Raw(ws::Message::Ping(vec![])))
            .unwrap();
        let connection = graphql_ws::Connection::new(
            graphql_ws::WebSocketId::new(),
            graphql_ws::Context {
                connection_expiry: graphql_ws::ConnectionExpiry::Never,
                http_context: state.http_context,
                expose_internal_errors: state.expose_internal_errors,
                project_id: None,
                schema: state.graphql_state,
                metadata: state.resolved_metadata,
                auth_config: state.auth_config,
                metrics: graphql_ws::NoOpWebSocketMetrics,
                handshake_headers: Arc::default(),
                auth_mode_header: state.auth_mode_header,
            },
            send,
        );
        let session = connection.protocol_init_state.clone();
        sockets
            .0
            .write()
            .await
            .insert(connection.id.clone(), connection);
        let mut drains = JoinSet::new();
        let (_shutdown, stopping) = watch::channel(());
        watch_sockets(&mut drains, sockets, stopping);
        assert!(session.try_read().is_ok());
        sleep(WEBSOCKET_DRAIN + Duration::from_secs(1)).await;
        // handle_subscribe must read this state before executing anything.
        assert!(
            session.try_read().is_err(),
            "retired permissions still usable"
        );
        receive.recv().await.unwrap();
        assert!(matches!(
            receive.recv().await,
            Some(graphql_ws::Message::Raw(ws::Message::Close(Some(frame)))) if frame.code == ws::close_code::NORMAL
        ));
    }

    // Observe ownership at the server boundary without adding a production
    // registry of retired schemas. The client stays connected through the swap.
    #[cfg(test)]
    #[tokio::test]
    async fn an_idle_client_releases_the_previous_schema_caches_and_catalogs() {
        use rustix::process::{Signal, getpid, kill_process};
        let server = test_options();
        let state = super::super::load_state(&server).unwrap();
        let schema = Arc::downgrade(&state.graphql_state);
        let metadata = Arc::downgrade(&state.resolved_metadata);
        let mcp = Arc::downgrade(&state.mcp_catalog);
        let jsonapi = Arc::downgrade(&state.jsonapi_catalog);
        let caches = state.tier1.as_ref().map(Arc::downgrade);
        let (app, shutdown) = super::install(&server, state, None, None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(engine::serve(
            listener,
            app,
            engine::node_connection_bound(server.max_connections),
            shutdown,
        ));
        let client = reqwest::Client::new();
        let query = || {
            client
                .post(format!("http://{address}/graphql"))
                .json(&serde_json::json!({"query":"{ __typename }"}))
        };
        let before: serde_json::Value = query().send().await.unwrap().json().await.unwrap();
        assert!(before["data"]["__typename"].is_string(), "{before}");
        kill_process(getpid(), Signal::HUP).unwrap();
        timeout(Duration::from_secs(5), async {
            while [
                schema.strong_count(),
                metadata.strong_count(),
                mcp.strong_count(),
                jsonapi.strong_count(),
                caches.as_ref().map_or(0, std::sync::Weak::strong_count),
            ] != [0; 5]
            {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("previous generation still live with only an idle client");
        let after: serde_json::Value = query().send().await.unwrap().json().await.unwrap();
        assert_eq!(after, before);
    }
}
