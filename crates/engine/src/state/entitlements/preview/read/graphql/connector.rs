//! One private NDC query. No ordinary client, coalescing, plugins or result store.
use super::{OperationType, Projection, QueryExecutionPlan, Read, Reason, Stop};
use execute::ndc::NdcQueryRequest;

pub(super) fn defer(
    plan: QueryExecutionPlan,
    projection: Projection,
    bound: usize,
    client: reqwest::Client,
) -> Option<Read> {
    let connector = &plan.data_connector;
    let mut url = connector.url.get_url(OperationType::Query).clone();
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
    {
        return None;
    }
    let base = url.clone();
    url.set_fragment(None);
    url.path_segments_mut().ok()?.pop_if_empty().push("query");
    let mut headers =
        execute::ndc::append_request_context_headers(&connector.headers.0, None, connector)
            .ok()?
            .into_owned();
    headers.insert(
        ndc_models::VERSION_HEADER_NAME,
        reqwest::header::HeaderValue::from_static(
            match connector.capabilities.supported_ndc_version {
                metadata_resolve::NdcVersion::V01 => "0.1.0",
                metadata_resolve::NdcVersion::V02 => "0.2.0",
            },
        ),
    );
    let builder = client
        .post(url)
        .headers(headers)
        .header("cache-control", "no-store");
    let request = match execute::make_ndc_query_request(plan).ok()? {
        NdcQueryRequest::V01(body) => builder.json(&body),
        NdcQueryRequest::V02(body) => builder.json(&body),
    }
    .build()
    .ok()?;
    Some(Box::new(move || {
        let Some(permit) = execute::ndc::try_preview_permit(&base) else {
            return Box::pin(async { Err(Stop::Denied(Reason::Policy)) });
        };
        let send = client.execute(request);
        Box::pin(async move {
            let failure = || Stop::Failed(Reason::Read);
            let response = send.await.map_err(|_| failure())?;
            let bytes = crate::preview::bounded_reply(response, bound).await?;
            drop(permit);
            projection.reply(&bytes).ok_or_else(failure)
        })
    }))
}
