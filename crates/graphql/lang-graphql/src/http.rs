// MokeQL modified this upstream file: response data holds raw JSON per root field and is written into a buffer sized from it, not through axum::Json (ADR 0014 step 1)
use std::collections::BTreeMap;

use indexmap::IndexMap;
use nonempty::{NonEmpty, nonempty};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::ast::common as ast;
use crate::ast::executable;

/// The request as we receive it from the client, before we
/// parse the query string
#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all(serialize = "camelCase", deserialize = "camelCase"))]
pub struct RawRequest {
    pub operation_name: Option<ast::Name>,
    pub query: String,
    pub variables: Option<BTreeMap<ast::Name, serde_json::Value>>,
}

pub struct Request {
    pub operation_name: Option<ast::Name>,
    pub query: executable::ExecutableDocument,
    pub variables: BTreeMap<ast::Name, serde_json::Value>,
}

pub type VariableValues = BTreeMap<ast::Name, serde_json::Value>;

/// A list of path segments starting at the root of the response and
/// ending with the field associated with the error.
/// <https://spec.graphql.org/October2021/#sel-HAPHRPHABABC3vT>
pub type Path = Vec<PathSegment>;

/// A path segment is either a field name or an index into a list.
/// <https://spec.graphql.org/October2021/#sel-HAPHRPJABABEyoB>
#[derive(Serialize, Debug, PartialEq)]
#[serde(untagged)]
pub enum PathSegment {
    /// Path segment that represent a field.
    Field(ast::Name),
    /// Path segment that represent list indices as 0-indexed integer.
    Index(usize),
}

impl PathSegment {
    /// Returns the path segment for a field name.
    pub fn field(name: ast::Name) -> Self {
        Self::Field(name)
    }

    /// Returns the path segment for an index into a list.
    pub fn index(index: usize) -> Self {
        Self::Index(index)
    }
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Extensions {
    /// Details of any error
    pub details: serde_json::Value,
}

/// A GraphQL error as defined by the spec.
/// <https://spec.graphql.org/October2021/#sec-Errors.Error-result-format>
#[derive(Serialize, Debug, PartialEq)]
pub struct GraphQLError {
    /// A string describing the error
    pub message: String,
    /// The path of the response field which experienced the error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<Path>,
    /// Extensions to the error with additional information.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Extensions>,
    /// Is the error an internal error? Are we interested in monitoring it?
    #[serde(skip_serializing)]
    pub is_internal: bool,
}

#[derive(Serialize)]
pub struct Response {
    #[serde(skip_serializing)]
    pub status_code: http::status::StatusCode,
    #[serde(skip_serializing)]
    pub headers: http::HeaderMap,
    /// Each root field's value as the JSON bytes it was written to, serialized verbatim.
    pub data: Option<IndexMap<ast::Alias, Box<RawValue>>>,
    /// Errors entry shouldn't be present if no errors raised
    /// <https://spec.graphql.org/October2021/#sel-FAPHFCBUBpEm7G>
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<NonEmpty<GraphQLError>>,
}

impl Response {
    pub fn ok(data: IndexMap<ast::Alias, Box<RawValue>>) -> Self {
        Self {
            status_code: http::status::StatusCode::OK,
            headers: http::HeaderMap::default(),
            data: Some(data),
            errors: None,
        }
    }
    pub fn partial(
        data: IndexMap<ast::Alias, Box<RawValue>>,
        errors: Vec<GraphQLError>,
        headers: http::HeaderMap,
    ) -> Self {
        Self {
            status_code: http::status::StatusCode::OK,
            headers,
            data: Some(data),
            errors: NonEmpty::from_vec(errors),
        }
    }

    pub fn error_with_status(status_code: http::status::StatusCode, error: GraphQLError) -> Self {
        Self {
            status_code,
            headers: http::HeaderMap::default(),
            data: None,
            errors: Some(nonempty![error]),
        }
    }

    pub fn error_message_with_status(
        status_code: http::status::StatusCode,
        message: String,
        is_internal: bool,
    ) -> Self {
        Self {
            status_code,
            headers: http::HeaderMap::default(),
            data: None,
            errors: Some(nonempty![GraphQLError {
                is_internal,
                message,
                path: None,
                extensions: None,
            }]),
        }
    }

    pub fn error_message_with_status_and_details(
        status_code: http::status::StatusCode,
        message: String,
        details: serde_json::Value,
        is_internal: bool,
    ) -> Self {
        Self {
            status_code,
            headers: http::HeaderMap::default(),
            data: None,
            errors: Some(nonempty![GraphQLError {
                is_internal,
                message,
                path: None,
                extensions: Some(Extensions { details }),
            }]),
        }
    }

    pub fn error(error: GraphQLError, headers: http::HeaderMap) -> Self {
        Self {
            status_code: http::status::StatusCode::OK,
            headers,
            data: None,
            errors: Some(nonempty![error]),
        }
    }

    pub fn errors_with_status(
        status_code: http::status::StatusCode,
        errors: NonEmpty<GraphQLError>,
    ) -> Self {
        Self {
            status_code,
            headers: http::HeaderMap::default(),
            data: None,
            errors: Some(errors),
        }
    }

    pub fn errors(errors: NonEmpty<GraphQLError>) -> Self {
        Self {
            status_code: http::status::StatusCode::OK,
            headers: http::HeaderMap::default(),
            data: None,
            errors: Some(errors),
        }
    }

    pub fn does_contains_error(&self) -> bool {
        self.errors.is_some()
    }

    /// About the size of the JSON body: the root fields' bytes and keys, and a
    /// guess for each error. Enough that a body with no errors is written with
    /// no growth of its buffer.
    fn body_capacity(&self) -> usize {
        let data: usize = self.data.as_ref().map_or(0, |data| {
            data.iter()
                .map(|(alias, value)| alias.0.as_str().len() + value.get().len() + 4)
                .sum()
        });
        let errors = self.errors.as_ref().map_or(0, |errors| 256 * errors.len());
        32 + data + errors
    }
}

impl axum::response::IntoResponse for Response {
    fn into_response(self) -> axum::response::Response {
        use axum::http::{HeaderValue, header::CONTENT_TYPE};

        // Written as `axum::Json` writes it (the same serializer, so the same
        // bytes, and the same content type), into a buffer sized from the
        // root fields rather than one that starts at 128 bytes and grows.
        let mut body = Vec::with_capacity(self.body_capacity());
        let content = match serde_json::to_writer(&mut body, &self) {
            Ok(()) => (
                [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                body,
            ),
            // `axum::Json`'s answer to a value that does not serialize.
            Err(error) => {
                return (
                    self.status_code,
                    self.headers,
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        [(
                            CONTENT_TYPE,
                            HeaderValue::from_static("text/plain; charset=utf-8"),
                        )],
                        error.to_string(),
                    ),
                )
                    .into_response();
            }
        };
        (self.status_code, self.headers, content).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::PathSegment;
    use crate::ast::common::Name;
    use serde_json;

    #[test]
    fn test_path_serializing() {
        let path = vec![
            PathSegment::field(Name::new("one").unwrap()),
            PathSegment::index(2),
            PathSegment::index(3),
            PathSegment::field(Name::new("four").unwrap()),
        ];
        let serialized_value = serde_json::value::to_value(path).unwrap();
        assert_eq!(serialized_value, serde_json::json!(["one", 2, 3, "four"]));
    }
}
