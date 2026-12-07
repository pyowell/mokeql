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

use std::sync::Arc;

use graphql_schema::GDS;
use hasura_authn_core::Session;
use lang_graphql as gql;
use lang_graphql::normalized_ast::Operation;
use tier1_cache::{CachedOperation, NormalizedKey, Tier1Caches};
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
