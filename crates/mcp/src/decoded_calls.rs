//! The tier 1 decoded-call cache: a tool call's argument bytes to what they
//! decode to (#142,
//! `docs/adr/0021-decoded-call-cache-for-mcp-tool-calls.md`).
//!
//! It is the MCP side of ADR 0015's normalized-query cache and follows its
//! rules. The decode is a pure function of the role's compiled tool and the
//! argument bytes. It reads no session variable, no header and nothing of the
//! request besides them (`decode.rs`). So the key is the role, the tool and
//! the argument bytes, and two sessions of one role share entries.
//!
//! - **Exact keys.** A key holds the inputs themselves: the role's index in
//!   the catalog, the tool's index in the role's catalog, then the argument
//!   bytes as received. A collision can cost a lookup, never a wrong entry.
//!   Arguments that are equal but written differently (other key order, other
//!   spacing) cost a miss.
//! - **Errors are never cached**: only a call that decoded is inserted.
//! - **Only the per-model tools are cached** (`query_<model>`,
//!   `get_<model>_by_<key>`, `aggregate_<model>`). Commands are not, as ADR
//!   0015 leaves the `Command` variant out of its plan cache, and neither are
//!   compact mode's tools: `list_models` and `describe_model` answer from
//!   prebuilt bytes, and `query` and `call_command` decode uncached.
//! - **One cache per metadata version**: it belongs to the [`Catalog`], which
//!   the engine builds with its state, so a new version starts empty.
//! - **Bounded by a byte weigher** ([`BOUND_BYTES`]) that reads only the key's
//!   length and the tool's tables, never the value; moka's W-TinyLFU
//!   eviction, no TTL, and a plain `get`, then `insert` on a miss: two
//!   concurrent misses both compute the same pure value.
//! - **Off in the `tier1-cache/off` build** ([`tier1_cache::ENABLED`]), with
//!   the other tier 1 caches: every call decodes uncached.
//!
//! moka is used in this file only, outside `tier1-cache`, whose cache types
//! hold GraphQL operations; ADR 0021 records the choice.
//!
//! [`Catalog`]: crate::Catalog

use std::fmt;
use std::sync::Arc;

use foldhash::fast::RandomState;
use moka::sync::Cache;

use crate::decode::{Decoded, ToolError};
use crate::tools::{CompiledTool, ModelTool};

/// The cache's bound, in weighed bytes, for the whole catalog.
pub(crate) const BOUND_BYTES: u64 = 32 * 1024 * 1024;

/// Arguments longer than this are neither looked up nor admitted (ADR
/// 0015's limit on query text).
pub(crate) const MAX_ARGUMENT_BYTES: usize = 256 * 1024;

/// Room in the cache's table from the start, so that the first entries do
/// not grow it.
const INITIAL_ENTRIES: usize = 256;

/// The role's and the tool's index, before the argument bytes of a key.
#[doc(hidden)]
pub const KEY_PREFIX_BYTES: usize = 8;

/// An entry's weight is a fixed part, a part per byte of key and a part per
/// field the tool can select (its model's fields and every include's, or for
/// `aggregate_<model>` each aggregate it offers): what a call with no
/// `fields` selects. Measured by `tests/decoded_call_weight.rs`, which
/// checks that the weight is at least the heap bytes an entry adds.
pub(crate) const FIXED_BYTES: u32 = 1024;
pub(crate) const BYTES_PER_KEY_BYTE: u32 = 24;
pub(crate) const BYTES_PER_FIELD: u32 = 384;

/// A decoded-call cache entry, with its weight worked out at insert.
#[derive(Clone)]
struct Entry {
    call: Arc<Decoded>,
    weight: u32,
}

/// The catalog's decoded-call cache, which every role's [`DecodedCalls`]
/// shares. `None` in the `tier1-cache/off` build.
pub(crate) struct CallCache(Option<Cache<Vec<u8>, Entry, RandomState>>);

impl CallCache {
    pub(crate) fn new() -> Self {
        Self(tier1_cache::ENABLED.then(|| {
            Cache::builder()
                .max_capacity(BOUND_BYTES)
                .weigher(|_key: &Vec<u8>, entry: &Entry| entry.weight)
                .initial_capacity(INITIAL_ENTRIES)
                .build_with_hasher(RandomState::default())
        }))
    }

    /// The handle of the role at `role` in the catalog.
    pub(crate) fn for_role(&self, role: u32) -> DecodedCalls {
        DecodedCalls {
            cache: self.0.clone(),
            role,
        }
    }
}

/// One role's handle on the catalog's decoded-call cache.
#[derive(Clone)]
pub(crate) struct DecodedCalls {
    /// `None` in the `tier1-cache/off` build, and for the unknown role.
    cache: Option<Cache<Vec<u8>, Entry, RandomState>>,
    role: u32,
}

impl fmt::Debug for DecodedCalls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedCalls")
            .field("cached", &self.cache.is_some())
            .field("role", &self.role)
            .finish()
    }
}

impl DecodedCalls {
    /// A handle that never caches: every call decodes.
    pub(crate) fn uncached() -> Self {
        Self {
            cache: None,
            role: 0,
        }
    }

    /// The call of `tool` (at `index` in the role's tools) with these
    /// `arguments`: from the cache, or decoded and then admitted.
    pub(crate) fn decode(
        &self,
        index: usize,
        tool: &CompiledTool,
        arguments: &[u8],
    ) -> Result<Arc<Decoded>, ToolError> {
        let Some(cache) = self.cache.as_ref().filter(|_| {
            matches!(
                tool,
                CompiledTool::Query(_) | CompiledTool::GetByKey(..) | CompiledTool::Aggregate(_)
            ) && arguments.len() <= MAX_ARGUMENT_BYTES
        }) else {
            return tool.decode(arguments).map(Arc::new);
        };
        let key = key(self.role, index, arguments);
        if let Some(entry) = cache.get(&key) {
            return Ok(entry.call);
        }
        let call = Arc::new(tool.decode(arguments)?);
        let weight = weight(key.len(), tool);
        cache.insert(
            key,
            Entry {
                call: call.clone(),
                weight,
            },
        );
        Ok(call)
    }

    /// The entries in the catalog's cache, its pending inserts and evictions
    /// done first: for tests.
    pub(crate) fn entry_count(&self) -> u64 {
        self.cache.as_ref().map_or(0, |cache| {
            cache.run_pending_tasks();
            cache.entry_count()
        })
    }
}

/// The role's index and the tool's, 4 bytes each, then the argument bytes.
fn key(role: u32, index: usize, arguments: &[u8]) -> Vec<u8> {
    let index = u32::try_from(index).unwrap_or(u32::MAX);
    let mut key = Vec::with_capacity(KEY_PREFIX_BYTES + arguments.len());
    #[cfg(test)]
    let (role, index) = weakened::apply(role, index);
    key.extend_from_slice(&role.to_le_bytes());
    key.extend_from_slice(&index.to_le_bytes());
    key.extend_from_slice(arguments);
    key
}

/// An entry's weight, from its key's length and the fields its tool can
/// select. It never walks the decoded call.
pub(crate) fn weight(key_len: usize, tool: &CompiledTool) -> u32 {
    let key_len = u32::try_from(key_len).unwrap_or(u32::MAX);
    let fields = u32::try_from(selectable_fields(tool)).unwrap_or(u32::MAX);
    FIXED_BYTES
        .saturating_add(key_len.saturating_mul(BYTES_PER_KEY_BYTE))
        .saturating_add(fields.saturating_mul(BYTES_PER_FIELD))
}

/// What a call of `tool` selects at most when it names no `fields`.
fn selectable_fields(tool: &CompiledTool) -> usize {
    fn model(tool: &ModelTool) -> usize {
        tool.tables.fields.0.len()
            + tool
                .includes
                .0
                .values()
                .map(|include| include.tables.fields.0.len())
                .sum::<usize>()
    }
    match tool {
        CompiledTool::Query(tool) | CompiledTool::GetByKey(tool, _) => model(tool),
        CompiledTool::Aggregate(tool) => {
            model(&tool.model)
                + tool
                    .functions
                    .fields
                    .iter()
                    .map(|field| field.functions.len() + 1)
                    .sum::<usize>()
        }
        // Never cached.
        CompiledTool::Command(_)
        | CompiledTool::ListModels(_)
        | CompiledTool::DescribeModel(_)
        | CompiledTool::CompactQuery(_)
        | CompiledTool::CallCommand(_) => 0,
    }
}

/// The weight the cache gives the entry of a call of `role`'s tool `tool`
/// with `arguments`: open for the test that checks it against the heap bytes
/// an entry adds (`tests/decoded_call_weight.rs`). Not part of the engine's
/// interface.
#[doc(hidden)]
pub fn decoded_call_weight(
    catalog: &crate::Catalog,
    role: &open_dds::permissions::Role,
    tool: &str,
    arguments: &[u8],
) -> Option<u32> {
    let tool = catalog.role(role).tools.get(tool)?;
    Some(weight(KEY_PREFIX_BYTES + arguments.len(), tool))
}

/// The entries in `catalog`'s decoded-call cache, its pending inserts and
/// evictions done first: open for `tests/decoded_call_weight.rs`, which
/// measures the bytes they hold. Not part of the engine's interface.
#[doc(hidden)]
pub fn decoded_call_entries(catalog: &crate::Catalog, role: &open_dds::permissions::Role) -> u64 {
    catalog.role(role).calls.entry_count()
}

/// A key builder that drops one of its parts, for the test that proves the
/// key-sharing test can catch a leak (ADR 0015, "The test can catch a leak").
#[cfg(test)]
pub(crate) mod weakened {
    use std::cell::Cell;

    /// Which part of the key to drop.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Drop {
        Role,
        Tool,
    }

    thread_local! {
        static DROP: Cell<Option<Drop>> = const { Cell::new(None) };
    }

    /// Runs `f` with keys that leave out `part`.
    pub(crate) fn with<R>(part: Drop, f: impl FnOnce() -> R) -> R {
        DROP.with(|drop| drop.set(Some(part)));
        let result = f();
        DROP.with(|drop| drop.set(None));
        result
    }

    pub(super) fn apply(role: u32, index: u32) -> (u32, u32) {
        match DROP.with(Cell::get) {
            None => (role, index),
            Some(Drop::Role) => (0, index),
            Some(Drop::Tool) => (role, 0),
        }
    }
}
