//! Opt-in GraphQL result caching. Probe after normalization, then establish
//! exact coverage from the plan before joining a flight or admitting bytes.
use super::{EngineState, Session, audit, persisted, persisted_rejection};
use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use graphql_frontend::{GraphQLResponse, NormalizedRequest, RequestError};
use graphql_ir::{NodeQueryPlan, RequestPlan};
use graphql_schema::{
    Annotation, GDS, InputAnnotation, ModelInputAnnotation, OutputAnnotation, RootFieldAnnotation,
};
use lang_graphql::{
    ast::common::OperationType,
    http::RawRequest,
    normalized_ast::{InputField, Operation, SelectionSet},
};
use mokeql_cache::{Bypass, Key, Loaded, Reply, Status};
use serde_json::Value;
use std::time::{Duration, Instant};
use tracing_util::baggage::BaggageExt as _;
use tracing_util::{SpanVisibility, Successful, global_tracer, set_status_on_current_span};

fn argument(arg: &InputField<'_, GDS>) -> Value {
    let mut value = arg.value.as_json();
    match arg.info.generic {
        // Legacy relationship order_by interprets field order as priority,
        // including when it appears under an aggregate's filter_input.
        Annotation::Input(InputAnnotation::Model(ModelInputAnnotation::ModelOrderByExpression)) => {
        }
        Annotation::Input(InputAnnotation::Model(
            ModelInputAnnotation::ModelFilterInputArgument,
        )) => {
            let ordering = arg.value.as_object().ok().and_then(|fields| {
                fields
                    .values()
                    .find(|child| {
                        matches!(
                            child.info.generic,
                            Annotation::Input(InputAnnotation::Model(
                                ModelInputAnnotation::ModelOrderByExpression
                            ))
                        )
                    })
                    .map(|child| child.name.as_str())
            });
            sort_filter(&mut value, ordering);
        }
        _ => value.sort_all_objects(),
    }
    value
}

fn sort_filter(value: &mut Value, ordering: Option<&str>) {
    if let Some(filter) = value.as_object_mut() {
        filter.sort_keys();
        for (name, child) in filter {
            if Some(name.as_str()) != ordering {
                child.sort_all_objects();
            }
        }
    }
}

#[test]
fn aggregate_filter_preserves_nested_ordering_priority() {
    use serde_json::json;
    let key = |mut v| {
        sort_filter(&mut v, Some("order_by"));
        serde_json::to_string(&v).unwrap()
    };
    assert_eq!(
        key(json!({"where":{"a":1,"b":2}})),
        key(json!({"where":{"b":2,"a":1}}))
    );
    let a = key(json!({"limit":1,"order_by":[{"artist":{"id":"Asc","name":"Desc"}}]}));
    assert_eq!(
        a,
        key(json!({"order_by":[{"artist":{"id":"Asc","name":"Desc"}}],"limit":1}))
    );
    assert_ne!(
        a,
        key(json!({"limit":1,"order_by":[{"artist":{"name":"Desc","id":"Asc"}}]}))
    );
}

// An ordered list, not a JSON map: the order of response aliases is observable.
// Model fields have one unconditional call. Leave polymorphic selections alone.
fn selection(set: &SelectionSet<'_, GDS>) -> Option<Value> {
    let mut fields = Vec::with_capacity(set.fields.len());
    for field in set.fields.values() {
        let call = field.field_call().ok()?;
        if field.field_calls.len() != 1
            || matches!(
                call.info.generic,
                Annotation::Output(OutputAnnotation::RelationshipToCommand(_))
            )
        {
            return None;
        }
        let mut arguments = serde_json::Map::new();
        for arg in call.arguments.values() {
            arguments.insert(arg.name.to_string(), argument(arg));
        }
        arguments.sort_keys();
        fields.push(Value::Array(vec![
            Value::String(field.alias.0.to_string()),
            Value::String(call.name.to_string()),
            Value::Object(arguments),
            selection(&field.selection_set)?,
        ]));
    }
    Some(Value::Array(fields))
}

fn candidate(runtime: &mcp::ResultCache, state: &EngineState, op: &Operation<'_, GDS>) -> bool {
    op.ty == OperationType::Query
        && op.directives.is_empty()
        && !op.selection_set.fields.is_empty()
        && op.selection_set.fields.values().all(|field| {
            let Ok(call) = field.field_call() else {
                return false;
            };
            let Annotation::Output(OutputAnnotation::RootField(RootFieldAnnotation::Model {
                name,
                ..
            })) = call.info.generic
            else {
                return false;
            };
            runtime.covers(&state.resolved_metadata, name)
        })
}

fn key(
    state: &EngineState,
    runtime: &mcp::ResultCache,
    session: &Session,
    headers: &HeaderMap,
    request: &RawRequest,
    op: &Operation<'_, GDS>,
    fields: Value,
) -> Result<Key, Bypass> {
    if session.role.0 == "admin"
        && headers.get_all(header::CACHE_CONTROL).iter().any(|v| {
            v.to_str().is_ok_and(|s| {
                s.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("no-cache"))
            })
        })
    {
        return Err(Bypass::NoCache);
    }
    let epoch = state
        .http_context
        .ndc_flights
        .as_ref()
        .ok_or(Bypass::NoEpoch)?
        .epoch();
    // Auth webhooks can add baggage independently of session variables.
    // Hooks and connectors receive that header even if no policy lists it.
    let propagated = (!tracing_util::Context::current().baggage().is_empty())
        .then(tracing_util::get_trace_headers);
    let baggage = propagated
        .as_ref()
        .and_then(|h| h.get("baggage"))
        .map(HeaderValue::as_bytes);
    let operation = serde_json::to_string(&("graphql", &op.name, fields, baggage))
        .map_err(|_| Bypass::InvalidKey)?;
    let args = serde_json::to_value(&request.variables).map_err(|_| Bypass::InvalidKey)?;
    // The digest includes the names as well as the values. An absent
    // dependency cannot hit an entry admitted with that header present.
    Key::new(
        runtime.store().1,
        epoch,
        &operation,
        &args,
        &session.role.0,
        &session.variables.result_key(),
        runtime.header_names().filter(|n| headers.contains_key(*n)),
        headers,
    )
}

enum Answer {
    PersistedMiss,
    Cache(Reply, Duration),
    Executed(GraphQLResponse, Option<&'static str>),
}

pub(super) async fn handle(
    state: &EngineState,
    runtime: &mcp::ResultCache,
    session: &Session,
    headers: &HeaderMap,
    request: RawRequest,
    persisted: Option<persisted::Persisted>,
) -> Response {
    let tracer = global_tracer();
    let answer = tracer
        .in_span_async(
            "handle_request",
            "Handle request",
            SpanVisibility::User,
            || {
                Box::pin(tracer.in_span_async(
                    "execute_query",
                    "Execute query request",
                    SpanVisibility::User,
                    || Box::pin(run(state, runtime, session, headers, &request, persisted)),
                ))
            },
        )
        .await;
    match answer {
        Ok(Answer::PersistedMiss) => {
            audit::failure(audit::Failure::PersistedQueryMiss);
            persisted_rejection(persisted::Rejection::NotFound)
        }
        Ok(Answer::Cache(result, elapsed)) => reply(result, elapsed),
        Ok(Answer::Executed(result, bypass)) => {
            let mut response = plain(result);
            if let Some(status) = bypass {
                decorate(
                    &mut response,
                    status,
                    Duration::ZERO,
                    Duration::ZERO,
                    Duration::ZERO,
                );
            }
            response
        }
        Err(e) => plain(GraphQLResponse::from_error(
            &e,
            state.expose_internal_errors,
        )),
    }
}

pub(super) fn plain(response: GraphQLResponse) -> Response {
    if response.does_contain_error() {
        audit::failure(audit::Failure::Graphql);
    }
    set_status_on_current_span(&response);
    global_tracer()
        .in_span(
            "serialize_response",
            "Serialize the GraphQL response",
            SpanVisibility::Internal,
            || Successful::new(response.inner().into_response()),
        )
        .into_inner()
}

async fn run(
    state: &EngineState,
    runtime: &mcp::ResultCache,
    session: &Session,
    headers: &HeaderMap,
    request: &RawRequest,
    persisted: Option<persisted::Persisted>,
) -> Result<Answer, RequestError> {
    if !persisted.is_some_and(|p| p.id_only()) {
        graphql_frontend::set_request_metadata_attributes(request, session);
    }
    let metadata = &state.resolved_metadata;
    let schema = &state.graphql_state;
    let Ok(normalized) = graphql_frontend::parse_and_normalize_request(
        state.tier1.as_deref(),
        schema,
        session,
        request,
        persisted,
        &metadata.runtime_flags,
    )?
    else {
        return Ok(Answer::PersistedMiss);
    };
    let op = normalized.operation();
    let (store, _) = runtime.store();
    let probe = if let NormalizedRequest::Cached(owned) = &normalized
        && candidate(runtime, state, op)
    {
        let start = Instant::now();
        if let Some(fields) = selection(&op.selection_set) {
            let key = key(state, runtime, session, headers, request, op, fields);
            if let Ok(k) = key
                && let Some(hit) = store.probe(k)
            {
                audit::operation(audit::Operation::Query);
                return Ok(Answer::Cache(hit, start.elapsed()));
            }
            Some((owned, key, start.elapsed()))
        } else {
            None
        }
    } else {
        None
    };
    let ir = graphql_frontend::build_ir(schema, metadata, session, headers, op)?;
    let plan = graphql_frontend::build_request_plan(&ir, metadata, session, headers)?;
    audit::operation(match op.ty {
        OperationType::Query => audit::Operation::Query,
        OperationType::Mutation => audit::Operation::Mutation,
        OperationType::Subscription => audit::Operation::Subscription,
    });
    if let Some((owned, mut key, elapsed)) = probe
        && let RequestPlan::QueryPlan(queries) = &plan
    {
        let usage = graphql_ir::get_all_usage_counts_in_query(&ir);
        let trees = queries.values().map(|node| match node {
            NodeQueryPlan::NDCQueryExecution {
                query_execution, ..
            } => &query_execution.execution_tree,
            _ => unreachable!("model root"),
        });
        if usage.commands_used.is_empty()
            && let Some((policy, counters)) = runtime.query_policy(
                metadata,
                &session.role,
                usage.models_used.iter().map(|m| &m.model),
                trees,
            )
        {
            if key.is_ok() && policy.headers.iter().any(|n| !headers.contains_key(n)) {
                key = Err(Bypass::MissingHeader);
            }
            graphql_frontend::set_usage_attributes(op, &ir);
            let RequestPlan::QueryPlan(queries) = plan else {
                unreachable!()
            };
            let result = store
                .resolve(key, &policy, counters, || {
                    load(state, session, headers, owned.clone(), queries)
                })
                .await;
            return Ok(Answer::Cache(result, elapsed));
        }
    }
    let response = graphql_frontend::execute_plan(
        state.expose_internal_errors,
        &state.http_context,
        metadata,
        session,
        headers,
        None,
        op,
        &ir,
        plan,
    )
    .await;
    if op.ty != OperationType::Query {
        // A procedure itself has no policy. It can read covered models
        // through relationships on its return value.
        let usage = graphql_ir::get_all_usage_counts_in_query(&ir);
        if let Some((_, counters)) = runtime.query_policy(
            metadata,
            &session.role,
            usage.models_used.iter().map(|m| &m.model),
            [],
        ) {
            for counter in counters {
                counter.record_bypass();
            }
            let status = match op.ty {
                OperationType::Subscription => "bypass;reason=subscription",
                OperationType::Mutation => "bypass;reason=mutation",
                OperationType::Query => unreachable!(),
            };
            return Ok(Answer::Executed(response, Some(status)));
        }
    }
    Ok(Answer::Executed(response, None))
}

fn reply(result: Reply, elapsed: Duration) -> Response {
    let status = match result.status {
        Status::Hit => "hit",
        Status::Miss => "miss",
        Status::Bypass(Bypass::Error) => "bypass;reason=error",
        Status::Bypass(Bypass::Partial) => "bypass;reason=partial",
        Status::Bypass(Bypass::MissingHeader) => "bypass;reason=missing-header",
        Status::Bypass(Bypass::TooLarge) => "bypass;reason=too-large",
        Status::Bypass(Bypass::NoEpoch) => "bypass;reason=no-epoch",
        Status::Bypass(Bypass::NoCache) => "bypass;reason=no-cache",
        Status::Bypass(Bypass::Capacity) => "bypass;reason=capacity",
        Status::Bypass(Bypass::InvalidKey) => "bypass;reason=invalid-key",
        Status::Bypass(Bypass::Superseded) => "bypass;reason=superseded",
    };
    if matches!(
        result.status,
        Status::Bypass(Bypass::Partial | Bypass::Error)
    ) {
        audit::failure(audit::Failure::Graphql);
        tracing_util::get_active_span(|span| {
            span.set_status(tracing_util::Status::error("GraphQL execution failed"));
        });
    }
    let mut response = result.body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    decorate(&mut response, status, result.age, result.ttl, elapsed);
    response
}

fn decorate(
    response: &mut Response,
    status: &'static str,
    age: Duration,
    ttl: Duration,
    elapsed: Duration,
) {
    tracing_util::set_attribute_on_active_span(
        tracing_util::AttributeVisibility::Internal,
        "mokeql.cache",
        status,
    );
    let headers = response.headers_mut();
    headers.insert(mokeql_brand::CACHE_HEADER, HeaderValue::from_static(status));
    headers.insert(header::AGE, age.as_secs().into());
    headers.insert(
        header::CACHE_CONTROL,
        format!("private, max-age={}", ttl.as_secs())
            .parse()
            .unwrap(),
    );
    response
        .extensions_mut()
        .insert(crate::middleware::GraphqlCacheTiming { status, elapsed });
}

// A follower can outlive the leader. Move only owned NDC executions into
// the flight and reborrow selections from the same normalized operation.
fn load(
    state: &EngineState,
    session: &Session,
    headers: &HeaderMap,
    owned: tier1_cache::CachedOperation,
    queries: graphql_ir::QueryPlan<'_, '_, '_>,
) -> impl Future<Output = Loaded> + use<> {
    let roots: Vec<_> = queries
        .into_iter()
        .map(|(alias, node)| {
            let NodeQueryPlan::NDCQueryExecution {
                query_execution, ..
            } = node
            else {
                unreachable!("model root")
            };
            (alias, query_execution)
        })
        .collect();
    let metadata = state.resolved_metadata.clone();
    let http = state.http_context.clone();
    let expose = state.expose_internal_errors;
    let headers = headers.clone();
    let session = session.clone();
    async move {
        let fields = &owned.operation().selection_set.fields;
        let queries = roots
            .into_iter()
            .map(|(alias, query_execution)| {
                let selection_set = &fields[&alias].selection_set;
                (
                    alias,
                    NodeQueryPlan::NDCQueryExecution {
                        query_execution,
                        selection_set,
                    },
                )
            })
            .collect();
        let tracer = global_tracer();
        let response = tracer
            .in_span_async(
                "execute",
                "Execute query plan",
                SpanVisibility::User,
                || {
                    Box::pin(async {
                        let result = graphql_frontend::execute_query_plan(
                            &http,
                            &metadata.plugin_configs,
                            &session,
                            &headers,
                            queries,
                            None,
                        )
                        .await;
                        GraphQLResponse::from_result(result, expose)
                    })
                },
            )
            .await
            .inner();
        let bytes = tracer
            .in_span(
                "serialize_response",
                "Serialize the GraphQL response",
                SpanVisibility::Internal,
                || Successful::new(serde_json::to_vec(&response)),
            )
            .into_inner();
        match bytes {
            Ok(body) if response.errors.is_none() => {
                Loaded::Complete(Bytes::from(body.into_boxed_slice()))
            }
            Ok(body) => {
                let reason = if response.data.is_some() {
                    Bypass::Partial
                } else {
                    Bypass::Error
                };
                Loaded::Uncacheable(reason, Bytes::from(body))
            }
            Err(_) => Loaded::Uncacheable(
                Bypass::Error,
                Bytes::from_static(
                    br#"{"data":null,"errors":[{"message":"Serialization failed"}]}"#,
                ),
            ),
        }
    }
}
