//! Only immutable generation inputs cross this seam.
use super::{
    Generation, Reason, Stop,
    gateway::{Plan, Selection},
    operator::Session,
};
use std::sync::Arc;
mod graphql;

pub(super) struct Reads {
    catalog: Arc<mcp::Catalog>,
    schema: Arc<lang_graphql::schema::Schema<graphql_schema::GDS>>,
    metadata: Arc<metadata_resolve::Metadata>,
    limit: usize,
    client: reqwest::Client,
}

impl Generation {
    pub fn attach(&mut self, state: &crate::EngineState) {
        let plugins = &state.resolved_metadata.plugin_configs;
        if plugins.pre_parse_plugins.is_empty()
            && plugins.pre_route_plugins.is_empty()
            && plugins.pre_ndc_request_plugins.is_empty()
            && plugins.pre_ndc_response_plugins.is_empty()
            && plugins.pre_response_plugins.sync_hooks.is_empty()
            && plugins.pre_response_plugins.async_hooks.is_empty()
        {
            let Ok(client) = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .pool_max_idle_per_host(2)
                .build()
            else {
                return;
            };
            self.reads = Some(Reads {
                client,
                catalog: state.mcp_catalog.clone(),
                schema: state.graphql_state.clone(),
                metadata: state.resolved_metadata.clone(),
                limit: state
                    .http_context
                    .ndc_response_size_limit
                    .unwrap_or(usize::MAX)
                    .min(super::gateway::MAX_BYTES),
            });
        }
    }
}

pub(super) fn plan(
    generation: &Generation,
    selection: &Selection,
    operator: Session,
    target: Session,
) -> Plan {
    let deny = (vec![], Err(Stop::Denied(Reason::Policy)));
    let Some(reads) = &generation.reads else {
        return deny;
    };
    match selection {
        Selection::Missing(_) => deny,
        Selection::Query { query, approval } => {
            let Some(review) = approval
                .as_ref()
                .filter(|review| review.release_digest == generation.digest())
            else {
                return deny;
            };
            graphql::plan(reads, query, &review.models, operator, target)
        }
        Selection::Tools { modern } => {
            let Some(result) = reads.catalog.preview_tools(
                &operator.role,
                &target.role,
                *modern,
                super::gateway::MAX_BYTES,
            ) else {
                return deny;
            };
            (
                vec![],
                Ok(Box::new(move || {
                    Box::pin(async move {
                        serde_json::to_vec(&result).map_err(|_| Stop::Failed(Reason::Read))
                    })
                })),
            )
        }
    }
}
