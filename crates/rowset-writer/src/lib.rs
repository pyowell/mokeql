//! Writes the connector's `ndc_models::RowSet`s straight to JSON response
//! bytes, in one pass, against an [`OutputShape`] the frontend compiles.
//!
//! ADR 0014 (`docs/adr/0014-serialize-straight-from-rowset.md`) decided
//! it: no `IndexMap<Alias, serde_json::Value>` tree per row, no
//! `serde_json::from_value` / `to_value` round trip for nested rows. The output
//! is the same bytes as the GraphQL frontend's `process_response` followed by
//! `serde_json::to_vec` today, and [`WriteError`] carries the same error
//! summaries, word for word.
//!
//! ```
//! use rowset_writer::{Cardinality, FieldSource, OutputShape, RootShape};
//!
//! let shape = OutputShape::object(vec![
//!     ("__typename".into(), FieldSource::Constant("Album".into())),
//!     ("Title".into(), FieldSource::Column("Title".into())),
//! ]);
//! let root = RootShape::Rows { shape, cardinality: Cardinality::Many };
//! let rowsets: Vec<ndc_models::RowSet> =
//!     serde_json::from_str(r#"[{"rows": [{"Title": "Facelift"}]}]"#).unwrap();
//!
//! let mut out = Vec::new();
//! rowset_writer::write(&mut out, &rowsets, &root).unwrap();
//! assert_eq!(out, br#"[{"__typename":"Album","Title":"Facelift"}]"#);
//! ```

mod error;
mod joins;
mod members;
#[cfg(feature = "prototype")]
pub mod raw;
mod raw_value;
mod row;
mod rows;
mod shape;
#[cfg(feature = "prototype")]
pub mod tape;
mod write;
mod write_response;

pub use error::WriteError;
pub use joins::{Joins, RemoteRows, Through};
pub use rows::{Cell, Leaf, RawResponse, RawRow, RawRowSet, Span};
pub use shape::{
    AggregateField, AggregateShape, Cardinality, CommandShape, FieldSource, GlobalIdColumn,
    GroupsShape, OutputShape, ResponseConfig, RootShape,
};
pub use write::{Written, write, write_procedure_result, write_procedure_result_raw, write_raw};
pub use write_response::{write_response, write_response_row, write_response_to};

/// The column a command's value comes in, in each row of its `RowSet`.
pub const COMMAND_VALUE_COLUMN: &str = "__value";

/// The version every global ID is written with.
pub const GLOBAL_ID_VERSION: u16 = 1;
