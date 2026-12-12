//! JSON-RPC 2.0 as MCP 2026-07-28 uses it: the borrowed request envelope, error
//! codes, and the bytes of a response.

use std::borrow::Cow;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

/// The protocol version of a 2026-07-28 request (the modern era, ADR 0016).
pub(crate) const PROTOCOL_VERSION: &str = "2026-07-28";

/// The one legacy-era version served (dual-era, #94 and #106): an `initialize`
/// is answered with it, and a legacy request that sends `MCP-Protocol-Version`
/// must name it.
pub(crate) const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";

/// What `-32022`, `-32020` and `-32601` name as supported: both eras.
pub(crate) const SUPPORTED_VERSIONS: &[&str] = &[PROTOCOL_VERSION, LEGACY_PROTOCOL_VERSION];

/// The era a request is answered in, chosen from the request itself, never
/// from `clientInfo` (dual-era, #106): `initialize`, or no 2026-07-28 headers,
/// is legacy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Era {
    /// 2026-07-28: results carry `resultType`, and a tool's result is
    /// `structuredContent` only.
    Modern,
    /// 2025-11-25 and older: no `resultType`, `ttlMs` or `cacheScope`, and a
    /// tool's `structuredContent` is also sent as one text block.
    Legacy,
}

pub(crate) const PARSE_ERROR: i32 = -32700;
pub(crate) const INVALID_REQUEST: i32 = -32600;
pub(crate) const METHOD_NOT_FOUND: i32 = -32601;
pub(crate) const INVALID_PARAMS: i32 = -32602;
pub(crate) const INTERNAL_ERROR: i32 = -32603;
/// A required MCP header is missing, malformed, or does not match the body.
pub(crate) const HEADER_MISMATCH: i32 = -32020;
/// `MCP-Protocol-Version` names a version this server does not serve.
pub(crate) const UNSUPPORTED_PROTOCOL_VERSION: i32 = -32022;
/// The node is overloaded: admission control shed the request before `/mcp`
/// ran (ADR 0020, section 7; #164). A server-defined code (-32000 to -32099).
pub const OVERLOADED: i32 = -32001;

/// A JSON-RPC error object.
#[derive(Debug, Serialize)]
pub(crate) struct RpcError {
    pub code: i32,
    pub message: Cow<'static, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// The request envelope, read from the body in one pass without building a
/// `Value`: `params` included, so no member is read twice. Only `id` is kept
/// raw, as the reply echoes it byte for byte.
#[derive(Deserialize)]
pub(crate) struct Envelope<'a> {
    #[serde(default, borrow, deserialize_with = "string")]
    pub jsonrpc: Option<Cow<'a, str>>,
    /// `Some` whenever the member is present, `null` included, so a notification
    /// (no `id`) and a `null` id (refused) stay apart.
    #[serde(default, borrow, deserialize_with = "present")]
    pub id: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "string")]
    pub method: Option<Cow<'a, str>>,
    /// `None` when absent or `null`.
    #[serde(default, borrow)]
    pub params: Option<ParamsRead<'a>>,
}

/// `params` as the envelope reads them. What is wrong with them never refuses
/// the body: it is answered after the envelope's own checks, with the request's
/// id (or not at all, for a notification).
pub(crate) enum ParamsRead<'a> {
    /// Not an object.
    NotObject,
    /// An object with a member the checks read of the wrong type, or given twice.
    Invalid,
    /// The members the checks read, and a tool call's `arguments` as received
    /// (`None` when missing, `null`, or given twice).
    Object {
        params: Params<'a>,
        arguments: Option<&'a RawValue>,
    },
}

/// The parts of `params` the protocol checks read. Every other member is skipped.
#[derive(Default)]
pub(crate) struct Params<'a> {
    pub meta: Option<Meta<'a>>,
    /// Whether a `cursor` other than `null` was sent. None is ever issued.
    pub cursor: bool,
    pub name: Option<Cow<'a, str>>,
    pub uri: Option<Cow<'a, str>>,
}

/// The per-request `_meta` fields 2026-07-28 requires.
#[derive(Default)]
pub(crate) struct Meta<'a> {
    pub protocol_version: Option<Cow<'a, str>>,
    /// Whether `clientCapabilities` is an object. Its members are not read.
    pub client_capabilities: bool,
}

const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";

impl<'de: 'a, 'a> Deserialize<'de> for ParamsRead<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match deserializer.deserialize_any(AnyValue(ParamsMap))? {
            Kind::Map(params) => params,
            Kind::Null | Kind::Str(_) | Kind::Other => ParamsRead::NotObject,
        })
    }
}

/// `_meta` where it must be well formed (a tool call's one pass, which takes
/// the generic path on any error).
impl<'de: 'a, 'a> Deserialize<'de> for Meta<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match deserializer.deserialize_any(AnyValue(MetaMap))? {
            Kind::Map(Some(meta)) => Ok(meta),
            _ => Err(serde::de::Error::custom(
                "_meta must be a well-formed object",
            )),
        }
    }
}

/// A JSON value of any type, read to its end: what it was, with a string kept
/// and an object read by `M`.
enum Kind<'de, T> {
    Null,
    Str(Cow<'de, str>),
    Map(T),
    Other,
}

/// Reads the members of an object.
trait ReadMap<'de> {
    type Value;
    fn read<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error>;
}

/// A value of any type, its object read by `M`, anything else skipped.
struct AnyValue<M>(M);

impl<'de, M: ReadMap<'de>> DeserializeSeed<'de> for AnyValue<M> {
    type Value = Kind<'de, M::Value>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, M: ReadMap<'de>> Visitor<'de> for AnyValue<M> {
    type Value = Kind<'de, M::Value>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Kind::Other)
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Kind::Other)
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Kind::Other)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Kind::Other)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(Kind::Null)
    }
    fn visit_borrowed_str<E: serde::de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
        Ok(Kind::Str(Cow::Borrowed(value)))
    }
    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Kind::Str(Cow::Owned(value.to_owned())))
    }
    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(Kind::Str(Cow::Owned(value)))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Kind::Other)
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.0.read(map).map(Kind::Map)
    }
}

/// An object skipped.
struct Skip;

impl<'de> ReadMap<'de> for Skip {
    type Value = ();
    fn read<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(())
    }
}

/// `params`' members, each of any type, so that the read never fails on them.
struct ParamsMap;

impl<'de> ReadMap<'de> for ParamsMap {
    type Value = ParamsRead<'de>;
    fn read<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut params = Params::default();
        let mut valid = true;
        let (mut meta_seen, mut cursor_seen, mut name_seen, mut uri_seen) =
            (false, false, false, false);
        let mut arguments: Option<&'de RawValue> = None;
        let (mut arguments_seen, mut arguments_twice) = (false, false);
        while let Some(key) = map.next_key_seed(StrSeed)? {
            match &*key {
                "_meta" => {
                    valid &= !std::mem::replace(&mut meta_seen, true);
                    match map.next_value_seed(AnyValue(MetaMap))? {
                        Kind::Null => params.meta = None,
                        Kind::Map(Some(meta)) => params.meta = Some(meta),
                        Kind::Map(None) | Kind::Str(_) | Kind::Other => valid = false,
                    }
                }
                "cursor" => {
                    valid &= !std::mem::replace(&mut cursor_seen, true);
                    params.cursor = !matches!(map.next_value_seed(AnyValue(Skip))?, Kind::Null);
                }
                "name" => {
                    valid &= !std::mem::replace(&mut name_seen, true);
                    params.name = string_member(&mut map, &mut valid)?;
                }
                "uri" => {
                    valid &= !std::mem::replace(&mut uri_seen, true);
                    params.uri = string_member(&mut map, &mut valid)?;
                }
                // Raw, for the bytes of a tool call's arguments; only a call
                // has them, so a list method never reads one.
                "arguments" => {
                    arguments = map.next_value::<Option<&'de RawValue>>()?;
                    arguments_twice |= std::mem::replace(&mut arguments_seen, true);
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(if valid {
            ParamsRead::Object {
                params,
                arguments: arguments.filter(|_| !arguments_twice),
            }
        } else {
            ParamsRead::Invalid
        })
    }
}

/// A member that must be a string, or else makes `params` invalid.
fn string_member<'de, A: MapAccess<'de>>(
    map: &mut A,
    valid: &mut bool,
) -> Result<Option<Cow<'de, str>>, A::Error> {
    Ok(match map.next_value_seed(AnyValue(Skip))? {
        Kind::Str(value) => Some(value),
        Kind::Null | Kind::Map(()) | Kind::Other => {
            *valid = false;
            None
        }
    })
}

/// `_meta`'s members: `None` when one the checks read has the wrong type or is
/// given twice.
struct MetaMap;

impl<'de> ReadMap<'de> for MetaMap {
    type Value = Option<Meta<'de>>;
    fn read<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut meta = Meta::default();
        let mut valid = true;
        let (mut version_seen, mut capabilities_seen) = (false, false);
        while let Some(key) = map.next_key_seed(StrSeed)? {
            match &*key {
                PROTOCOL_VERSION_KEY => {
                    valid &= !std::mem::replace(&mut version_seen, true);
                    meta.protocol_version = string_member(&mut map, &mut valid)?;
                }
                CLIENT_CAPABILITIES_KEY => {
                    valid &= !std::mem::replace(&mut capabilities_seen, true);
                    meta.client_capabilities =
                        matches!(map.next_value_seed(AnyValue(Skip))?, Kind::Map(()));
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(valid.then_some(meta))
    }
}

/// A request id may be a string or a number, never `null` (or anything else).
pub(crate) fn is_valid_id(id: &RawValue) -> bool {
    matches!(id.get().as_bytes().first(), Some(b'"' | b'-' | b'0'..=b'9'))
}

fn present<'de, D>(deserializer: D) -> Result<Option<&'de RawValue>, D::Error>
where
    D: Deserializer<'de>,
{
    <&RawValue>::deserialize(deserializer).map(Some)
}

/// A string, borrowed from the body unless it has escapes, as a seed.
pub(crate) struct StrSeed;

impl<'de> serde::de::DeserializeSeed<'de> for StrSeed {
    type Value = Cow<'de, str>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        string(deserializer).map(Option::unwrap_or_default)
    }
}

/// A string, borrowed from the body unless it has escapes.
fn string<'de, D>(deserializer: D) -> Result<Option<Cow<'de, str>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct StringVisitor;

    impl<'de> Visitor<'de> for StringVisitor {
        type Value = Cow<'de, str>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a string")
        }

        fn visit_borrowed_str<E: serde::de::Error>(
            self,
            value: &'de str,
        ) -> Result<Self::Value, E> {
            Ok(Cow::Borrowed(value))
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Ok(Cow::Owned(value.to_owned()))
        }
    }

    deserializer.deserialize_str(StringVisitor).map(Some)
}

const RESPONSE_PREFIX: &[u8] = br#"{"jsonrpc":"2.0","id":"#;
const RESULT_KEY: &[u8] = br#","result":"#;
const ERROR_KEY: &[u8] = br#","error":"#;
const NULL: &[u8] = b"null";

/// `{"jsonrpc":"2.0","id":<id>,"result":`, in one buffer of exactly its size: the
/// head of a reply whose result and closing `}` follow as their own chunks.
pub(crate) fn result_head(id: &RawValue) -> Vec<u8> {
    let id = id.get().as_bytes();
    let mut out = Vec::with_capacity(RESPONSE_PREFIX.len() + id.len() + RESULT_KEY.len());
    out.extend_from_slice(RESPONSE_PREFIX);
    out.extend_from_slice(id);
    out.extend_from_slice(RESULT_KEY);
    out
}

/// `{"jsonrpc":"2.0","id":<id or null>,"error":{...}}`.
pub(crate) fn error_bytes(id: Option<&RawValue>, error: &RpcError) -> Vec<u8> {
    tracing_util::audit::failure(tracing_util::audit::Failure::JsonRpc);
    let id = id.map_or(NULL, |id| id.get().as_bytes());
    let mut out = Vec::with_capacity(RESPONSE_PREFIX.len() + id.len() + ERROR_KEY.len() + 96);
    out.extend_from_slice(RESPONSE_PREFIX);
    out.extend_from_slice(id);
    out.extend_from_slice(ERROR_KEY);
    serde_json::to_writer(&mut out, error).expect("an error object serializes");
    out.push(b'}');
    out
}
