//! What can go wrong while writing.

use std::fmt;

/// Why a write failed. `out` then holds a partial value, to be thrown away.
///
/// The variants are the two kinds of error today's `process_response` returns
/// for a bad connector response, with the same text: the GraphQL frontend
/// maps [`WriteError::BadNdcResponse`] to
/// `execute::NDCUnexpectedError::BadNDCResponse` and [`WriteError::Json`] to
/// `execute::FieldInternalError::JsonSerialization`.
#[derive(Debug)]
pub enum WriteError {
    /// The connector's response does not have the shape the query asked for:
    /// "missing field: …", "Unable to parse RowSet: …" and the rest.
    BadNdcResponse { summary: String },
    /// A nested value could not be read as rows (today's
    /// `serde_json::from_value` error, word for word).
    Json(serde_json::Error),
}

impl WriteError {
    pub(crate) fn bad(summary: impl Into<String>) -> Self {
        WriteError::BadNdcResponse {
            summary: summary.into(),
        }
    }

    pub(crate) fn missing_field(name: &str) -> Self {
        WriteError::bad(format!("missing field: {name}"))
    }
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::BadNdcResponse { summary } => f.write_str(summary),
            WriteError::Json(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WriteError::BadNdcResponse { .. } => None,
            WriteError::Json(error) => Some(error),
        }
    }
}
