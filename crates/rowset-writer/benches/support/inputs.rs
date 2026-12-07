//! The bench inputs: connector responses as bytes, with the output shape a
//! frontend would compile for them.
//!
//! `reference_50` and `track_1000` were recorded once from ndc-postgres on the
//! Chinook data of `docker-compose.yaml` (`fixtures/README.md` says how);
//! `wide_10000` is generated from `track_1000`.

use std::sync::OnceLock;

use rowset_writer::{Cardinality, FieldSource, OutputShape, RootShape};

/// One bench input.
pub struct Input {
    pub name: &'static str,
    /// The connector's response body: a JSON array of `RowSet`s.
    pub bytes: &'static [u8],
    pub root: fn() -> RootShape,
}

pub const REFERENCE_50: &[u8] = include_bytes!("../../fixtures/recorded/reference_50.json");
pub const TRACK_1000: &[u8] = include_bytes!("../../fixtures/recorded/track_1000.json");

/// The three inputs of ADR 0014's benchmark, smallest first.
pub fn inputs() -> [Input; 3] {
    [
        Input {
            name: "reference_50",
            bytes: REFERENCE_50,
            root: reference_50_root,
        },
        Input {
            name: "track_1000",
            bytes: TRACK_1000,
            root: track_root,
        },
        Input {
            name: "wide_10000",
            bytes: wide_10000(),
            root: track_root,
        },
    ]
}

pub fn column(name: &str) -> (String, FieldSource) {
    (name.to_owned(), FieldSource::Column(name.into()))
}

/// The reference query, `albums_artist_50` of the chinook workload:
/// `Album(limit: 50, order_by: {AlbumId: Asc}) { AlbumId Title Artist { ArtistId Name } }`.
pub fn reference_50_root() -> RootShape {
    RootShape::Rows {
        shape: OutputShape::object(vec![
            column("AlbumId"),
            column("Title"),
            (
                "Artist".to_owned(),
                FieldSource::Relationship {
                    column: "Artist".into(),
                    shape: OutputShape::object(vec![column("ArtistId"), column("Name")]),
                    cardinality: Cardinality::One,
                },
            ),
        ]),
        cardinality: Cardinality::Many,
    }
}

/// Every column of `Track`, in the table's order.
pub const TRACK_COLUMNS: [&str; 9] = [
    "TrackId",
    "Name",
    "AlbumId",
    "MediaTypeId",
    "GenreId",
    "Composer",
    "Milliseconds",
    "Bytes",
    "UnitPrice",
];

pub fn track_root() -> RootShape {
    RootShape::Rows {
        shape: OutputShape::object(TRACK_COLUMNS.iter().map(|name| column(name)).collect()),
        cardinality: Cardinality::Many,
    }
}

/// 10,000 rows as wide as `Track` (`Track` has 3,503): the rows of
/// `track_1000` over and over, each with its own `TrackId` and `Name`, so no
/// two rows are the same. Generated once per process.
pub fn wide_10000() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let mut rowsets: Vec<serde_json::Value> =
            serde_json::from_slice(TRACK_1000).expect("track_1000 is JSON");
        let rows = rowsets[0]["rows"]
            .as_array_mut()
            .map(std::mem::take)
            .expect("track_1000 has rows");
        let wide: Vec<serde_json::Value> = (0..10_000)
            .map(|index| {
                let mut row = rows[index % rows.len()].clone();
                row["TrackId"] = (index + 1).into();
                let name = format!(
                    "{} ({})",
                    row["Name"].as_str().unwrap_or(""),
                    index / rows.len()
                );
                row["Name"] = name.into();
                row
            })
            .collect();
        rowsets[0]["rows"] = wide.into();
        serde_json::to_vec(&rowsets).expect("JSON writes")
    })
}
