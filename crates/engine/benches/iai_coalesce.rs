//! Instruction counts of request coalescing, for the pull-request gate
//! (`docs/adr/0018-request-coalescing-at-the-connector-client.md`, "Instruction counts").
//!
//! For the NDC request of each of the five queries of the benchmark workload
//! (`crates/latency-harness/workloads/chinook.json`), three benchmarks:
//!
//! - `build_ndc_request`: building the NDC request from the query's execution plan, which the
//!   miss path is judged against;
//! - `miss`: what coalescing adds to a request that joins nothing: building the key from the
//!   serialized request, a lookup that finds nothing, the insert, running the (already
//!   finished) call and removing the entry when it ends;
//! - `join`: building the key, then a lookup that finds a flight in flight.
//!
//! The ADR's bound: `miss` costs at most a quarter of `build_ndc_request` for the same query.
//! `tracks_by_album` sends its album id as a literal rather than a variable; the NDC request is
//! the same, since variables are resolved before it is built.
//!
//! Each benchmark runs once, in a process of its own under valgrind; its setup is not counted.
//! What a setup builds is leaked, so that nothing is dropped inside the measured function
//! either. Needs Linux, valgrind and `iai-callgrind-runner` (`.github/boat/setup --bench`).

use std::collections::BTreeMap;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use coalesce::Role;
use coalesce::ndc::{NdcFlightOutput, NdcFlights, NdcKey};
use futures_util::FutureExt;
use graphql_ir::{NodeQueryPlan, RequestPlan};
use graphql_schema::{GDS, GDSRoleNamespaceGetter};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use json_value_merge::Merge;
use lang_graphql as gql;
use lang_graphql::validation::NonNullGraphqlVariablesValidation;
use open_dds::permissions::Role as OpenDdRole;
use plan_types::QueryExecutionPlan;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The benchmark workload's metadata (chinook.json's `stack.engine.metadata`).
const METADATA: [&str; 2] = [
    "execute/models/select_many/permission_filter/relationships/object/metadata.json",
    "execute/common_metadata/postgres_connector_ndc_v01_schema.json",
];

const ALBUM_BY_ID: &str = "query AlbumById { AlbumByID(AlbumId: 1) { AlbumId Title } }";
const TRACKS_50: &str = "query Tracks50 { Track(limit: 50, order_by: {TrackId_opendd: Asc}) { TrackId_opendd Name AlbumId GenreId } }";
const ALBUMS_ARTIST_50: &str = "query AlbumsArtist50 { Album(limit: 50, order_by: {AlbumId: Asc}) { AlbumId Title Artist { ArtistId Name } } }";
const ARTISTS_ALBUMS_TRACKS: &str = "query ArtistsAlbumsTracks { Artist(limit: 10, order_by: {ArtistId: Asc}) { ArtistId Name Albums { AlbumId Title Tracks { TrackId_opendd Name } } } }";
const TRACKS_BY_ALBUM: &str = "query TracksByAlbum { Track(where: {AlbumId: {_eq_opendd: 3}}) { TrackId_opendd Name Genre { Name } } }";

/// The URL `query_post` sends to (the connector's, with `/query` appended).
const URL: &str = "http://localhost:8080/query";

fn read_json(path: &PathBuf) -> serde_json::Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("could not parse {}: {error}", path.display()))
}

/// Setup: the execution plan of `query`'s one root field, as the admin role, on the workload's
/// metadata.
fn execution_plan(query: &str) -> QueryExecutionPlan {
    let tests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut metadata = read_json(&tests.join(METADATA[0]));
    metadata.merge(&read_json(&tests.join(METADATA[1])));
    let metadata = open_dds::traits::OpenDd::deserialize(metadata, jsonpath::JSONPath::new())
        .expect("metadata should deserialize");
    let (metadata, _warnings) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("metadata should resolve");
    let validate_non_null_variables = if metadata
        .runtime_flags
        .contains(metadata_resolve::flags::ResolvedRuntimeFlag::ValidateNonNullGraphqlVariables)
    {
        NonNullGraphqlVariablesValidation::Validate
    } else {
        NonNullGraphqlVariablesValidation::DoNotValidate
    };
    let metadata: &'static Arc<metadata_resolve::Metadata> =
        Box::leak(Box::new(Arc::new(metadata)));
    let schema: &'static gql::schema::Schema<GDS> = Box::leak(Box::new(
        GDS {
            metadata: metadata.clone(),
        }
        .build_schema()
        .expect("schema should build"),
    ));
    // The admin session as the engine builds it (the role, and the role session variable,
    // which permissions read), from its JSON form: the auth crate's type is inferred from
    // `generate_ir` below rather than named here.
    let session = &*Box::leak(Box::new(
        serde_json::from_value(serde_json::json!({
            "role": "admin",
            "variables": { (mokeql_brand::ROLE_SESSION_VARIABLE): { "Parsed": "admin" } },
        }))
        .expect("the admin session should deserialize"),
    ));
    let headers: &'static HeaderMap = Box::leak(Box::new(HeaderMap::new()));
    let request: &'static gql::http::Request = Box::leak(Box::new(gql::http::Request {
        operation_name: None,
        query: gql::parser::Parser::new(query)
            .parse_executable_document()
            .expect("query should parse"),
        variables: BTreeMap::default(),
    }));
    let operation = Box::leak(Box::new(
        gql::validation::normalize_request(
            &GDSRoleNamespaceGetter {
                scope: OpenDdRole::new("admin"),
            },
            schema,
            request,
            validate_non_null_variables,
        )
        .expect("query should normalize"),
    ));
    let ir = Box::leak(Box::new(
        graphql_frontend::generate_ir(schema, metadata, session, headers, operation)
            .expect("IR should generate"),
    ));
    let plan = graphql_ir::generate_request_plan(ir, metadata, session, headers)
        .expect("query plan should generate");
    let RequestPlan::QueryPlan(plan) = plan else {
        panic!("a query should plan as a query");
    };
    let (_, node) = plan.into_iter().next().expect("one root field");
    let NodeQueryPlan::NDCQueryExecution {
        query_execution, ..
    } = node
    else {
        panic!("the root field should be an NDC query");
    };
    query_execution.execution_tree.query_execution_plan
}

/// The NDC request of `query`, serialized as `query_post` sends it, and the headers sent with
/// it (`append_request_context_headers` and the NDC version), as one waiting request sees them.
struct Wire {
    flights: Arc<NdcFlights>,
    headers: HeaderMap,
    trace_headers: HeaderMap,
    body: Bytes,
}

fn wire(query: &str) -> Wire {
    let request = execute::make_ndc_query_request(execution_plan(query))
        .expect("the NDC request should build");
    let body = match request {
        execute::ndc::NdcQueryRequest::V01(request) => serde_json::to_vec(&request),
        execute::ndc::NdcQueryRequest::V02(request) => serde_json::to_vec(&request),
    }
    .expect("the NDC request should serialize");
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-mokeql-connector-name"),
        HeaderValue::from_static("default:db"),
    );
    headers.insert(
        HeaderName::from_static("content-type"),
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        // The constant is mixed case; on the wire, as here, header names are lower case.
        HeaderName::from_bytes(ndc_models::VERSION_HEADER_NAME.as_bytes())
            .expect("the NDC version header name should be valid"),
        HeaderValue::from_static("0.1.0"),
    );
    Wire {
        flights: Arc::new(NdcFlights::default()),
        headers,
        trace_headers: HeaderMap::new(),
        body: body.into(),
    }
}

fn key(wire: &Wire) -> NdcKey {
    NdcKey::new(
        wire.flights.epoch(),
        URL,
        &wire.headers,
        &wire.trace_headers,
        wire.body.clone(),
    )
}

/// Setup of `join`: `query`'s wire request, with a flight for it in flight.
fn in_flight(query: &str) -> &'static Wire {
    let wire: &'static Wire = Box::leak(Box::new(wire(query)));
    let (flight, role) = wire
        .flights
        .flight(key(wire), futures_util::future::pending);
    assert_eq!(role, Role::Led);
    std::mem::forget(flight);
    wire
}

/// Setup of `miss`: `query`'s wire request, with its flights' map as a running engine has it:
/// one earlier flight has come and gone, so the map has room and the insert does not grow it.
fn leaked_wire(query: &str) -> &'static Wire {
    let wire: &'static Wire = Box::leak(Box::new(wire(query)));
    let earlier = NdcKey::new(
        wire.flights.epoch(),
        URL,
        &wire.headers,
        &wire.trace_headers,
        Bytes::from_static(b"{}"),
    );
    let (flight, _) = wire.flights.flight(earlier, || async {
        NdcFlightOutput {
            body: Ok(Bytes::new()),
            leader_trace_id: 0,
        }
    });
    assert!(flight.now_or_never().is_some());
    assert_eq!(wire.flights.in_flight(), 0);
    wire
}

#[library_benchmark]
#[bench::album_by_id(args = (ALBUM_BY_ID), setup = execution_plan)]
#[bench::tracks_50(args = (TRACKS_50), setup = execution_plan)]
#[bench::albums_artist_50(args = (ALBUMS_ARTIST_50), setup = execution_plan)]
#[bench::artists_albums_tracks(args = (ARTISTS_ALBUMS_TRACKS), setup = execution_plan)]
#[bench::tracks_by_album(args = (TRACKS_BY_ALBUM), setup = execution_plan)]
fn build_ndc_request(plan: QueryExecutionPlan) -> execute::ndc::NdcQueryRequest {
    black_box(execute::make_ndc_query_request(plan).expect("the NDC request should build"))
}

#[library_benchmark]
#[bench::album_by_id(args = (ALBUM_BY_ID), setup = leaked_wire)]
#[bench::tracks_50(args = (TRACKS_50), setup = leaked_wire)]
#[bench::albums_artist_50(args = (ALBUMS_ARTIST_50), setup = leaked_wire)]
#[bench::artists_albums_tracks(args = (ARTISTS_ALBUMS_TRACKS), setup = leaked_wire)]
#[bench::tracks_by_album(args = (TRACKS_BY_ALBUM), setup = leaked_wire)]
fn miss(wire: &'static Wire) -> Option<NdcFlightOutput> {
    let (flight, role) = wire.flights.flight(black_box(key(wire)), || async {
        NdcFlightOutput {
            body: Ok(Bytes::new()),
            leader_trace_id: 0,
        }
    });
    assert_eq!(role, Role::Led);
    black_box(flight.now_or_never())
}

#[library_benchmark]
#[bench::album_by_id(args = (ALBUM_BY_ID), setup = in_flight)]
#[bench::tracks_50(args = (TRACKS_50), setup = in_flight)]
#[bench::albums_artist_50(args = (ALBUMS_ARTIST_50), setup = in_flight)]
#[bench::artists_albums_tracks(args = (ARTISTS_ALBUMS_TRACKS), setup = in_flight)]
#[bench::tracks_by_album(args = (TRACKS_BY_ALBUM), setup = in_flight)]
fn join(wire: &'static Wire) -> Role {
    let (flight, role) = wire
        .flights
        .flight(black_box(key(wire)), futures_util::future::pending);
    // Leaked rather than dropped: dropping a waiter is not part of the lookup.
    std::mem::forget(flight);
    black_box(role)
}

library_benchmark_group!(
    name = coalescing;
    benchmarks = build_ndc_request, miss, join
);

main!(library_benchmark_groups = coalescing);
