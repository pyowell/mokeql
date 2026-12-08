//! JSON-RPC 2.0 as MCP 2026-07-28 uses it: the borrowed request envelope, error
//! codes, and the bytes of a response.

use std::borrow::Cow;
use std::fmt;

use serde::de::{Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

/// The one protocol version served (ADR 0016: 2026-07-28 only; dual-era is #94 and #106).
pub(crate) const PROTOCOL_VERSION: &str = "2026-07-28";

/// What `-32022` and `-32601` name as supported.
pub(crate) const SUPPORTED_VERSIONS: &[&str] = &[PROTOCOL_VERSION];

pub(crate) const PARSE_ERROR: i32 = -32700;
pub(crate) const INVALID_REQUEST: i32 = -32600;
pub(crate) const METHOD_NOT_FOUND: i32 = -32601;
pub(crate) const INVALID_PARAMS: i32 = -32602;
pub(crate) const INTERNAL_ERROR: i32 = -32603;
/// A required MCP header is missing, malformed, or does not match the body.
pub(crate) const HEADER_MISMATCH: i32 = -32020;
/// `MCP-Protocol-Version` names a version this server does not serve.
pub(crate) const UNSUPPORTED_PROTOCOL_VERSION: i32 = -32022;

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

/// The request envelope, read from the body without building a `Value`.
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
    #[serde(default, borrow)]
    pub params: Option<&'a RawValue>,
}

/// The parts of `params` the protocol checks read. Every other member (a tool's
/// `arguments`, for one) is skipped here.
#[derive(Deserialize, Default)]
pub(crate) struct Params<'a> {
    #[serde(rename = "_meta", default, borrow)]
    pub meta: Option<Meta<'a>>,
    #[serde(default, borrow)]
    pub cursor: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "string")]
    pub name: Option<Cow<'a, str>>,
    #[serde(default, borrow, deserialize_with = "string")]
    pub uri: Option<Cow<'a, str>>,
}

/// The per-request `_meta` fields 2026-07-28 requires.
#[derive(Deserialize, Default)]
pub(crate) struct Meta<'a> {
    #[serde(
        rename = "io.modelcontextprotocol/protocolVersion",
        default,
        borrow,
        deserialize_with = "string"
    )]
    pub protocol_version: Option<Cow<'a, str>>,
    #[serde(rename = "io.modelcontextprotocol/clientCapabilities", default, borrow)]
    pub client_capabilities: Option<&'a RawValue>,
}

/// A request id may be a string or a number, never `null` (or anything else).
pub(crate) fn is_valid_id(id: &RawValue) -> bool {
    matches!(id.get().as_bytes().first(), Some(b'"' | b'-' | b'0'..=b'9'))
}

/// Whether a raw JSON value is an object.
pub(crate) fn is_object(value: &RawValue) -> bool {
    value.get().as_bytes().first() == Some(&b'{')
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
    let id = id.map_or(NULL, |id| id.get().as_bytes());
    let mut out = Vec::with_capacity(RESPONSE_PREFIX.len() + id.len() + ERROR_KEY.len() + 96);
    out.extend_from_slice(RESPONSE_PREFIX);
    out.extend_from_slice(id);
    out.extend_from_slice(ERROR_KEY);
    serde_json::to_writer(&mut out, error).expect("an error object serializes");
    out.push(b'}');
    out
}
