//! Persisted queries ([ADR 0019](docs/adr/0019-persisted-queries-by-hash.md)):
//! a client sends the SHA-256 of its query text instead of the text, with
//! the automatic persisted queries protocol (`extensions.persistedQuery`,
//! version 1), and registers a text by sending it once with its id.
//!
//! This module holds the protocol's MokeQL side apart from the caches:
//!
//! - [`Digest`]: the 32-byte id, decoded from hex without a `hex` crate;
//! - [`Body`]: the `/graphql` POST body, `RawRequest`'s three fields with
//!   `query` optional, plus `extensions.persistedQuery` (other extension
//!   members are ignored, as they were before);
//! - [`resolve`]: turns a body into the request to run, with its id if any,
//!   or into a [`Rejection`], the protocol's answer;
//! - the constant error bodies of [`Rejection`].
//!
//! The persisted-query store itself (digest to text) and the id-form
//! normalized key live in [`crate::Tier1Caches`] and [`crate::NormalizedKey`].
//!
//! A request with text and no extension is unchanged: [`resolve`] hands its
//! `RawRequest` on as it came, and no id is involved (Paul, #27: clients may
//! always send full text).

use std::fmt;
use std::sync::Arc;

use foldhash::fast::RandomState;
use lang_graphql::ast::common::Name;
use lang_graphql::http::RawRequest;
use moka::sync::Cache;
use serde::Deserialize;
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use sha2::Digest as _;

use crate::{CacheSize, MAX_TEXT_BYTES, VariableValues};

/// The persisted-query store's bound, in weighed bytes (ADR 0019).
pub const STORE_BOUND_BYTES: u64 = 16 * 1024 * 1024;

/// What a store entry costs besides its text and its 32-byte digest: the
/// text's `Arc` header and allocation rounding, and moka's bookkeeping.
/// The `tier1_memory` bench (dhat) measured 276 heap bytes per entry beyond
/// the text with 128-byte texts and 293 with 4 KiB texts, the store filled
/// to its bound; this plus the digest's 32 covers both.
pub const STORE_ENTRY_OVERHEAD_BYTES: u32 = 288;

/// The persisted-query store: digest to text, one more tier 1 cache (ADR
/// 0019, "Bounds and abuse"). moka, bounded by a byte weigher, W-TinyLFU
/// admission, no TTL: a flood of new texts cannot push out the ones in use,
/// and the store never grows past [`STORE_BOUND_BYTES`].
pub struct Store {
    texts: Cache<Digest, Arc<str>, RandomState>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    pub fn new() -> Self {
        Self {
            texts: Cache::builder()
                .max_capacity(STORE_BOUND_BYTES)
                .weigher(|_digest: &Digest, text: &Arc<str>| store_weight(text.len()))
                .build_with_hasher(RandomState::default()),
        }
    }

    /// The text held under `digest`.
    pub fn get(&self, digest: &Digest) -> Option<Arc<str>> {
        self.texts.get(digest)
    }

    /// Whether a text is held under `digest`. Reads no entry, so it does
    /// not count as a use for admission.
    pub fn contains(&self, digest: &Digest) -> bool {
        self.texts.contains_key(digest)
    }

    /// Stores a text under its digest. The caller has checked that the text
    /// hashes to the digest and that its request normalized without error,
    /// so the store holds only checked, valid text. A text above
    /// [`MAX_TEXT_BYTES`] is not admitted, and a digest already held is left
    /// as it is.
    pub fn register(&self, digest: Digest, text: Arc<str>) {
        debug_assert_eq!(digest, Digest::of(&text), "a text under another's id");
        if text.len() > MAX_TEXT_BYTES || self.texts.contains_key(&digest) {
            return;
        }
        self.texts.insert(digest, text);
    }

    /// Applies moka's pending reads and writes now.
    pub fn run_pending_tasks(&self) {
        self.texts.run_pending_tasks();
    }

    /// Entries and weighed bytes, after [`Self::run_pending_tasks`].
    pub fn size(&self) -> CacheSize {
        CacheSize {
            entries: self.texts.entry_count(),
            weighed_bytes: self.texts.weighted_size(),
        }
    }
}

/// A store entry's weight: its text, its digest and the per-entry overhead.
fn store_weight(text_len: usize) -> u32 {
    u32::try_from(text_len)
        .unwrap_or(u32::MAX)
        .saturating_add(32)
        .saturating_add(STORE_ENTRY_OVERHEAD_BYTES)
}

/// The SHA-256 of a query text: a persisted query's id.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    /// The SHA-256 of `text`'s bytes, as the protocol defines the id.
    pub fn of(text: &str) -> Self {
        Self(sha2::Sha256::digest(text.as_bytes()).into())
    }

    /// The digest that `hex` spells, in upper or lower case, or `None` when
    /// it is not 64 hex digits. Such a value can never match a text.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let hex = hex.as_bytes();
        if hex.len() != 64 {
            return None;
        }
        let mut bytes = [0u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(hex.chunks_exact(2)) {
            *byte = (nibble(pair[0])? << 4) | nibble(pair[1])?;
        }
        Some(Self(bytes))
    }

    /// The 32 bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lower-case hex, as clients send it.
    pub fn to_hex(&self) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut hex = String::with_capacity(64);
        for byte in self.0 {
            hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(DIGITS[usize::from(byte & 0xf)]));
        }
        hex
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.to_hex())
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// The body of a `/graphql` POST: `RawRequest`'s fields with `query`
/// optional, and the persisted-query extension.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    pub operation_name: Option<Name>,
    pub query: Option<String>,
    pub variables: Option<VariableValues>,
    #[serde(default)]
    pub extensions: Extensions,
}

/// The `extensions` member of a body. Only `persistedQuery` is read; any
/// other member, and an `extensions` that is not an object, is ignored, as
/// `RawRequest` ignored the whole member.
#[derive(Debug, Default)]
pub struct Extensions {
    pub persisted_query: Option<PersistedQueryExtension>,
}

/// `extensions.persistedQuery`, read leniently: a member of the wrong type
/// is kept as "not version 1" or "no hash", which the protocol answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistedQueryExtension {
    /// Whether `version` is the number 1.
    pub version_1: bool,
    /// `sha256Hash`, when it is a string of 64 hex digits.
    pub sha256_hash: Option<Digest>,
}

/// The id of a request sent as a persisted query, after [`resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Persisted {
    pub digest: Digest,
    /// The request carried its text too, checked against the digest: the
    /// text is in the request's `query`, and the request registers it once
    /// it normalizes. When `false`, the request's `query` is empty: the text
    /// comes from the normalized-query cache or the store.
    pub registers: bool,
}

impl Persisted {
    /// Sent by id alone: the request's `query` is empty.
    pub fn id_only(&self) -> bool {
        !self.registers
    }
}

/// What a body asks for, when the protocol does not answer it at once.
#[derive(Debug)]
pub struct Resolved {
    /// The request to run. Its `query` is the text sent, or empty for a
    /// request sent by id alone.
    pub request: RawRequest,
    /// `None` for a request sent as text without the extension: the text
    /// path of ADR 0015, unchanged.
    pub persisted: Option<Persisted>,
}

/// The protocol's answers that end a request before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// An id the engine does not hold, sent without its text: the client
    /// sends it again with the text.
    NotFound,
    /// The text does not hash to the id sent with it.
    HashMismatch,
    /// `extensions.persistedQuery.version` is not 1.
    UnsupportedVersion,
    /// Neither `query` nor `extensions.persistedQuery`.
    MissingQuery,
}

impl Rejection {
    /// The HTTP status: 200 for "not found", as `/graphql` sends GraphQL
    /// errors with 200; 400 for the protocol's two client errors; 422 for a
    /// body with no query, as a body that failed to decode got before.
    pub fn status(self) -> u16 {
        match self {
            Self::NotFound => 200,
            Self::HashMismatch | Self::UnsupportedVersion => 400,
            Self::MissingQuery => 422,
        }
    }

    /// The `content-type` of [`Self::body`].
    pub fn content_type(self) -> &'static str {
        match self {
            Self::MissingQuery => "text/plain; charset=utf-8",
            _ => "application/json",
        }
    }

    /// The constant body. The first three are the protocol's own wording,
    /// which clients match (`PersistedQueryNotFound` and its code); the
    /// last names the missing field as axum's rejection did.
    pub fn body(self) -> &'static str {
        match self {
            Self::NotFound => {
                r#"{"errors":[{"message":"PersistedQueryNotFound","extensions":{"code":"PERSISTED_QUERY_NOT_FOUND"}}]}"#
            }
            Self::HashMismatch => r#"{"errors":[{"message":"provided sha does not match query"}]}"#,
            Self::UnsupportedVersion => {
                r#"{"errors":[{"message":"Unsupported persisted query version"}]}"#
            }
            Self::MissingQuery => {
                "Failed to deserialize the JSON body into the target type: missing field `query`"
            }
        }
    }
}

/// Turns a decoded body into the request to run, or the protocol's answer,
/// in the order of Apollo's server: the version first, then the id.
///
/// - No extension: the text path, unchanged (or [`Rejection::MissingQuery`]
///   without text).
/// - Id and text: the text's SHA-256 must be the id
///   ([`Rejection::HashMismatch`] if not); the request then runs by id with
///   its text in hand, and registers it.
/// - Id alone: runs by id. A hash that is not 64 hex digits can never be
///   held, so it is [`Rejection::NotFound`] at once.
pub fn resolve(body: Body) -> Result<Resolved, Rejection> {
    let Body {
        operation_name,
        query,
        variables,
        extensions,
    } = body;
    let Some(extension) = extensions.persisted_query else {
        let query = query.ok_or(Rejection::MissingQuery)?;
        return Ok(Resolved {
            request: RawRequest {
                operation_name,
                query,
                variables,
            },
            persisted: None,
        });
    };
    if !extension.version_1 {
        return Err(Rejection::UnsupportedVersion);
    }
    let persisted = match &query {
        Some(text) => {
            let digest = Digest::of(text);
            if extension.sha256_hash != Some(digest) {
                return Err(Rejection::HashMismatch);
            }
            Persisted {
                digest,
                registers: true,
            }
        }
        None => Persisted {
            digest: extension.sha256_hash.ok_or(Rejection::NotFound)?,
            registers: false,
        },
    };
    Ok(Resolved {
        request: RawRequest {
            operation_name,
            query: query.unwrap_or_default(),
            variables,
        },
        persisted: Some(persisted),
    })
}

/// For plugins, which decode the body as a `RawRequest` and so need its
/// text (ADR 0019, "Pre-parse plugins"). A body with the extension is
/// checked as [`resolve`] checks it, before any plugin runs; one sent by id
/// alone is rewritten as the text request the store holds for it, without
/// the extension, so that it then runs as that text.
///
/// - `Ok(None)`: any other body, left as it is (including one that does not
///   decode, which fails later as it did before);
/// - `Ok(Some(bytes))`: the rewritten body;
/// - `Err(rejection)`: the protocol's answer for an id alone that the store
///   does not hold, a text that does not match its id, or a version other
///   than 1.
pub fn text_body_for_plugins(
    body: &[u8],
    caches: Option<&crate::Tier1Caches>,
) -> Result<Option<Vec<u8>>, Rejection> {
    let Ok(body) = serde_json::from_slice::<Body>(body) else {
        return Ok(None);
    };
    if body.extensions.persisted_query.is_none() {
        return Ok(None);
    }
    let Resolved {
        request,
        persisted: Some(persisted),
    } = resolve(body)?
    else {
        return Ok(None);
    };
    if !persisted.id_only() {
        // Checked; it runs as sent.
        return Ok(None);
    }
    let text = caches
        .and_then(|caches| caches.persisted_text(&persisted.digest))
        .ok_or(Rejection::NotFound)?;
    let request = RawRequest {
        query: text.to_string(),
        ..request
    };
    serde_json::to_vec(&request)
        .map(Some)
        .map_err(|_| Rejection::NotFound)
}

impl<'de> Deserialize<'de> for Extensions {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ExtensionsVisitor)
    }
}

/// Accepts any JSON value; only an object's `persistedQuery` is read.
struct ExtensionsVisitor;

impl<'de> Visitor<'de> for ExtensionsVisitor {
    type Value = Extensions;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Extensions, A::Error> {
        let mut persisted_query = None;
        while let Some(key) = map.next_key::<Key>()? {
            if key.0 && persisted_query.is_none() {
                persisted_query = map.next_value::<Option<PersistedQueryExtension>>()?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(Extensions { persisted_query })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Extensions, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Extensions::default())
    }

    fn visit_bool<E>(self, _: bool) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
    fn visit_i64<E>(self, _: i64) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
    fn visit_u64<E>(self, _: u64) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
    fn visit_f64<E>(self, _: f64) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
    fn visit_str<E>(self, _: &str) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
    fn visit_unit<E>(self) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
    fn visit_none<E>(self) -> Result<Extensions, E> {
        Ok(Extensions::default())
    }
}

/// An object key: `true` for `persistedQuery`. Borrowed when it can be.
struct Key(bool);

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = Key;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object key")
            }
            fn visit_str<E>(self, key: &str) -> Result<Key, E> {
                Ok(Key(key == "persistedQuery"))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

impl<'de> Deserialize<'de> for PersistedQueryExtension {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ExtensionVisitor)
    }
}

/// `persistedQuery`: an object's `version` and `sha256Hash`. Any other
/// value is an extension with neither, so "not version 1".
struct ExtensionVisitor;

const NEITHER: PersistedQueryExtension = PersistedQueryExtension {
    version_1: false,
    sha256_hash: None,
};

impl<'de> Visitor<'de> for ExtensionVisitor {
    type Value = PersistedQueryExtension;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PersistedQueryExtension, A::Error> {
        let mut extension = NEITHER;
        while let Some(key) = map.next_key::<ExtensionKey>()? {
            match key {
                ExtensionKey::Version => extension.version_1 = map.next_value::<One>()?.0,
                ExtensionKey::Sha256Hash => {
                    extension.sha256_hash = map.next_value::<HexDigest>()?.0;
                }
                ExtensionKey::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(extension)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PersistedQueryExtension, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(NEITHER)
    }

    fn visit_bool<E>(self, _: bool) -> Result<PersistedQueryExtension, E> {
        Ok(NEITHER)
    }
    fn visit_i64<E>(self, _: i64) -> Result<PersistedQueryExtension, E> {
        Ok(NEITHER)
    }
    fn visit_u64<E>(self, _: u64) -> Result<PersistedQueryExtension, E> {
        Ok(NEITHER)
    }
    fn visit_f64<E>(self, _: f64) -> Result<PersistedQueryExtension, E> {
        Ok(NEITHER)
    }
    fn visit_str<E>(self, _: &str) -> Result<PersistedQueryExtension, E> {
        Ok(NEITHER)
    }
}

enum ExtensionKey {
    Version,
    Sha256Hash,
    Other,
}

impl<'de> Deserialize<'de> for ExtensionKey {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = ExtensionKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object key")
            }
            fn visit_str<E>(self, key: &str) -> Result<ExtensionKey, E> {
                Ok(match key {
                    "version" => ExtensionKey::Version,
                    "sha256Hash" => ExtensionKey::Sha256Hash,
                    _ => ExtensionKey::Other,
                })
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

/// `true` when the value is the number 1 (`1` or `1.0`, as JavaScript's
/// `=== 1` sees it), `false` for anything else.
struct One(bool);

impl<'de> Deserialize<'de> for One {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OneVisitor;
        impl<'de> Visitor<'de> for OneVisitor {
            type Value = One;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E>(self, v: u64) -> Result<One, E> {
                Ok(One(v == 1))
            }
            fn visit_i64<E>(self, v: i64) -> Result<One, E> {
                Ok(One(v == 1))
            }
            #[allow(clippy::float_cmp, reason = "exactly the number 1")]
            fn visit_f64<E>(self, v: f64) -> Result<One, E> {
                Ok(One(v == 1.0))
            }
            fn visit_bool<E>(self, _: bool) -> Result<One, E> {
                Ok(One(false))
            }
            fn visit_str<E>(self, _: &str) -> Result<One, E> {
                Ok(One(false))
            }
            fn visit_unit<E>(self) -> Result<One, E> {
                Ok(One(false))
            }
            fn visit_none<E>(self) -> Result<One, E> {
                Ok(One(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<One, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(One(false))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<One, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(One(false))
            }
        }
        deserializer.deserialize_any(OneVisitor)
    }
}

/// The digest a string of 64 hex digits spells; `None` for anything else.
/// Decoded straight from the body's bytes, with no `String`.
struct HexDigest(Option<Digest>);

impl<'de> Deserialize<'de> for HexDigest {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HexVisitor;
        impl<'de> Visitor<'de> for HexVisitor {
            type Value = HexDigest;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<HexDigest, E> {
                Ok(HexDigest(Digest::from_hex(v)))
            }
            fn visit_u64<E>(self, _: u64) -> Result<HexDigest, E> {
                Ok(HexDigest(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<HexDigest, E> {
                Ok(HexDigest(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<HexDigest, E> {
                Ok(HexDigest(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<HexDigest, E> {
                Ok(HexDigest(None))
            }
            fn visit_unit<E>(self) -> Result<HexDigest, E> {
                Ok(HexDigest(None))
            }
            fn visit_none<E>(self) -> Result<HexDigest, E> {
                Ok(HexDigest(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<HexDigest, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(HexDigest(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<HexDigest, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(HexDigest(None))
            }
        }
        deserializer.deserialize_any(HexVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEXT: &str = "query Q { a }";

    fn body(value: serde_json::Value) -> Body {
        serde_json::from_value(value).expect("the body decodes")
    }

    fn id(text: &str) -> String {
        Digest::of(text).to_hex()
    }

    fn extension(hash: &serde_json::Value) -> serde_json::Value {
        json!({ "persistedQuery": { "version": 1, "sha256Hash": hash } })
    }

    #[test]
    fn the_digest_is_sha256_in_hex_of_either_case() {
        // SHA-256 of the empty string.
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(Digest::of("").to_hex(), empty);
        assert_eq!(Digest::from_hex(empty), Some(Digest::of("")));
        assert_eq!(
            Digest::from_hex(&empty.to_uppercase()),
            Some(Digest::of(""))
        );
        assert_eq!(Digest::from_hex(&empty[1..]), None, "63 digits");
        assert_eq!(Digest::from_hex(&format!("{empty}0")), None, "65 digits");
        assert_eq!(Digest::from_hex(&empty.replace('e', "g")), None, "not hex");
        assert_eq!(Digest::from_hex(&"é".repeat(32)), None, "not ASCII");
    }

    #[test]
    fn a_text_body_without_the_extension_runs_as_text() {
        let resolved = resolve(body(json!({
            "query": TEXT,
            "operationName": "Q",
            "variables": { "a": 1 },
            "extensions": { "other": [1, 2] }
        })))
        .unwrap();
        assert_eq!(resolved.persisted, None);
        assert_eq!(resolved.request.query, TEXT);
        assert_eq!(resolved.request.operation_name.unwrap().as_str(), "Q");
        assert_eq!(resolved.request.variables.unwrap().len(), 1);
    }

    #[test]
    fn extensions_of_any_shape_are_ignored_as_before() {
        for extensions in [
            json!(null),
            json!("x"),
            json!(3),
            json!([{ "persistedQuery": 1 }]),
            json!({ "persistedQuery": null }),
            json!({ "tracing": { "version": 2 } }),
        ] {
            let resolved = resolve(body(json!({ "query": TEXT, "extensions": extensions })));
            assert_eq!(resolved.unwrap().persisted, None, "extensions {extensions}");
        }
    }

    #[test]
    fn an_id_alone_runs_by_id_with_no_text() {
        let resolved = resolve(body(json!({ "extensions": extension(&id(TEXT).into()) }))).unwrap();
        assert_eq!(
            resolved.persisted,
            Some(Persisted {
                digest: Digest::of(TEXT),
                registers: false
            })
        );
        assert!(resolved.persisted.unwrap().id_only());
        assert_eq!(resolved.request.query, "");
    }

    #[test]
    fn an_id_with_its_text_registers() {
        let resolved = resolve(body(
            json!({ "query": TEXT, "extensions": extension(&id(TEXT).to_uppercase().into()) }),
        ))
        .unwrap();
        assert_eq!(
            resolved.persisted,
            Some(Persisted {
                digest: Digest::of(TEXT),
                registers: true
            })
        );
        assert_eq!(resolved.request.query, TEXT);
    }

    #[test]
    fn a_text_that_does_not_hash_to_the_id_is_a_400() {
        for hash in [json!(id("query R { a }")), json!("nothex"), json!(7)] {
            let rejection = resolve(body(
                json!({ "query": TEXT, "extensions": extension(&hash) }),
            ))
            .unwrap_err();
            assert_eq!(rejection, Rejection::HashMismatch, "hash {hash}");
            assert_eq!(rejection.status(), 400);
        }
    }

    #[test]
    fn a_hash_that_is_not_hex_is_an_unknown_id() {
        for hash in [
            json!("nothex"),
            json!(id(TEXT)[1..]),
            json!(null),
            json!({}),
        ] {
            let rejection = resolve(body(json!({ "extensions": extension(&hash) }))).unwrap_err();
            assert_eq!(rejection, Rejection::NotFound, "hash {hash}");
        }
        let rejection = resolve(body(
            json!({ "extensions": { "persistedQuery": { "version": 1 } } }),
        ))
        .unwrap_err();
        assert_eq!(rejection, Rejection::NotFound, "no hash");
    }

    #[test]
    fn only_version_1_is_supported() {
        for version in [json!(2), json!("1"), json!(null), json!(0.5)] {
            let ext = json!({ "persistedQuery": { "version": version, "sha256Hash": id(TEXT) } });
            for query in [None, Some(TEXT)] {
                let rejection =
                    resolve(body(json!({ "query": query, "extensions": ext }))).unwrap_err();
                assert_eq!(rejection, Rejection::UnsupportedVersion, "{version}");
                assert_eq!(rejection.status(), 400);
            }
        }
        for persisted_query in [json!(true), json!("x"), json!([1])] {
            let rejection = resolve(body(
                json!({ "query": TEXT, "extensions": { "persistedQuery": persisted_query } }),
            ))
            .unwrap_err();
            assert_eq!(
                rejection,
                Rejection::UnsupportedVersion,
                "{persisted_query}"
            );
        }
        let one_point_zero =
            json!({ "persistedQuery": { "version": 1.0, "sha256Hash": id(TEXT) } });
        assert!(resolve(body(json!({ "query": TEXT, "extensions": one_point_zero }))).is_ok());
    }

    #[test]
    fn a_body_with_neither_is_a_422_naming_query() {
        let rejection = resolve(body(json!({ "operationName": "Q" }))).unwrap_err();
        assert_eq!(rejection, Rejection::MissingQuery);
        assert_eq!(rejection.status(), 422);
        assert!(rejection.body().contains("missing field `query`"));
    }

    /// ADR 0019's test 3: many times the bound's worth of distinct texts is
    /// registered, and the store's weighed size never passes the bound.
    #[test]
    fn a_flood_of_new_ids_cannot_grow_the_store_past_its_bound() {
        let store = Store::new();
        // 4 KiB texts: about 3,800 fit in 16 MiB; send 4 times the bound.
        let filler = "x".repeat(4096);
        let per_text = 4096 + 40;
        let texts = 4 * STORE_BOUND_BYTES / per_text;
        let mut largest = 0;
        for i in 0..texts {
            let text = format!("query Q{i} {{ a }} # {filler}");
            store.register(Digest::of(&text), Arc::from(text));
            if i % 512 == 0 {
                store.run_pending_tasks();
                largest = largest.max(store.size().weighed_bytes);
            }
        }
        store.run_pending_tasks();
        let size = store.size();
        largest = largest.max(size.weighed_bytes);
        assert!(largest <= STORE_BOUND_BYTES, "{largest} weighed bytes");
        assert!(
            size.weighed_bytes > STORE_BOUND_BYTES / 2,
            "the store should fill: {size:?}"
        );
        assert!(size.entries < texts / 2, "{size:?} of {texts}");
    }

    #[test]
    fn texts_above_the_limit_are_not_stored_and_a_held_id_is_kept() {
        let store = Store::new();
        let long = format!("query {{ a }} # {}", "x".repeat(MAX_TEXT_BYTES));
        store.register(Digest::of(&long), Arc::from(long.as_str()));
        let held: Arc<str> = Arc::from(TEXT);
        store.register(Digest::of(TEXT), Arc::clone(&held));
        store.register(Digest::of(TEXT), Arc::from(TEXT));
        store.run_pending_tasks();
        assert_eq!(store.size().entries, 1);
        assert!(store.get(&Digest::of(&long)).is_none());
        assert!(Arc::ptr_eq(&store.get(&Digest::of(TEXT)).unwrap(), &held));
        assert_eq!(
            store.size().weighed_bytes,
            u64::from(store_weight(TEXT.len()))
        );
    }

    #[test]
    fn plugins_get_text_bodies_untouched_and_bad_ids_answered() {
        let bytes = |v: serde_json::Value| serde_json::to_vec(&v).unwrap();
        // Text, with or without an id, and bodies that do not decode: as they are.
        for body in [
            bytes(json!({ "query": TEXT })),
            bytes(json!({ "query": TEXT, "extensions": extension(&id(TEXT).into()) })),
            b"{ not json".to_vec(),
        ] {
            assert_eq!(text_body_for_plugins(&body, None), Ok(None));
        }
        // An id alone with no store, or not held: not found.
        let by_id = bytes(json!({ "extensions": extension(&id(TEXT).into()) }));
        assert_eq!(
            text_body_for_plugins(&by_id, None),
            Err(Rejection::NotFound)
        );
        let version_2 = bytes(
            json!({ "extensions": { "persistedQuery": { "version": 2, "sha256Hash": id(TEXT) } } }),
        );
        assert_eq!(
            text_body_for_plugins(&version_2, None),
            Err(Rejection::UnsupportedVersion)
        );
        // An id with text: checked before any plugin runs.
        let mismatched =
            bytes(json!({ "query": TEXT, "extensions": extension(&id("{ b }").into()) }));
        assert_eq!(
            text_body_for_plugins(&mismatched, None),
            Err(Rejection::HashMismatch)
        );
        let version_2_with_text = bytes(
            json!({ "query": TEXT, "extensions": { "persistedQuery": { "version": 2, "sha256Hash": id(TEXT) } } }),
        );
        assert_eq!(
            text_body_for_plugins(&version_2_with_text, None),
            Err(Rejection::UnsupportedVersion)
        );
    }

    #[test]
    fn the_not_found_body_is_the_protocols() {
        let body: serde_json::Value = serde_json::from_str(Rejection::NotFound.body()).unwrap();
        assert_eq!(
            body,
            json!({"errors": [{"message": "PersistedQueryNotFound", "extensions": {"code": "PERSISTED_QUERY_NOT_FOUND"}}]})
        );
        assert_eq!(Rejection::NotFound.status(), 200);
        for rejection in [Rejection::HashMismatch, Rejection::UnsupportedVersion] {
            let body: serde_json::Value = serde_json::from_str(rejection.body()).unwrap();
            assert!(body["errors"][0]["message"].is_string());
        }
    }
}
