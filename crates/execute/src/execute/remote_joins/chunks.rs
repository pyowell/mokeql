//! One ordered foreach response per join location, before any nested joins.
use crate::error::{FieldError, NDCUnexpectedError};
use indexmap::IndexSet;
use metadata_resolve::QualifiedTypeReference;
use plan_types::{RemoteJoinVariableSet, VariableName};
use rowset_writer::{RawResponse, RemoteRows};
use serde_json as json;
use std::collections::BTreeMap;
use std::ops::Range;

pub(super) const THRESHOLD: usize = 512;
const FAN_OUT: usize = 2;
const _: () =
    assert!(FAN_OUT == 2 && FAN_OUT <= engine_types::ConnectorLimits::DEFAULT.max_concurrency);

/// One variable per key is common in large joins. Store its name and type
/// once for the batch instead of building a one-entry BTreeMap per row.
#[derive(Debug)]
pub(super) enum VariableSets {
    Maps(Vec<RemoteJoinVariableSet>),
    Column {
        name: VariableName,
        field_type: QualifiedTypeReference,
        values: IndexSet<json::Value>,
    },
}

impl VariableSets {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Maps(sets) => sets.len(),
            Self::Column { values, .. } => values.len(),
        }
    }

    /// Map directly into the target NDC version. Building an intermediate
    /// plan variable map would allocate and walk every key a second time.
    pub(super) fn query(
        &self,
        join: &plan_types::RemoteJoin,
        batch: Range<usize>,
    ) -> Result<crate::ndc::NdcQueryRequest, FieldError> {
        use crate::ndc::NdcQueryRequest;
        let mut query =
            super::super::ndc_request::make_ndc_query_request(join.target_ndc_execution.clone())?;
        match &mut query {
            NdcQueryRequest::V01(request) => {
                request.variables = Some(self.variables(join, batch)?);
            }
            NdcQueryRequest::V02(request) => {
                request.variables = Some(self.variables(join, batch)?);
            }
        }
        Ok(query)
    }

    fn variables<'a, Name: Ord + From<&'a str>>(
        &'a self,
        join: &plan_types::RemoteJoin,
        batch: Range<usize>,
    ) -> Result<Vec<BTreeMap<Name, json::Value>>, FieldError> {
        match self {
            Self::Column {
                name,
                field_type,
                values,
            } => values[batch]
                .iter()
                .map(|value| {
                    let value = super::map_remote_join_variable_value_to_target_connector(
                        value,
                        field_type,
                        &join.object_type_field_mappings,
                    )?;
                    Ok(BTreeMap::from([(Name::from(name.0.as_str()), value)]))
                })
                .collect(),
            Self::Maps(keys) => keys[batch]
                .iter()
                .map(|key| {
                    key.iter()
                        .map(|(name, variable)| {
                            let value = super::map_remote_join_variable_value_to_target_connector(
                                &variable.value,
                                &variable.variable_type,
                                &join.object_type_field_mappings,
                            )?;
                            Ok((Name::from(name.0.as_str()), value))
                        })
                        .collect()
                })
                .collect(),
        }
    }

    pub(super) fn remote_rows(self, columns: Vec<String>, rhs_response: RawResponse) -> RemoteRows {
        match self {
            Self::Column { values, .. } => RemoteRows::new(
                columns,
                values.into_iter().map(|value| vec![value]),
                rhs_response,
            ),
            Self::Maps(sets) => {
                let keys = sets.into_iter().map(|variable_set| {
                    variable_set
                        .into_values()
                        .map(|variable| variable.value)
                        .collect()
                });
                RemoteRows::new(columns, keys, rhs_response)
            }
        }
    }
}

pub(super) async fn fetch<F>(
    count: usize,
    size_limit: Option<usize>,
    send: impl Fn(Range<usize>) -> F,
) -> Result<RawResponse, FieldError>
where
    F: Future<Output = Result<RawResponse, FieldError>>,
{
    // Two balanced requests cap both the number of sends and the number
    // of retained responses, even for very large joins.
    let middle = count.div_ceil(FAN_OUT);
    let checked = |batch: Range<usize>| {
        let expected = batch.len();
        let request = send(batch);
        async move {
            let response = request.await?;
            let actual = response.rowsets().len();
            if actual != expected {
                return Err(NDCUnexpectedError::BadNDCResponse {
                    summary: format!("Expected {expected} foreach RowSets, got {actual}"),
                }
                .into());
            }
            Ok::<_, FieldError>(response)
        }
    };
    let (left, right) = futures::try_join!(checked(0..middle), checked(middle..count))?;
    // The client bounds each send. Also bound the combined array before
    // allocating it. Typed responses no longer retain their wire bytes.
    if let Some(limit) = size_limit
        && response_size(&left)?
            .saturating_add(response_size(&right)?)
            .saturating_sub(1)
            > limit
    {
        return Err(crate::ndc::client::Error::ResponseTooLarge(format!(
            "Size exceeds the limit {limit}"
        ))
        .into());
    }
    merge(left, right)
}

fn response_size(response: &RawResponse) -> Result<usize, FieldError> {
    if !response.body().is_empty() {
        return Ok(response.body().trim_ascii().len());
    }
    // Measure the compact typed representation one RowSet at a time.
    // Count the opening bracket, then one comma or final bracket per set.
    let mut size = 1usize;
    let mut scratch = Vec::new();
    for rows in response.rowsets() {
        let mut single = RawResponse::default();
        single.parts_mut().1.push(rows.clone());
        scratch.clear();
        serde_json::to_writer(&mut scratch, &single.into_rowsets()?)?;
        size = size.saturating_add(scratch.len() - 1);
    }
    Ok(size)
}

fn typed(response: RawResponse) -> Result<RawResponse, FieldError> {
    if response.body().is_empty() {
        return Ok(response);
    }
    // The raw decoder accepted these rows, so their wire shape is common
    // to both NDC versions. Release the raw index before decoding again.
    let body = response.into_parts().0;
    let rows = serde_json::from_slice(&body).map_err(crate::ndc::client::Error::from)?;
    Ok(RawResponse::from_rowsets(rows))
}

fn merge(left: RawResponse, right: RawResponse) -> Result<RawResponse, FieldError> {
    // The unchunked client falls back for the entire array. Leaving raw
    // leaves in one half could preserve escapes or accept invalid numbers.
    if left.body().is_empty() || right.body().is_empty() {
        let mut left = typed(left)?;
        let mut right = typed(right)?;
        left.parts_mut().1.append(right.parts_mut().1);
        return Ok(left);
    }

    // Raw leaves are offsets into one body. Rebuild only the enclosing array
    // and let the raw decoder index it, preserving every leaf byte.
    let left = left.into_parts().0;
    let right = right.into_parts().0;
    let left = left.trim_ascii();
    let right = right.trim_ascii();
    let mut body = Vec::with_capacity(left.len() + right.len() - 1);
    body.extend_from_slice(&left[..left.len() - 1]);
    body.push(b',');
    body.extend_from_slice(&right[1..]);
    Ok(RawResponse::decode(body)?)
}
