//! Execute just the validated model read. No decoded-call cache, result
//! lookup, flight, legacy text copy or client-supplied data to store.
use super::*;
use crate::{DecodedCall, working_sets::Refusal};

pub struct Snapshot {
    response: RawResponse,
    shape: Arc<RootShape>,
    pub source: Arc<metadata_resolve::DataConnectorLink>,
    count: usize,
}

impl Snapshot {
    pub fn rows(&self) -> impl Iterator<Item = Result<Box<RawValue>, Refusal>> + '_ {
        (0..self.count).map(|index| {
            let mut row = Vec::new();
            rowset_writer::write_response_row(&mut row, &self.response, &self.shape, index)
                .map_err(|_| Refusal::Unavailable)?;
            // Compact raw connector leaves without parsing numbers into floats.
            let mut quoted = false;
            let mut escaped = false;
            row.retain(|&byte| {
                if escaped {
                    escaped = false;
                } else if byte == b'"' {
                    quoted = !quoted;
                } else if quoted && byte == b'\\' {
                    escaped = true;
                }
                quoted || !byte.is_ascii_whitespace()
            });
            RawValue::from_string(String::from_utf8(row).map_err(|_| Refusal::Unavailable)?)
                .map_err(|_| Refusal::Unavailable)
        })
    }

    pub async fn execute(
        engine: EngineContext<'_>,
        session: &Session,
        headers: &HeaderMap,
        call: DecodedCall,
        max_rows: usize,
        source_bytes: usize,
    ) -> Result<Self, Refusal> {
        let forwarded = forwarded_headers(headers);
        let queries = plan_call(engine, session, &forwarded, &call.request)
            .map_err(|_| Refusal::InvalidQuery)?;
        let tree = queries
            .first()
            .filter(|_| queries.len() == 1)
            .ok_or(Refusal::InvalidQuery)?
            .1;
        // One bounded response only. Remote plans can fan out, and a
        // connector hook can substitute a response outside the byte cap.
        let source = tree.query_execution_plan.data_connector.clone();
        let plugins = &engine.metadata.plugin_configs;
        if !tree.remote_join_executions.is_empty()
            || !tree.remote_predicates.0.is_empty()
            || plugins.pre_ndc_request_plugins.contains_key(&source.name)
            || plugins.pre_ndc_response_plugins.contains_key(&source.name)
            || !matches!(&*call.shape, RootShape::Rows { shape, cardinality: Cardinality::Many } if bounded(shape))
        {
            return Err(Refusal::InvalidQuery);
        }
        let http = engine_types::HttpContext {
            client: engine.http_context.client.clone(),
            ndc_response_size_limit: Some(
                engine
                    .http_context
                    .ndc_response_size_limit
                    .unwrap_or(source_bytes)
                    .min(source_bytes),
            ),
            ndc_flights: None,
        };
        let mut results = execute_all(
            EngineContext {
                http_context: &http,
                ..engine
            },
            session,
            &forwarded,
            queries,
            &Outputs::One(&call.shape, &call.process_response_as),
        )
        .await
        .map_err(|e| match e {
            CallError::Execute(execute::FieldError::InternalError(
                execute::FieldInternalError::NDCUnexpected(
                    execute::NDCUnexpectedError::NDCClientError(
                        execute::ndc::client::Error::ResponseTooLarge(_),
                    ),
                ),
            )) => Refusal::TooLarge,
            _ => Refusal::Unavailable,
        })?;
        let (_, response) = results.pop().ok_or(Refusal::Unavailable)?;
        let [set] = response.rowsets() else {
            return Err(Refusal::Unavailable);
        };
        let count = set.rows.as_ref().ok_or(Refusal::Unavailable)?.len();
        if count > max_rows {
            return Err(Refusal::TooLarge);
        }
        Ok(Self {
            response,
            source,
            count,
            shape: call.shape,
        })
    }
}

// The compiled selection has unique aliases. Each field consumes the
// identically named input once, and local relationships remove the rowset
// wrapper. Exclude shapes which can expand a row during projection.
fn bounded(shape: &rowset_writer::OutputShape) -> bool {
    use rowset_writer::FieldSource;
    shape.fields().all(|(key, field)| match field {
        FieldSource::Column(column) => key == column.as_str(),
        FieldSource::Relationship { column, shape, .. } => key == column.as_str() && bounded(shape),
        _ => false,
    })
}
