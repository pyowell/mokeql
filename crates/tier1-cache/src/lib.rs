//! The tier 1 normalized-query cache of
//! [ADR 0015](docs/adr/0015-tier-1-caches.md).
//!
//! The key is the role, the operation name, the query text and the GraphQL
//! variable values, in the exact encoding of [`key`]; the value is the
//! normalized `Operation`. Normalization reads nothing else of the session
//! or the request, so two sessions of one role share entries.
//!
//! Keys hold the inputs themselves, never a hash of them, so a collision
//! can cost a miss but never return a wrong entry. Errors are never cached:
//! only a successful normalization is inserted.
//!
//! The ADR's parse cache is not built here: it failed the ADR's keep rule
//! (its miss cost 13 % of parsing; `docs/adr/0015/as-built/85-parse-and-normalized-query-caches.md`).
//!
//! One [`Tier1Caches`] belongs to one metadata version: the engine builds
//! it beside the schema (`build_state`), so a new version starts with new,
//! empty caches, and no key holds a version.
//!
//! The cache is moka's (`sync` only), bounded by a byte weigher, with
//! W-TinyLFU eviction and no TTL, and is used with a plain `get` and then
//! `insert`: two concurrent misses both compute the same pure value. The
//! moka types stay private to this crate.
//!
//! It hashes keys with foldhash's `RandomState`, randomly seeded per cache,
//! rather than moka's default SipHash, which took a quarter of a miss's
//! instructions (`iai_tier1`). Keys are compared byte for byte, so the hash
//! decides only where an entry is looked for: a collision costs a lookup,
//! never a wrong entry.
//!
//! The `off` feature builds the off variant of the benchmarks:
//! [`Tier1Caches::for_schema`] returns `None`, and every request takes the
//! uncached path.
//!
//! Persisted queries ([ADR 0019](docs/adr/0019-persisted-queries-by-hash.md))
//! add the persisted-query store, digest to text, and a second form of the
//! normalized key, with the 32-byte digest in place of the text
//! ([`NormalizedKey::for_id`]). The protocol's decoding is in [`persisted`].

pub mod key;
pub mod persisted;

use std::sync::Arc;

use foldhash::fast::RandomState;
use graphql_schema::GDS;
use lang_graphql::normalized_ast::Operation;
use lang_graphql::schema::Schema;
use moka::sync::Cache;

use key::{KeyError, KeyWriter};
use persisted::{Digest, Store};

pub use lang_graphql::http::VariableValues;

/// Whether this build caches (`false` with the `off` feature).
pub const ENABLED: bool = !cfg!(feature = "off");

/// The normalized-query cache's bound, in weighed bytes.
pub const NORMALIZED_BOUND_BYTES: u64 = 32 * 1024 * 1024;

/// Query text longer than this is neither looked up nor admitted.
pub const MAX_TEXT_BYTES: usize = 256 * 1024;

/// The entries the cache's table has room for from the start, so that it
/// does not grow, a copy of every entry, while the first ones come in.
const INITIAL_ENTRIES: usize = 1024;

/// Heap bytes of a normalized operation per byte of query text, measured
/// with dhat by the `tier1_memory` bench over the queries of
/// `crates/engine/tests/**/request.gql` that normalize and those of
/// `engine/benches/execute.rs` (the aggregate ratio, 48.5, rounded up). The
/// weigher multiplies the text's length by it, so it never walks the value.
pub const NORMALIZED_BYTES_PER_TEXT_BYTE: u32 = 49;

/// A normalized operation, borrowing the schema the cache was built for.
pub type CachedOperation = Arc<Operation<'static, GDS>>;

/// The tier 1 caches of one metadata version: the normalized-query cache
/// and the persisted-query store.
pub struct Tier1Caches {
    schema: &'static Schema<GDS>,
    normalized: Cache<Vec<u8>, Normalized, RandomState>,
    persisted: Store,
}

/// A normalized-query cache entry, with its weight worked out at insert.
#[derive(Clone)]
struct Normalized {
    operation: CachedOperation,
    /// An id-form entry's text, shared with the store, so that a hit has it
    /// for the request's span with no copy and no store read. `None` in a
    /// text-form entry, whose request carries its text.
    text: Option<Arc<str>>,
    weight: u32,
}

/// A normalized-query cache key: the role, the operation name, the query
/// text and the variable values, tagged and length-prefixed ([`key`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedKey {
    // A `Vec`, not a boxed slice: shrinking it to one would reallocate.
    bytes: Vec<u8>,
    text_len: usize,
}

impl NormalizedKey {
    /// The key of one request, or `None` when its text is above
    /// [`MAX_TEXT_BYTES`] or a variable value cannot be encoded: such a
    /// request is neither looked up nor admitted.
    ///
    /// No variables and an empty map get the same key: normalization sees
    /// an empty map either way.
    pub fn new(
        role: &str,
        operation_name: Option<&str>,
        text: &str,
        variables: Option<&VariableValues>,
    ) -> Option<Self> {
        if text.len() > MAX_TEXT_BYTES {
            return None;
        }
        Self::encode(role, operation_name, text, variables).ok()
    }

    fn encode(
        role: &str,
        operation_name: Option<&str>,
        text: &str,
        variables: Option<&VariableValues>,
    ) -> Result<Self, KeyError> {
        let mut writer = KeyWriter::with_capacity(role.len() + text.len() + 64);
        writer.write_str(role);
        writer.write_option_str(operation_name);
        writer.write_str(text);
        // Written out here rather than through `write_variables`: this is on
        // every text request's path, and the instruction-count gate holds it.
        match variables {
            None => writer.write_map(0, std::iter::empty::<(&str, &serde_json::Value)>())?,
            Some(variables) => writer.write_map(
                variables.len(),
                variables.iter().map(|(name, value)| (name.as_str(), value)),
            )?,
        }
        Ok(Self {
            bytes: writer.finish(),
            text_len: text.len(),
        })
    }

    /// The id-form key of a persisted query (ADR 0019): the role, the
    /// operation name, the digest in place of the text, and the variable
    /// values. The digest is a byte string, whose tag differs from the
    /// text's, so an id-form key never equals a text-form key. `None` when
    /// a variable value cannot be encoded.
    ///
    /// The text's length is not part of it: an id-form entry's weight takes
    /// it from the text at insert ([`Tier1Caches::insert_id_operation`]).
    pub fn for_id(
        role: &str,
        operation_name: Option<&str>,
        digest: &Digest,
        variables: Option<&VariableValues>,
    ) -> Option<Self> {
        let mut writer = KeyWriter::with_capacity(role.len() + 32 + 64);
        writer.write_str(role);
        writer.write_option_str(operation_name);
        writer.write_bytes(digest.as_bytes());
        write_variables(&mut writer, variables).ok()?;
        Some(Self {
            bytes: writer.finish(),
            text_len: 0,
        })
    }

    /// The encoded bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Tier1Caches {
    /// The caches of the metadata version whose schema this is, or `None`
    /// in the `off` build.
    ///
    /// A cached operation borrows the schema it was normalized against, and
    /// moka needs `'static` values, so this leaks one clone of the schema's
    /// `Arc` (ADR 0015, "A new metadata version starts empty caches"). That
    /// frees nothing early and keeps the schema until the process exits,
    /// which it does anyway while metadata is loaded once at startup.
    pub fn for_schema(schema: &Arc<Schema<GDS>>) -> Option<Self> {
        if !ENABLED {
            return None;
        }
        let schema: &'static Arc<Schema<GDS>> = Box::leak(Box::new(Arc::clone(schema)));
        Some(Self::new(schema))
    }

    /// Empty caches for a schema that already lives for the whole process.
    pub fn new(schema: &'static Schema<GDS>) -> Self {
        let normalized = Cache::builder()
            .max_capacity(NORMALIZED_BOUND_BYTES)
            .initial_capacity(INITIAL_ENTRIES)
            .weigher(|_key: &Vec<u8>, entry: &Normalized| entry.weight)
            .build_with_hasher(RandomState::default());
        let persisted = Store::new();
        Self {
            schema,
            normalized,
            persisted,
        }
    }

    /// The schema every cached operation was normalized against. A miss must
    /// normalize against it too.
    pub fn schema(&self) -> &'static Schema<GDS> {
        self.schema
    }

    /// The normalized operation of this key, if cached.
    pub fn get_operation(&self, key: &NormalizedKey) -> Option<CachedOperation> {
        self.normalized
            .get(key.as_bytes())
            .map(|entry| entry.operation)
    }

    /// Caches a normalized operation.
    pub fn insert_operation(&self, key: NormalizedKey, operation: CachedOperation) {
        let weight = weight(
            key.bytes.len(),
            key.text_len,
            NORMALIZED_BYTES_PER_TEXT_BYTE,
        );
        self.normalized.insert(
            key.bytes,
            Normalized {
                operation,
                text: None,
                weight,
            },
        );
    }

    /// The normalized operation of an id-form key ([`NormalizedKey::for_id`])
    /// and its text, if cached. A hit reads nothing else, not the store.
    pub fn get_id_operation(&self, key: &NormalizedKey) -> Option<(CachedOperation, Arc<str>)> {
        let entry = self.normalized.get(key.as_bytes())?;
        Some((entry.operation, entry.text?))
    }

    /// Caches the normalized operation of an id-form key with its text,
    /// which hashes to the key's digest. Weighed as a text-form entry of the
    /// same text is. A text above [`MAX_TEXT_BYTES`] is not admitted.
    pub fn insert_id_operation(
        &self,
        key: NormalizedKey,
        operation: CachedOperation,
        text: Arc<str>,
    ) {
        if text.len() > MAX_TEXT_BYTES {
            return;
        }
        let weight = weight(key.bytes.len(), text.len(), NORMALIZED_BYTES_PER_TEXT_BYTE);
        self.normalized.insert(
            key.bytes,
            Normalized {
                operation,
                text: Some(text),
                weight,
            },
        );
    }

    /// The text the store holds under `digest`, for a request sent by id
    /// alone whose normalized entry missed.
    pub fn persisted_text(&self, digest: &Digest) -> Option<Arc<str>> {
        self.persisted.get(digest)
    }

    /// Whether the store holds a text under `digest`. Reads no entry.
    pub fn is_registered(&self, digest: &Digest) -> bool {
        self.persisted.contains(digest)
    }

    /// Stores a text under its digest. The caller has checked that the text
    /// hashes to the digest and that its request normalized without error
    /// (ADR 0019), so the store holds only checked, valid text. A text above
    /// [`MAX_TEXT_BYTES`] is not admitted, and a digest already held is left
    /// as it is.
    pub fn register(&self, digest: Digest, text: Arc<str>) {
        self.persisted.register(digest, text);
    }

    /// Applies the normalized-query cache's pending reads and writes now, so
    /// that its size below is up to date. moka otherwise does this on its
    /// callers' threads.
    pub fn run_pending_tasks(&self) {
        self.normalized.run_pending_tasks();
    }

    /// The persisted-query store's size: entries and weighed bytes, after
    /// applying its pending reads and writes.
    pub fn persisted_size(&self) -> CacheSize {
        self.persisted.run_pending_tasks();
        self.persisted.size()
    }

    /// The normalized-query cache's size: entries and weighed bytes.
    pub fn normalized_size(&self) -> CacheSize {
        CacheSize {
            entries: self.normalized.entry_count(),
            weighed_bytes: self.normalized.weighted_size(),
        }
    }
}

/// How full a cache is, after [`Tier1Caches::run_pending_tasks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheSize {
    pub entries: u64,
    pub weighed_bytes: u64,
}

/// The variable values of an id-form key, as a map, as
/// [`NormalizedKey::new`] writes them. No variables and an empty map write
/// the same bytes: normalization sees an empty map either way.
fn write_variables(
    writer: &mut KeyWriter,
    variables: Option<&VariableValues>,
) -> Result<(), KeyError> {
    match variables {
        None => writer.write_map(0, std::iter::empty::<(&str, &serde_json::Value)>()),
        Some(variables) => writer.write_map(
            variables.len(),
            variables.iter().map(|(name, value)| (name.as_str(), value)),
        ),
    }
}

/// An entry's weight: its key's bytes plus the estimated heap size of its
/// value, the text's length times a measured ratio.
fn weight(key_bytes: usize, text_len: usize, ratio: u32) -> u32 {
    let value_bytes = (text_len as u64).saturating_mul(u64::from(ratio));
    u32::try_from((key_bytes as u64).saturating_add(value_bytes)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn variables(pairs: &[(&str, serde_json::Value)]) -> VariableValues {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    lang_graphql::ast::common::Name::new(name).unwrap(),
                    value.clone(),
                )
            })
            .collect()
    }

    const TEXT: &str = "query Q($id: Int!) { AuthorByID(author_id: $id) { author_id } }";

    fn key(
        role: &str,
        name: Option<&str>,
        text: &str,
        vars: Option<&VariableValues>,
    ) -> NormalizedKey {
        NormalizedKey::new(role, name, text, vars).expect("a key")
    }

    #[test]
    fn every_input_is_in_the_normalized_key() {
        let one = variables(&[("id", json!(1))]);
        let two = variables(&[("id", json!(2))]);
        let base = key("user", Some("Q"), TEXT, Some(&one));
        assert_eq!(base, key("user", Some("Q"), TEXT, Some(&one)));
        assert_ne!(base, key("admin", Some("Q"), TEXT, Some(&one)), "role");
        assert_ne!(base, key("user", None, TEXT, Some(&one)), "operation name");
        assert_ne!(
            base,
            key("user", Some("Q"), &TEXT.replace("Q(", "R("), Some(&one)),
            "text"
        );
        assert_ne!(
            base,
            key("user", Some("Q"), TEXT, Some(&two)),
            "variable value"
        );
        assert_ne!(base, key("user", Some("Q"), TEXT, None), "variables");
    }

    #[test]
    fn no_variables_and_an_empty_map_share_a_key() {
        assert_eq!(
            key("user", None, TEXT, None),
            key("user", None, TEXT, Some(&VariableValues::new()))
        );
    }

    #[test]
    fn a_role_cannot_run_into_the_text() {
        // Without length prefixes these would be the same bytes.
        assert_ne!(key("ab", None, "c", None), key("a", None, "bc", None));
    }

    #[test]
    fn text_above_the_limit_gets_no_key() {
        let long = format!("{TEXT}{}", " ".repeat(MAX_TEXT_BYTES));
        assert!(NormalizedKey::new("user", None, &long, None).is_none());
        assert!(NormalizedKey::new("user", None, &long[..MAX_TEXT_BYTES], None).is_some());
    }

    #[test]
    fn every_input_is_in_the_id_form_key() {
        let id = |role: &str, name: Option<&str>, text: &str, vars: Option<&VariableValues>| {
            NormalizedKey::for_id(role, name, &Digest::of(text), vars).expect("a key")
        };
        let one = variables(&[("id", json!(1))]);
        let two = variables(&[("id", json!(2))]);
        let base = id("user", Some("Q"), TEXT, Some(&one));
        assert_eq!(base, id("user", Some("Q"), TEXT, Some(&one)));
        assert_ne!(base, id("admin", Some("Q"), TEXT, Some(&one)), "role");
        assert_ne!(base, id("user", None, TEXT, Some(&one)), "operation name");
        assert_ne!(
            base,
            id("user", Some("Q"), &TEXT.replace("Q(", "R("), Some(&one)),
            "digest"
        );
        assert_ne!(
            base,
            id("user", Some("Q"), TEXT, Some(&two)),
            "variable value"
        );
        assert_eq!(
            id("user", None, TEXT, None),
            id("user", None, TEXT, Some(&VariableValues::new()))
        );
    }

    #[test]
    fn an_id_form_key_never_equals_a_text_form_key() {
        // Not the text's key, nor that of a text spelling the digest: the
        // digest is a byte string, under a tag of its own.
        let digest = Digest::of(TEXT);
        let by_id = NormalizedKey::for_id("user", None, &digest, None).unwrap();
        assert_ne!(by_id, key("user", None, TEXT, None));
        assert_ne!(by_id, key("user", None, &digest.to_hex(), None));
    }

    #[test]
    fn weights_add_the_key_to_the_estimated_value() {
        assert_eq!(weight(10, 4, 3), 22);
        assert_eq!(weight(usize::MAX, usize::MAX, u32::MAX), u32::MAX);
    }
}
