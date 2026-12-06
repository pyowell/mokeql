//! Instruction counts of the GraphQL pipeline, for the pull-request gate.
//!
//! The same queries and stages as the criterion bench `execute.rs`, counted
//! by callgrind through iai-callgrind instead of timed: parse, normalize,
//! generate IR and generate the query plan. Executing the plan is left out,
//! because it calls a connector over HTTP.
//!
//! Each benchmark runs once, in a process of its own under valgrind. Its
//! setup (resolving the metadata, building the schema, running the stages
//! before the one measured) is not counted; only the stage itself is. What a
//! setup builds is leaked, so that nothing is dropped inside the measured
//! function either.
//!
//! `cargo xtask bench-gate` runs every `iai_*` bench target of the workspace
//! on a pull request's head and on its merge base, and fails on an
//! instruction-count regression over 3%. Needs Linux, valgrind and
//! `iai-callgrind-runner` (`.github/boat/setup --bench`).

use std::collections::BTreeMap;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;

use graphql_ir::{IR, RequestPlan};
use graphql_schema::{GDS, GDSRoleNamespaceGetter};
use hasura_authn_core::{Identity, Session};
use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use json_value_merge::Merge;
use lang_graphql as gql;
use lang_graphql::validation::NonNullGraphqlVariablesValidation;
use open_dds::permissions::Role;

// The engine binary's allocator.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The metadata every query runs against, as in `execute.rs`.
const COMMON_METADATA: &str = "execute/common_metadata/postgres_connector_ndc_v01_schema.json";

/// Everything the stages share for one query: resolved metadata, schema,
/// session, request headers and the query text.
struct Pipeline {
    metadata: Arc<metadata_resolve::Metadata>,
    schema: gql::schema::Schema<GDS>,
    session: Session,
    headers: reqwest::header::HeaderMap,
    query: String,
    validate_non_null_variables: NonNullGraphqlVariablesValidation,
}

fn read_json(path: &PathBuf) -> serde_json::Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("could not parse {}: {error}", path.display()))
}

/// Setup: resolves the metadata of a test case of `crates/engine/tests`
/// (its own `metadata.json` merged with [`COMMON_METADATA`]) and builds the
/// schema, as `execute.rs` does.
fn pipeline(case: &str) -> &'static Pipeline {
    let tests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let case_dir = tests.join(case);

    let mut metadata = read_json(&case_dir.join("metadata.json"));
    metadata.merge(&read_json(&tests.join(COMMON_METADATA)));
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

    let metadata = Arc::new(metadata);
    let schema = GDS {
        metadata: metadata.clone(),
    }
    .build_schema()
    .expect("schema should build");

    let session = Identity::admin(Role::new("admin"))
        .get_role_authorization(None)
        .expect("admin should be authorized")
        .build_session(BTreeMap::new());

    let query = fs::read_to_string(case_dir.join("request.gql")).expect("request.gql");

    Box::leak(Box::new(Pipeline {
        metadata,
        schema,
        session,
        headers: reqwest::header::HeaderMap::new(),
        query,
        validate_non_null_variables,
    }))
}

fn parse(pipeline: &Pipeline) -> gql::ast::executable::ExecutableDocument {
    gql::parser::Parser::new(&pipeline.query)
        .parse_executable_document()
        .expect("query should parse")
}

fn normalize(
    pipeline: &'static Pipeline,
    request: &gql::http::Request,
) -> gql::normalized_ast::Operation<'static, GDS> {
    gql::validation::normalize_request(
        &GDSRoleNamespaceGetter {
            scope: pipeline.session.role.clone(),
        },
        &pipeline.schema,
        request,
        pipeline.validate_non_null_variables,
    )
    .expect("query should normalize")
}

fn ir(
    pipeline: &'static Pipeline,
    operation: &'static gql::normalized_ast::Operation<'static, GDS>,
) -> IR<'static, 'static> {
    graphql_frontend::generate_ir(
        &pipeline.schema,
        &pipeline.metadata,
        &pipeline.session,
        &pipeline.headers,
        operation,
    )
    .expect("IR should generate")
}

/// Setup of the normalize stage: the query, parsed.
fn parsed(case: &str) -> (&'static Pipeline, &'static gql::http::Request) {
    let pipeline = pipeline(case);
    let request = gql::http::Request {
        operation_name: None,
        query: parse(pipeline),
        variables: BTreeMap::default(),
    };
    (pipeline, Box::leak(Box::new(request)))
}

/// Setup of the IR stage: the query, normalized.
fn normalized(
    case: &str,
) -> (
    &'static Pipeline,
    &'static gql::normalized_ast::Operation<'static, GDS>,
) {
    let (pipeline, request) = parsed(case);
    (pipeline, Box::leak(Box::new(normalize(pipeline, request))))
}

/// Setup of the plan stage: the query's IR.
fn generated_ir(case: &str) -> (&'static Pipeline, &'static IR<'static, 'static>) {
    let (pipeline, operation) = normalized(case);
    (pipeline, Box::leak(Box::new(ir(pipeline, operation))))
}

#[library_benchmark]
#[bench::simple_select(args = ("execute/models/select_one/simple_select"), setup = pipeline)]
#[bench::select_many(args = ("execute/models/select_many/simple_select"), setup = pipeline)]
#[bench::select_many_where(args = ("execute/models/select_many/where/simple"), setup = pipeline)]
#[bench::object_relationship(args = ("execute/relationships/object"), setup = pipeline)]
#[bench::array_relationship(args = ("execute/relationships/array"), setup = pipeline)]
#[bench::relay_node_field(args = ("execute/relay/relay"), setup = pipeline)]
fn parse_query(pipeline: &'static Pipeline) -> gql::ast::executable::ExecutableDocument {
    black_box(parse(pipeline))
}

#[library_benchmark]
#[bench::simple_select(args = ("execute/models/select_one/simple_select"), setup = parsed)]
#[bench::select_many(args = ("execute/models/select_many/simple_select"), setup = parsed)]
#[bench::select_many_where(args = ("execute/models/select_many/where/simple"), setup = parsed)]
#[bench::object_relationship(args = ("execute/relationships/object"), setup = parsed)]
#[bench::array_relationship(args = ("execute/relationships/array"), setup = parsed)]
#[bench::relay_node_field(args = ("execute/relay/relay"), setup = parsed)]
fn normalize_request(
    input: (&'static Pipeline, &'static gql::http::Request),
) -> gql::normalized_ast::Operation<'static, GDS> {
    black_box(normalize(input.0, input.1))
}

#[library_benchmark]
#[bench::simple_select(args = ("execute/models/select_one/simple_select"), setup = normalized)]
#[bench::select_many(args = ("execute/models/select_many/simple_select"), setup = normalized)]
#[bench::select_many_where(args = ("execute/models/select_many/where/simple"), setup = normalized)]
#[bench::object_relationship(args = ("execute/relationships/object"), setup = normalized)]
#[bench::array_relationship(args = ("execute/relationships/array"), setup = normalized)]
#[bench::relay_node_field(args = ("execute/relay/relay"), setup = normalized)]
fn generate_ir(
    input: (
        &'static Pipeline,
        &'static gql::normalized_ast::Operation<'static, GDS>,
    ),
) -> IR<'static, 'static> {
    black_box(ir(input.0, input.1))
}

#[library_benchmark]
#[bench::simple_select(args = ("execute/models/select_one/simple_select"), setup = generated_ir)]
#[bench::select_many(args = ("execute/models/select_many/simple_select"), setup = generated_ir)]
#[bench::select_many_where(args = ("execute/models/select_many/where/simple"), setup = generated_ir)]
#[bench::object_relationship(args = ("execute/relationships/object"), setup = generated_ir)]
#[bench::array_relationship(args = ("execute/relationships/array"), setup = generated_ir)]
#[bench::relay_node_field(args = ("execute/relay/relay"), setup = generated_ir)]
fn generate_query_plan(
    input: (&'static Pipeline, &'static IR<'static, 'static>),
) -> RequestPlan<'static, 'static, 'static> {
    let (pipeline, ir) = input;
    black_box(
        graphql_ir::generate_request_plan(
            ir,
            &pipeline.metadata,
            &pipeline.session,
            &pipeline.headers,
        )
        .expect("query plan should generate"),
    )
}

library_benchmark_group!(
    name = graphql_pipeline;
    benchmarks = parse_query, normalize_request, generate_ir, generate_query_plan
);

main!(library_benchmark_groups = graphql_pipeline);
