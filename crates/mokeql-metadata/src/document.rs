//! Preserve serde_json's last-value semantics for OpenDD. For MokeQL settings,
//! remember duplicates in the same pass that builds the JSON value. The
//! discriminator can follow the definition, so decide at the end of the object.

use serde::de::{Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

pub(super) fn parse(input: &str) -> anyhow::Result<Value> {
    let mut deserializer = serde_json::Deserializer::from_str(input);
    let (value, duplicate) = Scope::Root.deserialize(&mut deserializer)?;
    deserializer.end()?;
    if let Some(key) = duplicate {
        return Err(super::write_grants::invalid("duplicate key in McpConfig", key).into());
    }
    Ok(value)
}

/// Entitlement sources have no last-value-wins keys, even inside rows.
pub fn source_json(input: &[u8]) -> Option<Value> {
    let mut decoder = serde_json::Deserializer::from_slice(input);
    let (value, duplicate) = Scope::Nested.deserialize(&mut decoder).ok()?;
    decoder.end().ok()?;
    duplicate.is_none().then_some(value)
}

#[derive(Clone, Copy)]
enum Scope {
    Root,
    Supergraph,
    Objects,
    Object,
    Nested,
}

impl<'de> DeserializeSeed<'de> for Scope {
    type Value = (Value, Option<String>);

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Self::Value, D::Error> {
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Scope {
    type Value = (Value, Option<String>);

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = serde_json::Map::new();
        let mut duplicate = None;
        let mut is_config = false;
        let mut is_provider = false;
        while let Some(key) = map.next_key::<String>()? {
            let scope = match (self, key.as_str()) {
                (Self::Root, "supergraph") => Self::Supergraph,
                (Self::Supergraph, "objects") => Self::Objects,
                (Self::Object | Self::Nested, _) => Self::Nested,
                _ => {
                    fields.insert(key, map.next_value()?);
                    continue;
                }
            };
            let (value, nested) = map.next_value_seed(scope)?;
            is_provider |= key == "kind" && value == "EntitlementProvider";
            if matches!(scope, Self::Supergraph | Self::Objects)
                && let Some(previous) = fields.get(&key)
                && [previous, &value].into_iter().any(|v| {
                    let items = if matches!(scope, Self::Supergraph) {
                        &v["objects"]
                    } else {
                        v
                    };
                    items.as_array().is_some_and(|objects| {
                        objects
                            .iter()
                            .any(|item| item["kind"] == "EntitlementProvider")
                    })
                })
            {
                return Err(serde::de::Error::custom(
                    "duplicate EntitlementProvider container",
                ));
            }
            is_config |= key == "kind" && value == "McpConfig";
            duplicate = duplicate.or(nested);
            if matches!(scope, Self::Nested) && fields.contains_key(&key) {
                duplicate = Some(key.clone());
            }
            fields.insert(key, value);
        }
        if matches!(self, Self::Object) && is_provider && duplicate.is_some() {
            return Err(serde::de::Error::custom(
                "duplicate key in EntitlementProvider",
            ));
        }
        if matches!(self, Self::Object) && !is_config {
            duplicate = None;
        }
        Ok((Value::Object(fields), duplicate))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if !matches!(self, Self::Objects | Self::Nested) {
            let array = Value::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))?;
            return Ok((array, None));
        }
        let scope = if matches!(self, Self::Objects) {
            Self::Object
        } else {
            Self::Nested
        };
        let mut items = Vec::new();
        let mut duplicate = None;
        while let Some((value, nested)) = seq.next_element_seed(scope)? {
            duplicate = duplicate.or(nested);
            items.push(value);
        }
        Ok((Value::Array(items), duplicate))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok((Value::Null, None))
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok((value.into(), None))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok((value.into(), None))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok((value.into(), None))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok((value.into(), None))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok((value.into(), None))
    }
}
