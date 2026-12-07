//! `rowset_writer::FieldSource::GlobalId` writes the same bytes as GraphQL's own global ID,
//! `graphql_schema::GlobalID` serialized and base64-encoded (ADR 0014: the format belongs to
//! GraphQL, so the GraphQL frontend pins the writer to it). Column names are the ones the
//! engine asks the connector for (`graphql_ir::global_id_col_format`).

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use graphql_schema::GlobalID;
use lang_graphql::ast::common::{Alias, Name, TypeName};
use rowset_writer::{Cardinality, FieldSource, GlobalIdColumn, OutputShape, RootShape};
use serde_json::{Value, json};

/// The global ID of one row, written by the writer and by `GlobalID`.
fn both(typename: &str, alias: &str, id: &[(&str, Value)]) -> (String, String) {
    let alias = Alias::new(Name::new(alias).unwrap());
    let fields: Vec<open_dds::types::FieldName> = id
        .iter()
        .map(|(name, _)| {
            open_dds::types::FieldName::new(open_dds::identifier::Identifier::new(*name).unwrap())
        })
        .collect();

    // The writer, through the shape the GraphQL frontend compiles.
    let mut row = serde_json::Map::new();
    for (field, (_, value)) in fields.iter().zip(id) {
        row.insert(
            graphql_ir::global_id_col_format(&alias, field),
            value.clone(),
        );
    }
    let shape = OutputShape::object(vec![(
        "id".into(),
        FieldSource::GlobalId {
            typename: typename.into(),
            columns: fields
                .iter()
                .map(|field| GlobalIdColumn {
                    id_key: field.as_str().into(),
                    column: graphql_ir::global_id_col_format(&alias, field).into(),
                })
                .collect(),
        },
    )]);
    let rowsets: Vec<ndc_models::RowSet> =
        serde_json::from_value(json!([{ "rows": [row] }])).unwrap();
    let root = RootShape::Rows {
        shape,
        cardinality: Cardinality::One,
    };
    let (raw, _) = rowset_writer::write_raw(&rowsets, &root).unwrap();
    let written: Value = serde_json::from_str(raw.get()).unwrap();
    let ours = written["id"].as_str().unwrap().to_owned();

    // GraphQL's own.
    let global_id = GlobalID {
        version: graphql_ir::GLOBAL_ID_VERSION,
        typename: TypeName(Name::new(typename).unwrap()),
        id: fields
            .into_iter()
            .zip(id.iter().map(|(_, value)| value.clone()))
            .collect::<BTreeMap<_, _>>(),
    };
    let theirs = STANDARD.encode(serde_json::to_string(&global_id).unwrap());
    (ours, theirs)
}

#[test]
fn the_writer_and_graphql_share_one_version() {
    assert_eq!(
        rowset_writer::GLOBAL_ID_VERSION,
        graphql_ir::GLOBAL_ID_VERSION
    );
}

/// A type name, a field alias and the global ID's fields with their values.
type Case = (&'static str, &'static str, Vec<(&'static str, Value)>);

#[test]
fn a_global_id_is_graphqls_global_id() {
    let cases: Vec<Case> = vec![
        ("Article", "id", vec![("article_id", json!(1))]),
        // Keys sorted as `GlobalID`'s `BTreeMap` sorts them, whatever the order given.
        (
            "Track",
            "trackId",
            vec![
                ("title", json!("Facelift")),
                ("TrackId", json!(12)),
                ("album_id", json!(3)),
                ("Zeta", json!(null)),
            ],
        ),
        // Values of every kind, written as `GlobalID` writes them.
        (
            "Mixed",
            "node_id",
            vec![
                ("price", json!(12.5)),
                ("big", json!(18446744073709551615u64)),
                ("negative", json!(-7)),
                ("name", json!("caf\u{e9} \"quoted\" \\ \n tab\t")),
                ("tags", json!(["a", 1, null, {"b": true}])),
                ("nested", json!({"z": 1, "a": [1.25, false]})),
            ],
        ),
    ];
    for (typename, alias, id) in cases {
        let (ours, theirs) = both(typename, alias, &id);
        assert_eq!(ours, theirs, "{typename}: {id:?}");
    }
}
