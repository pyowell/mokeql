// MokeQL modified this upstream file: adds the build_ndc_request span of the latency budget
pub mod v01;
pub mod v02;

use crate::{error, ndc};
use metadata_resolve::data_connectors::NdcVersion;
use plan_types::{MutationExecutionPlan, QueryExecutionPlan};
use tracing_util::SpanVisibility;

pub fn make_ndc_query_request(
    query_execution_plan: QueryExecutionPlan,
) -> Result<ndc::NdcQueryRequest, error::FieldError> {
    tracing_util::global_tracer().in_span(
        "build_ndc_request",
        "Build the NDC request",
        SpanVisibility::Internal,
        || match query_execution_plan
            .data_connector
            .capabilities
            .supported_ndc_version
        {
            NdcVersion::V01 => Ok(ndc::NdcQueryRequest::V01(Box::new(
                v01::make_query_request(query_execution_plan)?,
            ))),
            NdcVersion::V02 => Ok(ndc::NdcQueryRequest::V02(Box::new(
                v02::make_query_request(query_execution_plan)?,
            ))),
        },
    )
}

pub fn make_ndc_mutation_request(
    mutation_execution_plan: MutationExecutionPlan,
) -> Result<ndc::NdcMutationRequest, error::FieldError> {
    tracing_util::global_tracer().in_span(
        "build_ndc_request",
        "Build the NDC request",
        SpanVisibility::Internal,
        || match mutation_execution_plan
            .data_connector
            .capabilities
            .supported_ndc_version
        {
            NdcVersion::V01 => Ok(ndc::NdcMutationRequest::V01(v01::make_mutation_request(
                mutation_execution_plan,
            )?)),
            NdcVersion::V02 => Ok(ndc::NdcMutationRequest::V02(v02::make_mutation_request(
                mutation_execution_plan,
            )?)),
        },
    )
}
