//! The ways a response is made from the connector's bytes, for ADR 0014's
//! benchmark (#83): step 1 (serde_json into `RowSet`, then the writer), the
//! step 2 prototypes (raw leaves borrowed or owned, sonic-rs's `LazyValue`,
//! simd-json's tape), step 2 as built (#88) and today's `value_tree`.

use ndc_models::RowSet;
use rowset_writer::RootShape;
use rowset_writer::raw::{self, Decoder, FromText, Leaf, RawRowSet};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// serde_json decode into `Vec<RowSet>`, then `rowset_writer::write`.
    Step1,
    /// serde_json decode into raw rows whose leaves borrow the body (each
    /// value read once, its text found in the body: `raw::decode`; #83
    /// measured `&RawValue`, which serde_json 1.0.157 checks twice), then
    /// the raw-row path.
    RawBorrowed,
    /// The same with each leaf's text copied out, one allocation per value
    /// (`Box<str>`; #83 measured `Box<RawValue>`, ADR 0014's fallback).
    RawOwned,
    /// sonic-rs decode into raw rows of `LazyValue`s, then the raw-row path.
    SonicLazy,
    /// simd-json decode into its tape (of a copy of the body: simd-json
    /// rewrites its input), then the tape writer.
    SimdTape,
    /// Step 2 as built (#88): `RawResponse::decode` (leaves are ranges of the
    /// body, which is copied into a `Bytes` here, as the engine gets it from
    /// the HTTP client), then `write_response_to`.
    Step2,
    /// Today's path: serde_json into `Vec<RowSet>`, an `IndexMap` tree per
    /// row, `serde_json::to_vec`.
    ValueTree,
}

/// Every variant, today's last.
pub const VARIANTS: [Variant; 7] = [
    Variant::Step1,
    Variant::Step2,
    Variant::RawBorrowed,
    Variant::RawOwned,
    Variant::SonicLazy,
    Variant::SimdTape,
    Variant::ValueTree,
];

impl Variant {
    pub fn name(self) -> &'static str {
        match self {
            Variant::Step1 => "step1",
            Variant::RawBorrowed => "raw_borrowed",
            Variant::RawOwned => "raw_owned",
            Variant::SonicLazy => "sonic_lazy",
            Variant::SimdTape => "simd_tape",
            Variant::Step2 => "step2",
            Variant::ValueTree => "value_tree",
        }
    }

    /// Decodes the connector's `bytes` and writes the response for `root` to
    /// `out` (`value_tree` replaces `out` with its own buffer).
    pub fn decode_and_write(
        self,
        bytes: &[u8],
        root: &RootShape,
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        let text = |error: &dyn std::fmt::Display| error.to_string();
        match self {
            Variant::Step1 => {
                let rowsets: Vec<RowSet> = serde_json::from_slice(bytes).map_err(|e| text(&e))?;
                rowset_writer::write(out, &rowsets, root)
                    .map(drop)
                    .map_err(|e| text(&e))
            }
            Variant::RawBorrowed => {
                let rowsets: Vec<RawRowSet<'_, Borrowed<'_>>> =
                    raw::decode(bytes).map_err(|e| text(&e))?;
                raw::write_raw::<SerdeBorrowed>(out, &rowsets, root).map_err(|e| text(&e))
            }
            Variant::RawOwned => {
                let rowsets: Vec<RawRowSet<'_, Owned>> =
                    raw::decode(bytes).map_err(|e| text(&e))?;
                raw::write_raw::<SerdeOwned>(out, &rowsets, root).map_err(|e| text(&e))
            }
            Variant::SonicLazy => {
                let rowsets: Vec<RawRowSet<'_, Lazy<'_>>> =
                    sonic_rs::from_slice(bytes).map_err(|e| text(&e))?;
                raw::write_raw::<SonicLazy>(out, &rowsets, root).map_err(|e| text(&e))
            }
            Variant::SimdTape => {
                let mut body = bytes.to_vec();
                rowset_writer::tape::decode_and_write(out, &mut body, root).map_err(|e| text(&e))
            }
            Variant::Step2 => {
                let response =
                    rowset_writer::RawResponse::decode(bytes::Bytes::copy_from_slice(bytes))
                        .map_err(|e| text(&e))?;
                rowset_writer::write_response_to(out, &response, root)
                    .map(drop)
                    .map_err(|e| text(&e))
            }
            Variant::ValueTree => {
                let rowsets: Vec<RowSet> = serde_json::from_slice(bytes).map_err(|e| text(&e))?;
                *out = crate::support::value_tree::write(rowsets, root)
                    .map_err(|e| format!("{e:?}"))?
                    .0;
                Ok(())
            }
        }
    }
}

/// A leaf borrowed from the body.
#[derive(Debug)]
pub struct Borrowed<'a>(&'a str);

impl<'a> FromText<'a> for Borrowed<'a> {
    fn from_text(text: &'a str) -> Self {
        Borrowed(text)
    }
}

impl Leaf for Borrowed<'_> {
    fn raw(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

pub struct SerdeBorrowed;

impl Decoder for SerdeBorrowed {
    type Leaf<'a> = Borrowed<'a>;
    fn rowset(json: &[u8]) -> Result<RawRowSet<'_, Borrowed<'_>>, String> {
        raw::decode_rowset(json).map_err(|error| error.to_string())
    }
}

/// A leaf copied out of the body: one allocation per value.
#[derive(Debug)]
pub struct Owned(Box<str>);

impl FromText<'_> for Owned {
    fn from_text(text: &str) -> Self {
        Owned(text.into())
    }
}

impl Leaf for Owned {
    fn raw(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

pub struct SerdeOwned;

impl Decoder for SerdeOwned {
    type Leaf<'a> = Owned;
    fn rowset(json: &[u8]) -> Result<RawRowSet<'_, Owned>, String> {
        raw::decode_rowset(json).map_err(|error| error.to_string())
    }
}

/// sonic-rs's raw value, borrowed from the body.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct Lazy<'a>(#[serde(borrow)] sonic_rs::LazyValue<'a>);

impl Leaf for Lazy<'_> {
    fn raw(&self) -> &[u8] {
        self.0.as_raw_str().as_bytes()
    }
}

pub struct SonicLazy;

impl Decoder for SonicLazy {
    type Leaf<'a> = Lazy<'a>;
    fn rowset(json: &[u8]) -> Result<RawRowSet<'_, Lazy<'_>>, String> {
        sonic_rs::from_slice(json).map_err(|error| error.to_string())
    }
}
