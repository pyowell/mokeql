//! A JSON Value normally keeps the last occurrence of a key. Reject ambiguous
//! supergraph policy before that information is lost, in the original parse.
//! Leave subgraphs and bare OpenDD arrays on serde_json's normal path.

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

pub(super) struct Document<const ROOT: bool>(pub Value);

impl<'de, const ROOT: bool> Deserialize<'de> for Document<ROOT> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_any(Json::<ROOT>).map(Self)
    }
}

struct Json<const ROOT: bool>;

impl<'de, const ROOT: bool> Visitor<'de> for Json<ROOT> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = if ROOT && key != "supergraph" {
                map.next_value()?
            } else {
                if fields.contains_key(&key) {
                    return Err(A::Error::custom(format!(
                        "duplicate key '{key}' in supergraph"
                    )));
                }
                map.next_value::<Document<false>>()?.0
            };
            fields.insert(key, value);
        }
        Ok(Value::Object(fields))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        if ROOT {
            return Value::deserialize(serde::de::value::SeqAccessDeserializer::new(seq));
        }
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<Document<false>>()? {
            items.push(item.0);
        }
        Ok(Value::Array(items))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
}
