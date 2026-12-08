//! Parse and normalize through the tier 1 normalized-query cache
//! ([ADR 0015](docs/adr/0015-tier-1-caches.md), `crates/tier1-cache`).
//!
//! ```text
//! text ─► [normalized-query cache] ─hit──────────────────► operation
//!               │ miss
//!               └─► parse ─► normalize ─► insert ─► operation
//! ```
//!
//! The cache is looked up on the raw text, the role, the operation name and
//! the variable values, so a hit skips parsing and normalizing both. A miss
//! runs upstream's own stages (`steps::parse_query`'s parser and
//! `steps::normalize_request`) and inserts what normalization returns;
//! errors are never inserted.
//!
//! The ADR's parse cache is not built: it failed its keep rule (As built:
//! `docs/adr/0015/as-built/85-parse-and-normalized-query-caches.md`).
//!
//! Both stage spans are kept, so the latency budget's stages stay the same
//! with the cache on: `parse` holds the lookup and, on a miss, the parse;
//! `normalize` holds, on a miss, normalization. On a hit both are close to
//! zero. A miss's insert comes after the `normalize` span.
//!
//! A persisted query ([ADR 0019](docs/adr/0019-persisted-queries-by-hash.md),
//! [`parse_and_normalize_request`]) is looked up by its id, straight in the
//! normalized-query cache, under the id-form key:
//!
//! ```text
//! id ──► [normalized, id key] ─hit──────────────────────────────► operation
//!               │ miss ─► [store: digest → text] ─found─► parse ─► normalize ─► insert
//!               │                               └ not found ─► PersistedQueryNotFound
//! id + text ──► (the same, with the text in hand) ─► after normalize: store the text
//! ```

use std::sync::Arc;

use graphql_schema::GDS;
use hasura_authn_core::Session;
use lang_graphql as gql;
use lang_graphql::normalized_ast::Operation;
use tier1_cache::persisted::Persisted;
use tier1_cache::{CachedOperation, MAX_TEXT_BYTES, NormalizedKey, Tier1Caches};
use tracing_util::{AttributeVisibility, SpanVisibility, set_attribute_on_active_span};

use crate::steps;
use crate::types::{GraphQlParseError, GraphQlValidationError};

/// A normalized operation, owned (no cache) or shared with the
/// normalized-query cache.
pub enum NormalizedRequest<'s> {
    Uncached(Operation<'s, GDS>),
    Cached(CachedOperation),
}

impl<'s> NormalizedRequest<'s> {
    pub fn operation(&self) -> &Operation<'s, GDS> {
        match self {
            Self::Uncached(operation) => operation,
            Self::Cached(operation) => operation,
        }
    }
}

/// What the `parse` span found.
enum Lookup {
    Hit(CachedOperation),
    Miss {
        key: Option<NormalizedKey>,
        document: gql::ast::executable::ExecutableDocument,
    },
}

/// Parses and normalizes `raw_request`: through `caches` when given, else
/// exactly as upstream does (`steps::parse_query`, `steps::normalize_request`).
///
/// With caches, a miss normalizes against `caches.schema()`, the schema the
/// cache was built for, which must be the schema of the metadata the request
/// runs on (the engine builds both in `build_state`).
pub fn parse_and_normalize<'s>(
    caches: Option<&Tier1Caches>,
    schema: &'s gql::schema::Schema<GDS>,
    session: &Session,
    raw_request: &gql::http::RawRequest,
    runtime_flags: &metadata_resolve::flags::RuntimeFlags,
) -> Result<NormalizedRequest<'s>, crate::RequestError> {
    let Some(caches) = caches else {
        let query = steps::parse_query(&raw_request.query)?;
        let operation =
            steps::normalize_request(schema, session, query, raw_request, runtime_flags)?;
        return Ok(NormalizedRequest::Uncached(operation));
    };
    debug_assert!(
        std::ptr::eq(schema, caches.schema()),
        "the tier 1 caches belong to another schema"
    );

    let tracer = tracing_util::global_tracer();
    let lookup = tracer
        .in_span(
            "parse",
            "Parse the raw request into a GraphQL query",
            SpanVisibility::Internal,
            || {
                let key = NormalizedKey::new(
                    session.role.0.as_str(),
                    raw_request
                        .operation_name
                        .as_ref()
                        .map(gql::ast::common::Name::as_str),
                    &raw_request.query,
                    raw_request.variables.as_ref(),
                );
                if let Some(operation) = key.as_ref().and_then(|key| caches.get_operation(key)) {
                    return Ok(Lookup::Hit(operation));
                }
                // as `steps::parse_query` does, inside this span
                let document = gql::parser::Parser::new(&raw_request.query)
                    .parse_executable_document()
                    .map_err(GraphQlParseError)?;
                Ok(Lookup::Miss { key, document })
            },
        )
        .map_err(|e: GraphQlParseError| e.0)?;

    let operation = match lookup {
        Lookup::Hit(operation) => tracer
            .in_span(
                "normalize",
                "Normalize the parsed GraphQL query",
                SpanVisibility::Internal,
                || {
                    // as a miss does (`steps::normalize_request`)
                    if let Some(name) = &raw_request.operation_name {
                        set_attribute_on_active_span(
                            AttributeVisibility::Default,
                            "operation_name",
                            name.to_string(),
                        );
                    }
                    Ok::<_, GraphQlValidationError>(operation)
                },
            )
            .map_err(|e| e.0)?,
        Lookup::Miss { key, document } => {
            let operation = Arc::new(steps::normalize_request(
                caches.schema(),
                session,
                document,
                raw_request,
                runtime_flags,
            )?);
            if let Some(key) = key {
                caches.insert_operation(key, Arc::clone(&operation));
            }
            operation
        }
    };
    Ok(NormalizedRequest::Cached(operation))
}

/// A request sent by id alone whose id is held nowhere: neither its
/// normalized entry nor the store has it. The protocol's answer is
/// `PersistedQueryNotFound`, and the client sends the text with the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistedQueryNotFound;

/// What the `parse` span found for a request sent by id.
enum IdLookup {
    Hit {
        operation: CachedOperation,
        text: Arc<str>,
    },
    Miss {
        key: Option<NormalizedKey>,
        text: Arc<str>,
        document: gql::ast::executable::ExecutableDocument,
    },
    NotFound,
}

/// [`parse_and_normalize`], for a request sent as text (`persisted` is
/// `None`) or by id (ADR 0019). `raw_request` holds the operation name and
/// the variables; its `query` is the text sent, empty for an id alone.
///
/// By id, the request goes straight to the normalized-query cache under the
/// id-form key. On a miss, the text is the one sent with the id, or the
/// store's; with neither, the answer is [`PersistedQueryNotFound`]. Once the
/// request has normalized, its id-form entry is inserted and a text sent
/// with the id is stored. Errors insert and store nothing.
///
/// A request sent by id alone sets the span attributes that
/// `set_request_metadata_attributes` sets for the others, once its text is
/// known, on the active span (the caller's, after `parse` and `normalize`).
pub fn parse_and_normalize_request<'s>(
    caches: Option<&Tier1Caches>,
    schema: &'s gql::schema::Schema<GDS>,
    session: &Session,
    raw_request: &gql::http::RawRequest,
    persisted: Option<Persisted>,
    runtime_flags: &metadata_resolve::flags::RuntimeFlags,
) -> Result<Result<NormalizedRequest<'s>, PersistedQueryNotFound>, crate::RequestError> {
    let Some(persisted) = persisted else {
        return parse_and_normalize(caches, schema, session, raw_request, runtime_flags).map(Ok);
    };
    let Some(caches) = caches else {
        // The `off` build has no store: an id alone is never found, and an
        // id with its text runs as that text.
        if persisted.id_only() {
            set_id_request_attributes(raw_request, session, None);
            return Ok(Err(PersistedQueryNotFound));
        }
        return parse_and_normalize(None, schema, session, raw_request, runtime_flags).map(Ok);
    };
    if persisted.registers && raw_request.query.len() > MAX_TEXT_BYTES {
        // Too long to cache or store: runs as text, as such a text does.
        return parse_and_normalize(Some(caches), schema, session, raw_request, runtime_flags)
            .map(Ok);
    }
    debug_assert!(
        std::ptr::eq(schema, caches.schema()),
        "the tier 1 caches belong to another schema"
    );
    let digest = persisted.digest;

    let tracer = tracing_util::global_tracer();
    let lookup = tracer
        .in_span(
            "parse",
            "Parse the raw request into a GraphQL query",
            SpanVisibility::Internal,
            || {
                let key = NormalizedKey::for_id(
                    session.role.0.as_str(),
                    raw_request
                        .operation_name
                        .as_ref()
                        .map(gql::ast::common::Name::as_str),
                    &digest,
                    raw_request.variables.as_ref(),
                );
                if let Some((operation, text)) =
                    key.as_ref().and_then(|key| caches.get_id_operation(key))
                {
                    return Ok(IdLookup::Hit { operation, text });
                }
                let text: Arc<str> = if persisted.registers {
                    Arc::from(raw_request.query.as_str())
                } else {
                    match caches.persisted_text(&digest) {
                        Some(text) => text,
                        None => return Ok(IdLookup::NotFound),
                    }
                };
                // as `steps::parse_query` does, inside this span
                let document = gql::parser::Parser::new(&text)
                    .parse_executable_document()
                    .map_err(GraphQlParseError)?;
                Ok(IdLookup::Miss {
                    key,
                    text,
                    document,
                })
            },
        )
        .map_err(|e: GraphQlParseError| e.0)?;

    let (operation, text) = match lookup {
        IdLookup::NotFound => {
            // The same role and operation name as a found id, without text.
            set_id_request_attributes(raw_request, session, None);
            return Ok(Err(PersistedQueryNotFound));
        }
        IdLookup::Hit { operation, text } => {
            let operation = tracer
                .in_span(
                    "normalize",
                    "Normalize the parsed GraphQL query",
                    SpanVisibility::Internal,
                    || {
                        // as a miss does (`steps::normalize_request`)
                        if let Some(name) = &raw_request.operation_name {
                            set_attribute_on_active_span(
                                AttributeVisibility::Default,
                                "operation_name",
                                name.to_string(),
                            );
                        }
                        Ok::<_, GraphQlValidationError>(operation)
                    },
                )
                .map_err(|e| e.0)?;
            if persisted.registers && !caches.is_registered(&digest) {
                // The store let the text go while its entries stayed.
                caches.register(digest, Arc::clone(&text));
            }
            (operation, text)
        }
        IdLookup::Miss {
            key,
            text,
            document,
        } => {
            let operation = Arc::new(steps::normalize_request(
                caches.schema(),
                session,
                document,
                raw_request,
                runtime_flags,
            )?);
            if let Some(key) = key {
                caches.insert_id_operation(key, Arc::clone(&operation), Arc::clone(&text));
            }
            if persisted.registers {
                caches.register(digest, Arc::clone(&text));
            }
            (operation, text)
        }
    };
    if persisted.id_only() {
        set_id_request_attributes(raw_request, session, Some(text));
    }
    Ok(Ok(NormalizedRequest::Cached(operation)))
}

/// `set_request_metadata_attributes`'s attributes for a request sent by id
/// alone, with the text it found: a trace of it looks like a trace of the
/// text request. The text is shared, not copied.
fn set_id_request_attributes(
    raw_request: &gql::http::RawRequest,
    session: &Session,
    text: Option<Arc<str>>,
) {
    set_attribute_on_active_span(
        AttributeVisibility::Default,
        "session.role",
        session.role.to_string(),
    );
    if let Some(name) = &raw_request.operation_name {
        set_attribute_on_active_span(
            AttributeVisibility::Default,
            "operation_name",
            name.to_string(),
        );
    }
    if let Some(text) = text {
        set_attribute_on_active_span(
            AttributeVisibility::Default,
            "request.graphql_query",
            tracing_util::AttributeValue::from(text),
        );
    }
}

/// What `/graphql` answers a request with, as the `handle_request` span
/// sees it: a GraphQL response, whose errors mark the span as before, or
/// the protocol's "not found", a normal step that marks nothing.
#[allow(
    clippy::large_enum_variant,
    reason = "made once per request and matched at once; a box would cost an allocation"
)]
pub enum Answer {
    Response(crate::GraphQLResponse),
    PersistedQueryNotFound,
}

impl From<Result<crate::GraphQLResponse, PersistedQueryNotFound>> for Answer {
    fn from(result: Result<crate::GraphQLResponse, PersistedQueryNotFound>) -> Self {
        match result {
            Ok(response) => Self::Response(response),
            Err(PersistedQueryNotFound) => Self::PersistedQueryNotFound,
        }
    }
}

impl tracing_util::Traceable for Answer {
    type ErrorType<'a> = crate::GraphQLErrors<'a>;

    fn get_error(&self) -> Option<crate::GraphQLErrors<'_>> {
        match self {
            Self::Response(response) => tracing_util::Traceable::get_error(response),
            Self::PersistedQueryNotFound => None,
        }
    }
}
