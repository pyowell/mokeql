// MokeQL modified this upstream file: sends the connector name header as x-mokeql-connector-name, from mokeql-brand, and returns query responses with raw leaves (ADR 0014 step 2); /query requests join identical ones in flight, and writes bump the coalescing write epoch
pub mod client;
mod limits;
#[cfg(feature = "private-preview")]
pub use limits::try_preview_permit;
pub mod migration;
pub mod plugins;
pub mod types;
use hasura_authn_core::Session;
use metadata_resolve::LifecyclePluginConfigs;
use plugins::{
    execute_pre_ndc_mutation_explain_request_plugins,
    execute_pre_ndc_mutation_explain_response_plugins, execute_pre_ndc_mutation_request_plugins,
    execute_pre_ndc_mutation_response_plugins, execute_pre_ndc_query_explain_request_plugins,
    execute_pre_ndc_query_explain_response_plugins, execute_pre_ndc_query_request_plugins,
    execute_pre_ndc_query_response_plugins,
};
use pre_ndc_request_plugin::execute::PreNdcRequestPluginResponse;
pub use types::*;

use std::borrow::Cow;
use std::sync::Arc;

use http::HeaderMap;

use lang_graphql::ast::common as ast;
use tracing_util::{AttributeVisibility, SpanVisibility, set_attribute_on_active_span};

use crate::error;
use engine_types::{HttpContext, ProjectId};

use mokeql_brand::CONNECTOR_NAME_HEADER;

/// Executes a NDC operation
pub async fn execute_ndc_query(
    http_context: &HttpContext,
    plugins: &LifecyclePluginConfigs,
    session: &Session,
    request_headers: &http::HeaderMap,
    query: &NdcQueryRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    execution_span_attribute: &'static str,
    field_span_attribute: String,
    project_id: Option<&ProjectId>,
) -> Result<rowset_writer::RawResponse, error::FieldError> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "execute_ndc_query",
            format!(
                "Execute {} query using data connector {}",
                field_span_attribute, data_connector.name
            ),
            SpanVisibility::User,
            || {
                Box::pin(async {
                    set_attribute_on_active_span(
                        AttributeVisibility::Default,
                        "operation",
                        execution_span_attribute,
                    );
                    set_attribute_on_active_span(
                        AttributeVisibility::Default,
                        "field",
                        field_span_attribute,
                    );
                    let connector_response = fetch_from_data_connector(
                        http_context,
                        plugins,
                        session,
                        request_headers,
                        query,
                        data_connector,
                        project_id,
                    )
                    .await?;
                    Ok(connector_response)
                })
            },
        )
        .await
}

pub async fn fetch_from_data_connector(
    http_context: &HttpContext,
    plugins: &LifecyclePluginConfigs,
    session: &Session,
    request_headers: &http::HeaderMap,
    query_request: &NdcQueryRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<rowset_writer::RawResponse, client::Error> {
    let tracer = tracing_util::global_tracer();

    let plugin_execution_result = execute_pre_ndc_query_request_plugins(
        &plugins.pre_ndc_request_plugins,
        data_connector,
        http_context,
        session,
        request_headers,
        query_request,
    )
    .await?;

    // plugin can return nothing, a new request to be used, or a response to be returned immediately
    let owned_request;
    let query_request = match plugin_execution_result {
        None => query_request,
        Some(PreNdcRequestPluginResponse::NdcRequest(ndc_request)) => {
            owned_request = ndc_request;
            &owned_request
        }
        Some(PreNdcRequestPluginResponse::NdcResponse(ndc_response)) => {
            return Ok(ndc_response.into_raw());
        }
    };

    // A pre-NDC-response plugin gets and returns a typed response, so with one configured for
    // this connector the response is decoded typed (ADR 0014 step 2).
    let decode_raw = !plugins
        .pre_ndc_response_plugins
        .contains_key(&data_connector.name);

    let response = tracer
        .in_span_async(
            "fetch_from_data_connector",
            "Fetch from data connector",
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Query),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: http_context.ndc_flights.as_ref(),
                    };
                    if decode_raw {
                        client::query_post_raw(ndc_config, query_request)
                            .await
                            .map(Fetched::Raw)
                    } else {
                        client::query_post(ndc_config, query_request)
                            .await
                            .map(Fetched::Typed)
                    }
                    // .map_err(error::RequestError::from) // error::Error -> InternalError -> Error
                })
            },
        )
        .await?;
    let response = match response {
        Fetched::Raw(response) => return Ok(response),
        Fetched::Typed(response) => response,
    };

    let response = execute_pre_ndc_query_response_plugins(
        &plugins.pre_ndc_response_plugins,
        data_connector,
        http_context,
        session,
        query_request,
        &response,
    )
    .await?
    .unwrap_or(response);

    Ok(response.into_raw())
}

/// A query response as the client decoded it: raw, or typed for a plugin.
enum Fetched {
    Raw(rowset_writer::RawResponse),
    Typed(NdcQueryResponse),
}

/// Bumps the coalescing write epoch when the write it guards ends, by any outcome: a read that
/// starts after that cannot join a flight from before it.
fn write_guard(
    http_context: &HttpContext,
) -> Option<coalesce::WriteGuard<'_, coalesce::ndc::NdcKey, coalesce::ndc::NdcFlightOutput>> {
    http_context
        .ndc_flights
        .as_deref()
        .map(coalesce::Flights::write_guard)
}

// This function appends engine-managed protocol headers to the HeaderMap defined
// by the data_connector object.
pub fn append_request_context_headers<'a>(
    headers: &'a HeaderMap,
    project_id: Option<&ProjectId>,
    data_connector: &metadata_resolve::DataConnectorLink,
) -> Result<Cow<'a, HeaderMap>, client::Error> {
    let mut modified_headers = headers.clone();

    modified_headers.insert(
        CONNECTOR_NAME_HEADER,
        reqwest::header::HeaderValue::from_str(&format!(
            "{}:{}",
            data_connector.name.subgraph, data_connector.name.name
        ))?,
    );

    if let Some(project_id) = project_id {
        modified_headers.append(
            "project-id",
            reqwest::header::HeaderValue::from_str(&project_id.0)?,
        );
    }

    Ok(Cow::Owned(modified_headers))
}

/// Executes a NDC mutation
pub(crate) async fn execute_ndc_mutation(
    http_context: &HttpContext,
    plugins: &LifecyclePluginConfigs,
    session: &Session,
    request_headers: &http::HeaderMap,
    query: &NdcMutationRequest,
    data_connector: &Arc<metadata_resolve::DataConnectorLink>,
    execution_span_attribute: &'static str,
    field_span_attribute: String,
    project_id: Option<&ProjectId>,
) -> Result<NdcMutationResponse, error::FieldError> {
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "execute_ndc_mutation",
            format!(
                "Execute {} mutation using data connector {}",
                field_span_attribute, data_connector.name
            ),
            SpanVisibility::User,
            || {
                Box::pin(async {
                    set_attribute_on_active_span(
                        AttributeVisibility::Default,
                        "operation",
                        execution_span_attribute,
                    );
                    set_attribute_on_active_span(
                        AttributeVisibility::Default,
                        "field",
                        field_span_attribute,
                    );
                    let connector_response = fetch_from_data_connector_mutation(
                        http_context,
                        plugins,
                        session,
                        request_headers,
                        query,
                        data_connector,
                        project_id,
                    )
                    .await?;
                    Ok(connector_response)
                })
            },
        )
        .await
}

pub async fn fetch_from_data_connector_mutation(
    http_context: &HttpContext,
    plugins: &LifecyclePluginConfigs,
    session: &Session,
    request_headers: &http::HeaderMap,
    query_request: &NdcMutationRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<NdcMutationResponse, client::Error> {
    let _write = write_guard(http_context);
    let tracer = tracing_util::global_tracer();

    let plugin_execution_result = execute_pre_ndc_mutation_request_plugins(
        &plugins.pre_ndc_request_plugins,
        data_connector,
        http_context,
        session,
        request_headers,
        query_request,
    )
    .await?;

    // plugin can return nothing, a new request to be used, or a response to be returned immediately
    let owned_request;
    let query_request = match plugin_execution_result {
        None => query_request,
        Some(PreNdcRequestPluginResponse::NdcRequest(ndc_request)) => {
            owned_request = ndc_request;
            &owned_request
        }
        Some(PreNdcRequestPluginResponse::NdcResponse(ndc_response)) => return Ok(ndc_response),
    };

    let response = tracer
        .in_span_async(
            "fetch_from_data_connector_mutation",
            format!("Execute mutation on data connector {}", data_connector.name),
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Mutation),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: None,
                    };
                    client::mutation_post(ndc_config, query_request).await
                })
            },
        )
        .await?;

    let response = execute_pre_ndc_mutation_response_plugins(
        &plugins.pre_ndc_response_plugins,
        data_connector,
        http_context,
        session,
        query_request,
        &response,
    )
    .await?
    .unwrap_or(response);

    Ok(response)
}

pub async fn fetch_from_data_connector_explain(
    http_context: &HttpContext,
    plugins: &LifecyclePluginConfigs,
    session: &Session,
    request_headers: &http::HeaderMap,
    query_request: &NdcQueryRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<NdcExplainResponse, client::Error> {
    let tracer = tracing_util::global_tracer();

    let plugin_execution_result = execute_pre_ndc_query_explain_request_plugins(
        &plugins.pre_ndc_request_plugins,
        data_connector,
        http_context,
        session,
        request_headers,
        query_request,
    )
    .await?;

    // plugin can return nothing, a new request to be used, or a response to be returned immediately
    let owned_request;
    let query_request = match plugin_execution_result {
        None => query_request,
        Some(PreNdcRequestPluginResponse::NdcRequest(ndc_request)) => {
            owned_request = ndc_request;
            &owned_request
        }
        Some(PreNdcRequestPluginResponse::NdcResponse(ndc_response)) => return Ok(ndc_response),
    };

    let response = tracer
        .in_span_async(
            "fetch_from_data_connector_explain",
            format!("Execute explain on data connector {}", data_connector.name),
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Query),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: None,
                    };
                    client::explain_query_post(ndc_config, query_request).await
                })
            },
        )
        .await?;

    let response = execute_pre_ndc_query_explain_response_plugins(
        &plugins.pre_ndc_response_plugins,
        data_connector,
        http_context,
        session,
        query_request,
        &response,
    )
    .await?
    .unwrap_or(response);

    Ok(response)
}

pub async fn fetch_from_data_connector_mutation_explain(
    http_context: &HttpContext,
    plugins: &LifecyclePluginConfigs,
    session: &Session,
    request_headers: &http::HeaderMap,
    query_request: &NdcMutationRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<NdcExplainResponse, client::Error> {
    let tracer = tracing_util::global_tracer();

    let plugin_execution_result = execute_pre_ndc_mutation_explain_request_plugins(
        &plugins.pre_ndc_request_plugins,
        data_connector,
        http_context,
        session,
        request_headers,
        query_request,
    )
    .await?;

    // plugin can return nothing, a new request to be used, or a response to be returned immediately
    let owned_request;
    let query_request = match plugin_execution_result {
        None => query_request,
        Some(PreNdcRequestPluginResponse::NdcRequest(ndc_request)) => {
            owned_request = ndc_request;
            &owned_request
        }
        Some(PreNdcRequestPluginResponse::NdcResponse(ndc_response)) => return Ok(ndc_response),
    };

    let response = tracer
        .in_span_async(
            "fetch_from_data_connector_mutation_explain",
            format!(
                "Execute mutation explain on data connector {}",
                data_connector.name
            ),
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Mutation),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: None,
                    };
                    client::explain_mutation_post(ndc_config, query_request).await
                })
            },
        )
        .await?;

    let response = execute_pre_ndc_mutation_explain_response_plugins(
        &plugins.pre_ndc_response_plugins,
        data_connector,
        http_context,
        session,
        query_request,
        &response,
    )
    .await?
    .unwrap_or(response);

    Ok(response)
}

pub async fn fetch_from_data_connector_insert_rel(
    http_context: &HttpContext,
    insert_request: &ndc_models::RelationalInsertRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<ndc_models::RelationalInsertResponse, client::Error> {
    let _write = write_guard(http_context);
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "fetch_from_data_connector_insert_rel",
            format!(
                "Execute relational insert on data connector {}",
                data_connector.name
            ),
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Mutation),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: None,
                    };
                    client::mutation_relational_insert_post(ndc_config, insert_request).await
                })
            },
        )
        .await
}

pub async fn fetch_from_data_connector_update_rel(
    http_context: &HttpContext,
    update_request: &ndc_models::RelationalUpdateRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<ndc_models::RelationalUpdateResponse, client::Error> {
    let _write = write_guard(http_context);
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "fetch_from_data_connector_update_rel",
            format!(
                "Execute relational update on data connector {}",
                data_connector.name
            ),
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Mutation),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: None,
                    };
                    client::mutation_relational_update_post(ndc_config, update_request).await
                })
            },
        )
        .await
}

pub async fn fetch_from_data_connector_delete_rel(
    http_context: &HttpContext,
    delete_request: &ndc_models::RelationalDeleteRequest,
    data_connector: &metadata_resolve::DataConnectorLink,
    project_id: Option<&ProjectId>,
) -> Result<ndc_models::RelationalDeleteResponse, client::Error> {
    let _write = write_guard(http_context);
    let tracer = tracing_util::global_tracer();
    tracer
        .in_span_async(
            "fetch_from_data_connector_delete_rel",
            format!(
                "Execute relational delete on data connector {}",
                data_connector.name
            ),
            SpanVisibility::Internal,
            || {
                Box::pin(async {
                    let headers = append_request_context_headers(
                        &data_connector.headers.0,
                        project_id,
                        data_connector,
                    )?;
                    let ndc_config = client::Configuration {
                        base_path: data_connector.url.get_url(ast::OperationType::Mutation),
                        // This is isn't expensive, reqwest::Client is behind an Arc
                        client: http_context.client.clone(),
                        headers,
                        response_size_limit: http_context.ndc_response_size_limit,
                        flights: None,
                    };
                    client::mutation_relational_delete_post(ndc_config, delete_request).await
                })
            },
        )
        .await
}
