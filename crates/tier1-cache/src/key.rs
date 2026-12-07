//! Exact cache keys (ADR 0015, "Exact keys, no hashes"): the inputs
//! themselves, in a tagged encoding, never a hash of them.
//!
//! Every part starts with a type tag. A string or byte string has a length
//! prefix; a sequence or map of known length has its length, one of unknown
//! length an end marker. Serde data goes through [`KeyWriter`]'s
//! `serde::Serializer`, which writes a tag of its own for every call kind
//! and the enum's name, index and name of every variant. So the encoding is
//! injective: two different inputs never encode to the same bytes, whatever
//! their JSON would be. A value that serializes as a unit variant and one
//! that serializes as a string of the same text (`ComparisonOperator`'s
//! built-in `_eq` and its untagged `Custom("_eq")`) stay apart, and so do
//! `SessionVariableValue::Unparsed("5")` and `Parsed(5)`.
//!
//! Inputs that are equal but encode differently (object keys in another
//! order, `1` and `1.0`) only cost a miss, never a wrong entry.

use std::fmt;

use serde::ser::{self, Serialize};

/// The tag that starts every encoded part.
mod tag {
    pub const BOOL_FALSE: u8 = 1;
    pub const BOOL_TRUE: u8 = 2;
    pub const I8: u8 = 3;
    pub const I16: u8 = 4;
    pub const I32: u8 = 5;
    pub const I64: u8 = 6;
    pub const I128: u8 = 7;
    pub const U8: u8 = 8;
    pub const U16: u8 = 9;
    pub const U32: u8 = 10;
    pub const U64: u8 = 11;
    pub const U128: u8 = 12;
    pub const F32: u8 = 13;
    pub const F64: u8 = 14;
    pub const CHAR: u8 = 15;
    pub const STR: u8 = 16;
    pub const BYTES: u8 = 17;
    pub const NONE: u8 = 18;
    pub const SOME: u8 = 19;
    pub const UNIT: u8 = 20;
    pub const UNIT_STRUCT: u8 = 21;
    pub const UNIT_VARIANT: u8 = 22;
    pub const NEWTYPE_STRUCT: u8 = 23;
    pub const NEWTYPE_VARIANT: u8 = 24;
    pub const SEQ: u8 = 25;
    pub const SEQ_UNKNOWN_LEN: u8 = 26;
    pub const TUPLE: u8 = 27;
    pub const TUPLE_STRUCT: u8 = 28;
    pub const TUPLE_VARIANT: u8 = 29;
    pub const MAP: u8 = 30;
    pub const MAP_UNKNOWN_LEN: u8 = 31;
    pub const STRUCT: u8 = 32;
    pub const STRUCT_VARIANT: u8 = 33;
    pub const SKIPPED_FIELD: u8 = 34;
    /// Closes a sequence or map of unknown length. No part starts with it.
    pub const END: u8 = 35;
}

/// Builds one key. Each `write_*` appends one tagged part.
#[derive(Debug, Default)]
pub struct KeyWriter {
    buf: Vec<u8>,
}

impl KeyWriter {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    pub fn write_str(&mut self, s: &str) {
        self.buf.push(tag::STR);
        self.write_len(s.len());
        self.buf.extend_from_slice(s.as_bytes());
    }

    /// A byte string: the tag, the length, then the bytes. Never equal to a
    /// [`Self::write_str`] of the same bytes, whose tag differs.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.push(tag::BYTES);
        self.write_len(bytes.len());
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_option_str(&mut self, s: Option<&str>) {
        match s {
            None => self.buf.push(tag::NONE),
            Some(s) => {
                self.buf.push(tag::SOME);
                self.write_str(s);
            }
        }
    }

    /// A map of known length: the tag, the length, then each entry's key
    /// (a string) and value (serde data).
    pub fn write_map<'a, K, V>(
        &mut self,
        len: usize,
        entries: impl IntoIterator<Item = (K, &'a V)>,
    ) -> Result<(), KeyError>
    where
        K: AsRef<str>,
        V: Serialize + ?Sized + 'a,
    {
        self.buf.push(tag::MAP);
        self.write_len(len);
        let mut written = 0;
        for (key, value) in entries {
            self.write_str(key.as_ref());
            self.write_value(value)?;
            written += 1;
        }
        if written == len {
            Ok(())
        } else {
            Err(KeyError(format!(
                "a map said it had {len} entries and had {written}"
            )))
        }
    }

    /// Serde data, through the tagging serializer.
    pub fn write_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), KeyError> {
        value.serialize(&mut *self)
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }

    /// A length as unsigned LEB128.
    fn write_len(&mut self, len: usize) {
        let mut n = len as u64;
        loop {
            #[allow(clippy::cast_possible_truncation)]
            let byte = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                self.buf.push(byte);
                return;
            }
            self.buf.push(byte | 0x80);
        }
    }

    fn write_name(&mut self, name: &str) {
        self.write_len(name.len());
        self.buf.extend_from_slice(name.as_bytes());
    }

    fn write_variant(&mut self, tag: u8, name: &str, index: u32, variant: &str) {
        self.buf.push(tag);
        self.write_name(name);
        self.write_len(index as usize);
        self.write_name(variant);
    }
}

/// A `Serialize` impl reported an error of its own: no key, so no caching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyError(String);

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "could not encode a cache key: {}", self.0)
    }
}

impl std::error::Error for KeyError {}

impl ser::Error for KeyError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        KeyError(msg.to_string())
    }
}

/// A sequence, tuple, map or struct being written; `end` closes one of
/// unknown length.
pub struct Compound<'a> {
    writer: &'a mut KeyWriter,
    closes: bool,
}

impl Compound<'_> {
    fn end(self) {
        if self.closes {
            self.writer.buf.push(tag::END);
        }
    }
}

impl<'a> ser::Serializer for &'a mut KeyWriter {
    type Ok = ();
    type Error = KeyError;
    type SerializeSeq = Compound<'a>;
    type SerializeTuple = Compound<'a>;
    type SerializeTupleStruct = Compound<'a>;
    type SerializeTupleVariant = Compound<'a>;
    type SerializeMap = Compound<'a>;
    type SerializeStruct = Compound<'a>;
    type SerializeStructVariant = Compound<'a>;

    fn serialize_bool(self, v: bool) -> Result<(), KeyError> {
        self.buf
            .push(if v { tag::BOOL_TRUE } else { tag::BOOL_FALSE });
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<(), KeyError> {
        self.buf.push(tag::I8);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i16(self, v: i16) -> Result<(), KeyError> {
        self.buf.push(tag::I16);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i32(self, v: i32) -> Result<(), KeyError> {
        self.buf.push(tag::I32);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i64(self, v: i64) -> Result<(), KeyError> {
        self.buf.push(tag::I64);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i128(self, v: i128) -> Result<(), KeyError> {
        self.buf.push(tag::I128);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<(), KeyError> {
        self.buf.push(tag::U8);
        self.buf.push(v);
        Ok(())
    }

    fn serialize_u16(self, v: u16) -> Result<(), KeyError> {
        self.buf.push(tag::U16);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u32(self, v: u32) -> Result<(), KeyError> {
        self.buf.push(tag::U32);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u64(self, v: u64) -> Result<(), KeyError> {
        self.buf.push(tag::U64);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u128(self, v: u128) -> Result<(), KeyError> {
        self.buf.push(tag::U128);
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    /// The bits, so `-0.0` and `0.0` (equal as floats) stay apart: a miss,
    /// never a wrong entry.
    fn serialize_f32(self, v: f32) -> Result<(), KeyError> {
        self.buf.push(tag::F32);
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }

    fn serialize_f64(self, v: f64) -> Result<(), KeyError> {
        self.buf.push(tag::F64);
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }

    fn serialize_char(self, v: char) -> Result<(), KeyError> {
        self.buf.push(tag::CHAR);
        self.buf.extend_from_slice(&u32::from(v).to_le_bytes());
        Ok(())
    }

    fn serialize_str(self, v: &str) -> Result<(), KeyError> {
        self.write_str(v);
        Ok(())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<(), KeyError> {
        self.buf.push(tag::BYTES);
        self.write_len(v.len());
        self.buf.extend_from_slice(v);
        Ok(())
    }

    fn serialize_none(self) -> Result<(), KeyError> {
        self.buf.push(tag::NONE);
        Ok(())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), KeyError> {
        self.buf.push(tag::SOME);
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), KeyError> {
        self.buf.push(tag::UNIT);
        Ok(())
    }

    fn serialize_unit_struct(self, name: &'static str) -> Result<(), KeyError> {
        self.buf.push(tag::UNIT_STRUCT);
        self.write_name(name);
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<(), KeyError> {
        self.write_variant(tag::UNIT_VARIANT, name, variant_index, variant);
        Ok(())
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<(), KeyError> {
        self.buf.push(tag::NEWTYPE_STRUCT);
        self.write_name(name);
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), KeyError> {
        self.write_variant(tag::NEWTYPE_VARIANT, name, variant_index, variant);
        value.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Compound<'a>, KeyError> {
        Ok(self.open(tag::SEQ, tag::SEQ_UNKNOWN_LEN, len))
    }

    fn serialize_tuple(self, len: usize) -> Result<Compound<'a>, KeyError> {
        self.buf.push(tag::TUPLE);
        self.write_len(len);
        Ok(Compound {
            writer: self,
            closes: false,
        })
    }

    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Compound<'a>, KeyError> {
        self.buf.push(tag::TUPLE_STRUCT);
        self.write_name(name);
        self.write_len(len);
        Ok(Compound {
            writer: self,
            closes: false,
        })
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Compound<'a>, KeyError> {
        self.write_variant(tag::TUPLE_VARIANT, name, variant_index, variant);
        self.write_len(len);
        Ok(Compound {
            writer: self,
            closes: false,
        })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Compound<'a>, KeyError> {
        Ok(self.open(tag::MAP, tag::MAP_UNKNOWN_LEN, len))
    }

    fn serialize_struct(self, name: &'static str, len: usize) -> Result<Compound<'a>, KeyError> {
        self.buf.push(tag::STRUCT);
        self.write_name(name);
        self.write_len(len);
        Ok(Compound {
            writer: self,
            closes: false,
        })
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Compound<'a>, KeyError> {
        self.write_variant(tag::STRUCT_VARIANT, name, variant_index, variant);
        self.write_len(len);
        Ok(Compound {
            writer: self,
            closes: false,
        })
    }

    fn is_human_readable(&self) -> bool {
        // As serde_json: types that serialize differently for binary formats
        // still produce the same key for the same value.
        true
    }
}

impl KeyWriter {
    /// A sequence or map: its length when known, else an end marker later.
    fn open(&mut self, known: u8, unknown: u8, len: Option<usize>) -> Compound<'_> {
        if let Some(len) = len {
            self.buf.push(known);
            self.write_len(len);
            Compound {
                writer: self,
                closes: false,
            }
        } else {
            self.buf.push(unknown);
            Compound {
                writer: self,
                closes: true,
            }
        }
    }
}

impl ser::SerializeSeq for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), KeyError> {
        value.serialize(&mut *self.writer)
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

impl ser::SerializeTuple for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), KeyError> {
        value.serialize(&mut *self.writer)
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

impl ser::SerializeTupleStruct for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), KeyError> {
        value.serialize(&mut *self.writer)
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

impl ser::SerializeTupleVariant for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), KeyError> {
        value.serialize(&mut *self.writer)
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

impl ser::SerializeMap for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), KeyError> {
        key.serialize(&mut *self.writer)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), KeyError> {
        value.serialize(&mut *self.writer)
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

impl ser::SerializeStruct for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), KeyError> {
        self.writer.write_name(key);
        value.serialize(&mut *self.writer)
    }

    fn skip_field(&mut self, key: &'static str) -> Result<(), KeyError> {
        self.writer.buf.push(tag::SKIPPED_FIELD);
        self.writer.write_name(key);
        Ok(())
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

impl ser::SerializeStructVariant for Compound<'_> {
    type Ok = ();
    type Error = KeyError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), KeyError> {
        self.writer.write_name(key);
        value.serialize(&mut *self.writer)
    }

    fn skip_field(&mut self, key: &'static str) -> Result<(), KeyError> {
        self.writer.buf.push(tag::SKIPPED_FIELD);
        self.writer.write_name(key);
        Ok(())
    }

    fn end(self) -> Result<(), KeyError> {
        Compound::end(self);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use serde_json::json;

    fn key(value: &impl Serialize) -> Vec<u8> {
        let mut writer = KeyWriter::default();
        writer.write_value(value).expect("the value encodes");
        writer.finish()
    }

    /// Like `open_dds::query::ComparisonOperator`: a renamed built-in and an
    /// untagged custom operator that serialize to the same JSON.
    #[derive(Serialize)]
    enum Operator {
        #[serde(rename = "_eq")]
        Equals,
        #[serde(untagged)]
        Custom(String),
    }

    /// Like `SessionVariableValue`.
    #[derive(Serialize)]
    enum SessionValue {
        Unparsed(String),
        Parsed(serde_json::Value),
    }

    #[test]
    fn operators_with_the_same_json_get_different_keys() {
        let built_in = Operator::Equals;
        let custom = Operator::Custom("_eq".to_string());
        assert_eq!(
            serde_json::to_string(&built_in).unwrap(),
            serde_json::to_string(&custom).unwrap(),
            "the premise: the JSON is the same"
        );
        assert_ne!(key(&built_in), key(&custom));
    }

    #[test]
    fn unparsed_and_parsed_session_values_get_different_keys() {
        assert_ne!(
            key(&SessionValue::Unparsed("5".to_string())),
            key(&SessionValue::Parsed(json!(5)))
        );
    }

    #[test]
    fn json_values_of_different_types_get_different_keys() {
        let values = [
            json!(null),
            json!(false),
            json!(0),
            json!(-1),
            json!(1.5),
            json!("0"),
            json!(""),
            json!([]),
            json!({}),
            json!([null]),
            json!({"": null}),
            json!(["a", "b"]),
            json!(["ab"]),
            json!({"a": "b"}),
            json!({"ab": ""}),
        ];
        let keys: Vec<_> = values.iter().map(key).collect();
        for (i, a) in keys.iter().enumerate() {
            for (j, b) in keys.iter().enumerate() {
                assert_eq!(i == j, a == b, "{} and {}", values[i], values[j]);
            }
        }
    }

    #[test]
    fn strings_are_length_prefixed_so_splits_differ() {
        let mut ab_c = KeyWriter::default();
        ab_c.write_str("ab");
        ab_c.write_str("c");
        let mut a_bc = KeyWriter::default();
        a_bc.write_str("a");
        a_bc.write_str("bc");
        assert_ne!(ab_c.finish(), a_bc.finish());
    }

    #[test]
    fn an_absent_string_differs_from_an_empty_one() {
        let mut none = KeyWriter::default();
        none.write_option_str(None);
        let mut empty = KeyWriter::default();
        empty.write_option_str(Some(""));
        assert_ne!(none.finish(), empty.finish());
    }

    #[test]
    fn long_lengths_take_several_bytes() {
        let mut writer = KeyWriter::default();
        writer.write_str(&"x".repeat(300));
        let key = writer.finish();
        // tag, two LEB128 bytes (300 = 0b10_0101100), then the text
        assert_eq!(&key[..3], &[tag::STR, 0b1010_1100, 0b0000_0010]);
        assert_eq!(key.len(), 3 + 300);
    }

    #[test]
    fn equal_values_get_equal_keys() {
        let value = json!({"a": [1, 2.5, "x", null, {"b": true}]});
        assert_eq!(key(&value), key(&value.clone()));
    }

    #[test]
    fn a_map_that_lies_about_its_length_is_an_error() {
        let mut writer = KeyWriter::default();
        let entries = [("a", &json!(1))];
        assert!(writer.write_map(2, entries).is_err());
    }
}
