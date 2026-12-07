//! The inputs the tier 1 benches share: the six queries of
//! `engine/benches/execute.rs` (and of `iai_execute.rs`), each as it is and
//! in a variant that takes its literals as GraphQL variables, on the same
//! metadata, as the role `admin`.

#![allow(dead_code)] // each bench target uses part of it

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use authn_core::{Identity, Role, Session};
use graphql_schema::GDS;
use json_value_merge::Merge;
use lang_graphql as gql;
use lang_graphql::http::RawRequest;

/// The connector link every query's metadata is merged with, as in
/// `execute.rs`.
pub const COMMON_METADATA: &str = "execute/common_metadata/postgres_connector_ndc_v01_schema.json";

/// One bench input: an engine test case and, for a variables variant, the
/// query with variables and their values.
pub struct Input {
    pub name: &'static str,
    pub case: &'static str,
    pub with_variables: Option<(&'static str, &'static str)>,
}

pub const INPUTS: &[Input] = &[
    Input {
        name: "simple_select",
        case: "execute/models/select_one/simple_select",
        with_variables: None,
    },
    Input {
        name: "simple_select_variables",
        case: "execute/models/select_one/simple_select",
        with_variables: Some((
            "query MyQuery($authorId: Int!) {\n  AuthorByID(author_id: $authorId) {\n    author_id\n    first_name\n    last_name\n  }\n}\n",
            r#"{"authorId": 1}"#,
        )),
    },
    Input {
        name: "select_many",
        case: "execute/models/select_many/simple_select",
        with_variables: None,
    },
    Input {
        name: "select_many_variables",
        case: "execute/models/select_many/simple_select",
        with_variables: Some((
            "query MyQuery($limit: Int) {\n  AuthorMany(limit: $limit) {\n    author_id\n    first_name\n    last_name\n  }\n}\n",
            r#"{"limit": 10}"#,
        )),
    },
    Input {
        name: "select_many_where",
        case: "execute/models/select_many/where/simple",
        with_variables: None,
    },
    Input {
        name: "select_many_where_variables",
        case: "execute/models/select_many/where/simple",
        with_variables: Some((
            r"query MyQuery($isNull: Boolean!, $pattern: String!, $id1: Int!, $name1: String!, $id2: Int!, $name2: String!) {
  AuthorManyNot: AuthorMany(
    where: { _not: { first_name: { _is_null: $isNull } } }
  ) {
    author_id
    first_name
  }
  AuthorManyOr: AuthorMany(
    where: { _or: [{ first_name: { _like: $pattern } }] }
  ) {
    author_id
    first_name
  }
  AuthorManyAnd: AuthorMany(
    where: { _and: [{ first_name: { _like: $pattern } }] }
  ) {
    author_id
    first_name
  }
  AuthorManyNestedBool: AuthorMany(
    where: {
      _or: [
        { _and: [{ author_id: { _eq: $id1 } }, { first_name: { _eq: $name1 } }] }
        { _and: [{ author_id: { _eq: $id2 } }, { first_name: { _eq: $name2 } }] }
      ]
    }
  ) {
    author_id
    first_name
  }
  AuthorManyScalarBool: AuthorMany(
    where: { author_id: { _or: [{ _eq: $id1 }, { _eq: $id2 }] } }
  ) {
    author_id
    first_name
  }
}
",
            r#"{"isNull": true, "pattern": "Pet%", "id1": 1, "name1": "Peter", "id2": 2, "name2": "John"}"#,
        )),
    },
    Input {
        name: "object_relationship",
        case: "execute/relationships/object",
        with_variables: None,
    },
    Input {
        name: "object_relationship_variables",
        case: "execute/relationships/object",
        with_variables: Some((
            "query MyQuery($limit: Int) {\n  Album(limit: $limit) {\n    Title\n    Artist {\n      Name\n    }\n  }\n}\n",
            r#"{"limit": 4}"#,
        )),
    },
    Input {
        name: "array_relationship",
        case: "execute/relationships/array",
        with_variables: None,
    },
    Input {
        name: "array_relationship_variables",
        case: "execute/relationships/array",
        with_variables: Some((
            "query MyQuery($authorId: Int!) {\n  AuthorByID(author_id: $authorId) {\n    author_id\n    Articles {\n      title\n    }\n  }\n}\n",
            r#"{"authorId": 2}"#,
        )),
    },
    Input {
        name: "relay_node_field",
        case: "execute/relay/relay",
        with_variables: None,
    },
    Input {
        name: "relay_node_field_variables",
        case: "execute/relay/relay",
        with_variables: Some((
            "query MyQuery($limit: Int) {\n  AuthorWithGlobalId: AuthorMany(limit: $limit) {\n    id\n    first_name\n  }\n}\n",
            r#"{"limit": 10}"#,
        )),
    },
];

/// The input named `name`.
pub fn input(name: &str) -> &'static Input {
    INPUTS
        .iter()
        .find(|input| input.name == name)
        .unwrap_or_else(|| panic!("no input named {name}"))
}

/// `crates/engine/tests`.
pub fn engine_tests() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../engine/tests")
}

pub fn read_json(path: &Path) -> serde_json::Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("could not parse {}: {error}", path.display()))
}

/// A test case's metadata merged with a connector link, resolved, and its
/// schema built; `None` when it does not resolve.
pub fn try_schema(
    case_dir: &Path,
    common: &Path,
) -> Option<(Arc<metadata_resolve::Metadata>, gql::schema::Schema<GDS>)> {
    let mut metadata = read_json(&case_dir.join("metadata.json"));
    metadata.merge(&read_json(common));
    let metadata =
        open_dds::traits::OpenDd::deserialize(metadata, jsonpath::JSONPath::new()).ok()?;
    let (metadata, _warnings) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .ok()?;
    let metadata = Arc::new(metadata);
    let schema = GDS {
        metadata: metadata.clone(),
    }
    .build_schema()
    .ok()?;
    Some((metadata, schema))
}

/// Everything one input's stages need, leaked so that nothing is dropped
/// inside a measured function.
pub struct Pipeline {
    pub metadata: Arc<metadata_resolve::Metadata>,
    pub schema: &'static gql::schema::Schema<GDS>,
    pub session: Session,
    pub request: RawRequest,
}

pub fn admin() -> Session {
    Identity::admin(Role::new("admin"))
        .get_role_authorization(None)
        .expect("admin is authorized")
        .build_session(BTreeMap::new())
}

/// The request of an input: the test case's `request.gql`, or its
/// variables variant.
pub fn request(input: &Input) -> RawRequest {
    match input.with_variables {
        None => RawRequest {
            operation_name: None,
            query: fs::read_to_string(engine_tests().join(input.case).join("request.gql"))
                .expect("request.gql"),
            variables: None,
        },
        Some((query, variables)) => RawRequest {
            operation_name: None,
            query: query.to_string(),
            variables: Some(serde_json::from_str(variables).expect("variables")),
        },
    }
}

pub fn pipeline(name: &str) -> &'static Pipeline {
    let input = input(name);
    let tests = engine_tests();
    let (metadata, schema) = try_schema(&tests.join(input.case), &tests.join(COMMON_METADATA))
        .unwrap_or_else(|| panic!("the metadata of {} resolves", input.case));
    Box::leak(Box::new(Pipeline {
        metadata,
        schema: Box::leak(Box::new(schema)),
        session: admin(),
        request: request(input),
    }))
}

pub fn parse(text: &str) -> gql::ast::executable::ExecutableDocument {
    gql::parser::Parser::new(text)
        .parse_executable_document()
        .expect("the query parses")
}

impl Pipeline {
    /// The normalize stage as a cache miss runs it.
    pub fn normalize(
        &self,
        document: gql::ast::executable::ExecutableDocument,
    ) -> gql::normalized_ast::Operation<'static, GDS> {
        graphql_frontend::normalize_request(
            self.schema,
            &self.session,
            document,
            &self.request,
            &self.metadata.runtime_flags,
        )
        .expect("the query normalizes")
    }

    pub fn key(&self) -> tier1_cache::NormalizedKey {
        tier1_cache::NormalizedKey::new(
            self.session.role.0.as_str(),
            self.request
                .operation_name
                .as_ref()
                .map(gql::ast::common::Name::as_str),
            &self.request.query,
            self.request.variables.as_ref(),
        )
        .expect("a key")
    }
}
