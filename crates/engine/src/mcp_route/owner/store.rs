//! Single-node working sets for the opt-in HTTP route (ADR 0029).

use super::super::auth_core::{Session, SessionVariableValue};
use super::Credential;
use execute::ndc::client::leases;
use futures_util::{StreamExt, stream::FuturesUnordered};
use mokeql_metadata::entitlements::Source;
use serde_json::Value;
use std::sync::{Arc, Mutex, Weak};
use tokio::{sync::watch, time::Instant};

const SLOT_OVERHEAD: usize = 4096;
pub(super) const IDLE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

// Only a coordinated reload can fence changes to file grants. Today's
// model and API providers have no before-change signal (ADR 0029).
fn eligible(source: Option<&Source>) -> bool {
    matches!(source, None | Some(Source::File { .. }))
}

pub(super) mod cursor;
mod temp;
#[cfg(test)]
mod tests;
use temp::Held;

#[derive(PartialEq, Eq)]
pub(crate) struct Limits {
    pub set_rows: usize,
    pub set_bytes: usize,
    pub memory_threshold: usize,
    pub max_leases: usize,
    pub principal_sets: usize,
    pub principal_rows: usize,
    pub principal_bytes: usize,
    pub node_bytes: usize,
}

impl Limits {
    fn sort_bytes(&self) -> usize {
        self.node_bytes / 16
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Unavailable,
    NotFound,
    Quota,
    TooLarge,
    TempUnsupported,
    Capacity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Generation {
    node: u64,
    metadata: u64,
    epoch: u64,
    incarnation: u128,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Handle([u8; 32]);

/// Delivery holds a page reservation until the last byte is released.
pub(crate) struct Page {
    bytes: Vec<u8>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Page {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Page {
    /// Keep a reader's reservation charged through the HTTP body lifetime.
    pub(super) fn deliver(mut self, encoded: Vec<u8>) -> axum::body::Bytes {
        self.bytes = encoded;
        axum::body::Bytes::from_owner(self)
    }
}

pub(crate) struct Store {
    leases: Arc<tokio::sync::Semaphore>,
    staging: Arc<tokio::sync::Semaphore>,
    pages: Arc<tokio::sync::Semaphore>,
    pub(super) sources: Arc<tokio::sync::Semaphore>,
    state: Arc<Mutex<State>>,
    changed: watch::Sender<()>,
    pub(super) limits: Limits,
    max_sets: usize,
    key: [u8; 32],
}

/// Keyed by random handle. Live and staging entries share the node's fixed
/// slot budget and one generation, so a reload cannot double the allocation.
struct State {
    current: Option<Generation>,
    slots: Vec<Entry>,
}

struct Entry {
    handle: Handle,
    owner: Credential,
    session: blake3::Hash,
    lease: Option<Held>,
    // The entry owns the only sender. Retirement cancels outstanding I/O.
    retirement: watch::Sender<()>,
    bytes: Vec<u8>,
    len: usize,
    rows: usize,
    // Unpublished reservations have no idle deadline.
    idle: Option<Instant>,
    page_size: usize,
    tags: Arc<[String]>,
}

pub(crate) struct Create<'a> {
    store: &'a Store,
    source: Option<leases::Qualified>,
    generation: Generation,
    handle: Handle,
}

#[derive(Default)]
struct Usage {
    sets: usize,
    rows: usize,
    bytes: usize,
}

fn usage(slots: &[Entry], owner: &Credential) -> Usage {
    let mut used = Usage::default();
    for entry in slots
        .iter()
        .filter(|entry| entry.owner.principal() == owner.principal())
    {
        used.sets += 1;
        used.rows += entry.rows;
        used.bytes += entry.len;
    }
    used
}

enum Append {
    Stored,
    Spill,
}

impl Entry {
    fn append_memory(
        &mut self,
        row: &(impl serde::Serialize + ?Sized),
        used: &Usage,
        limits: &Limits,
    ) -> Result<Append, Error> {
        if self.rows == limits.set_rows {
            return Err(Error::TooLarge);
        }
        if used.rows == limits.principal_rows {
            return Err(Error::Quota);
        }
        if self.lease.is_some() {
            return Ok(Append::Spill);
        }
        let limit = self
            .bytes
            .len()
            .min(self.len.saturating_add(limits.principal_bytes - used.bytes));
        let overflow = if limit == limits.set_bytes {
            Err(Error::TooLarge)
        } else if limit == limits.memory_threshold {
            Ok(Append::Spill)
        } else {
            Err(Error::Quota)
        };
        // Overwrite the closing bracket but leave room to put it back.
        let mut free = &mut self.bytes[self.len - 1..limit - 1];
        if self.rows > 0 {
            let Some((comma, rest)) = free.split_first_mut() else {
                return overflow;
            };
            *comma = b',';
            free = rest;
        }
        if serde_json::to_writer(&mut free, row).is_err() {
            return overflow;
        }
        self.len = limit - free.len();
        self.bytes[self.len - 1] = b']';
        self.rows += 1;
        Ok(Append::Stored)
    }
}

impl State {
    fn retire_ended(&mut self) {
        self.slots.retain(|entry| {
            entry.idle.is_none_or(|at| Instant::now() < at)
                && entry.lease.as_ref().is_none_or(Held::live)
                && entry.owner.lifetime().while_live(|| ()).is_some()
        });
    }
}

// A single task waits on the current signals and nearest idle deadline.
// Rebuild after changes so abandoned creates and repeated renewals never
// leave an unbounded queue of timers. No lock or row buffer crosses an await.
async fn retire_idle(state: Weak<Mutex<State>>, mut changed: watch::Receiver<()>) {
    loop {
        let mut ended = FuturesUnordered::new();
        let mut deadline = None;
        {
            let Some(state) = state.upgrade() else { return };
            let Ok(mut state) = state.lock() else { return };
            state.retire_ended();
            for entry in &state.slots {
                let lifetime = entry.owner.lifetime().clone();
                ended.push(async move { lifetime.ended().await });
                if let Some(at) = entry.idle {
                    deadline = Some(at.min(deadline.unwrap_or(at)));
                }
            }
        }
        tokio::select! {
            result = changed.changed() => if result.is_err() { return },
            Some(()) = ended.next() => (),
            () = async { if let Some(at) = deadline { tokio::time::sleep_until(at).await } }, if deadline.is_some() => (),
        }
    }
}

fn field(hash: &mut blake3::Hasher, text: &str) {
    hash.update(&text.len().to_le_bytes());
    hash.update(text.as_bytes());
}

// JSON objects preserve insertion order in this workspace. Sort only borrowed
// keys, with one bounded scratch allowance shared down the recursion stack.
fn canonical(hash: &mut blake3::Hasher, value: &Value, scratch: usize) -> Result<(), Error> {
    match value {
        Value::Object(map) => {
            hash.update(b"{").update(&map.len().to_le_bytes());
            let remaining = scratch.checked_sub(map.len()).ok_or(Error::Capacity)?;
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            for key in keys {
                field(hash, key);
                canonical(hash, &map[key], remaining)?;
            }
        }
        Value::Array(values) => {
            hash.update(b"[").update(&values.len().to_le_bytes());
            for item in values {
                canonical(hash, item, scratch)?;
            }
        }
        Value::String(text) => {
            hash.update(b"s");
            field(hash, text);
        }
        _ => {
            // JSON scalars are self-typed. A delimiter separates adjacent numbers.
            serde_json::to_writer(&mut *hash, value).map_err(|_| Error::Unavailable)?;
            hash.update(b";");
        }
    }
    Ok(())
}

impl Store {
    pub(super) fn current(&self, generation: Generation) -> bool {
        self.lock(generation).is_ok()
    }

    #[cfg(test)]
    pub fn occupied_slots(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .slots
            .len()
    }

    #[cfg(test)]
    pub fn start(
        node: u64,
        members: &[u64],
        metadata: u64,
        limits: Option<Limits>,
        source: Option<&Source>,
    ) -> Option<Self> {
        Self::reserve(node, members, metadata, limits, source, 0)
    }

    pub(super) fn reserve(
        node: u64,
        members: &[u64],
        metadata: u64,
        limits: Option<Limits>,
        source: Option<&Source>,
        http_scratch: usize,
    ) -> Option<Self> {
        let limits = limits?;
        if !eligible(source)
            || members != [node]
            || limits.set_rows == 0
            || limits.principal_sets == 0
            || limits.principal_rows == 0
            || limits.principal_bytes < 2
            || limits.memory_threshold < 2
            || limits.memory_threshold > limits.set_bytes
        {
            return None;
        }
        // Reserve a prefix and page per slot. Each lease also covers one
        // staging row and a prefix in flight, even across invalidation.
        let page = if limits.max_leases == 0 {
            limits.memory_threshold
        } else {
            limits.set_bytes
        };
        let staging = if limits.max_leases == 0 {
            0
        } else {
            limits
                .set_bytes
                .checked_add(limits.memory_threshold)?
                .checked_add(SLOT_OVERHEAD)?
                .checked_mul(limits.max_leases)?
        };
        // The local socket worker owns one additional prefix, row OR page
        // until cleanup, even if its caller is cancelled. A delivered page
        // can also wait in each reader's reply channel while the worker
        // starts another read. Charge those copies before admitting a set.
        #[cfg(all(unix, feature = "postgres-leases"))]
        let (staging, page) = if limits.max_leases == 0 {
            (staging, page)
        } else {
            (
                staging.checked_add(limits.max_leases.checked_mul(limits.set_bytes)?)?,
                page.checked_mul(2)?,
            )
        };
        // Include the bounded principal, lifetime signals and expiry wait.
        let slot = limits
            .memory_threshold
            .checked_add(page)?
            .checked_add(http_scratch)?
            .checked_add(size_of::<Entry>() + size_of::<Page>() + SLOT_OVERHEAD)?;
        let max_sets = limits
            .node_bytes
            .checked_sub(staging)?
            .checked_sub(size_of::<Self>() + 1024 + limits.sort_bytes())?
            / slot;
        if max_sets == 0 || max_sets > tokio::sync::Semaphore::MAX_PERMITS {
            return None;
        }
        let mut slots = Vec::new();
        slots.try_reserve_exact(max_sets).ok()?;
        let state = Arc::new(Mutex::new(State {
            current: Some(Generation {
                node,
                metadata,
                epoch: 0,
                incarnation: rand::random(),
            }),
            slots,
        }));
        let (changed, changes) = watch::channel(());
        tokio::runtime::Handle::try_current()
            .ok()?
            .spawn(retire_idle(Arc::downgrade(&state), changes));
        Some(Self {
            leases: Arc::new(tokio::sync::Semaphore::new(limits.max_leases)),
            staging: Arc::new(tokio::sync::Semaphore::new(limits.max_leases)),
            pages: Arc::new(tokio::sync::Semaphore::new(max_sets)),
            sources: Arc::new(tokio::sync::Semaphore::new(max_sets)),
            state,
            changed,
            limits,
            max_sets,
            key: rand::random(),
        })
    }

    /// Capture before the entitlement lookup, then carry through any awaits.
    pub fn generation(&self, node: u64, metadata: u64) -> Result<Generation, Error> {
        self.state
            .lock()
            .map_err(|_| Error::Unavailable)?
            .current
            .filter(|current| current.node == node && current.metadata == metadata)
            .ok_or(Error::Unavailable)
    }

    /// Called at successful metadata publication or a permission change
    /// (same metadata number). A failed reload leaves the store untouched.
    pub fn invalidate(&self, metadata: u64, members: &[u64], source: Option<&Source>) {
        self.retire(|old| {
            if !eligible(source) || members != [old.node] {
                return None;
            }
            Some(Generation {
                metadata,
                epoch: old.epoch.checked_add(1)?,
                ..old
            })
        });
    }

    pub fn drain(&self) {
        self.retire(|_| None);
    }

    fn retire(&self, next: impl FnOnce(Generation) -> Option<Generation>) {
        // Even a poisoned store may be drained. Never clear its poison.
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.current = state.current.and_then(next);
        state.slots.clear();
        self.changed.send_replace(());
    }

    fn lock(&self, generation: Generation) -> Result<std::sync::MutexGuard<'_, State>, Error> {
        let state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if Some(generation) != state.current {
            return Err(Error::Unavailable);
        }
        Ok(state)
    }

    // Called under the store lock, so only one key sort can use the node's
    // scratch reservation at a time. The outer SessionVariables is a BTreeMap.
    fn binding(&self, session: &Session) -> Result<blake3::Hash, Error> {
        let mut hash = blake3::Hasher::new_keyed(&self.key);
        field(&mut hash, &session.role.0);
        for (name, value) in &session.variables {
            serde_json::to_writer(&mut hash, name).map_err(|_| Error::Unavailable)?;
            match value {
                SessionVariableValue::Parsed(json) => {
                    hash.update(b"P");
                    canonical(
                        &mut hash,
                        json,
                        self.limits.sort_bytes() / size_of::<&String>(),
                    )?;
                }
                SessionVariableValue::Unparsed(raw) => {
                    hash.update(b"U");
                    field(&mut hash, raw);
                }
            }
        }
        Ok(hash.finalize())
    }

    pub fn begin(
        &self,
        generation: Generation,
        owner: &Credential,
        session: &Session,
    ) -> Result<Create<'_>, Error> {
        let handle = Handle(rand::random());
        let mut state = self.lock(generation)?;
        state.retire_ended();
        let slots = &mut state.slots;
        owner
            .lifetime()
            .while_live(|| ())
            .ok_or(Error::Unavailable)?;
        let used = usage(slots, owner);
        if used.sets >= self.limits.principal_sets || self.limits.principal_bytes - used.bytes < 2 {
            return Err(Error::Quota);
        }
        if slots.len() == self.max_sets {
            return Err(Error::Capacity);
        }
        let capacity = self.limits.memory_threshold;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| Error::Capacity)?;
        bytes.resize(capacity, 0);
        bytes[..2].copy_from_slice(b"[]");
        let session = self.binding(session)?;
        owner
            .lifetime()
            .while_live(|| {
                slots.push(Entry {
                    handle,
                    owner: owner.clone(),
                    session,
                    lease: None,
                    retirement: watch::channel(()).0,
                    bytes,
                    len: 2,
                    rows: 0,
                    idle: None,
                    page_size: 100,
                    tags: Arc::default(),
                });
            })
            .ok_or(Error::Unavailable)?;
        self.changed.send_replace(());
        Ok(Create {
            store: self,
            source: None,
            generation,
            handle,
        })
    }

    fn access<T>(
        &self,
        generation: Generation,
        owner: &Credential,
        session: &Session,
        handle: Handle,
        commit: impl FnOnce(&mut Vec<Entry>, usize) -> T,
    ) -> Result<T, Error> {
        let mut state = self.lock(generation)?;
        let slots = &mut state.slots;
        let session = self.binding(session)?;
        let index = slots
            .iter()
            .position(|entry| {
                entry.idle.is_some()
                    && entry.handle == handle
                    && entry.owner.same_owner(owner)
                    && entry.session == session
            })
            .ok_or(Error::NotFound)?;
        owner.lifetime().while_live(|| ()).ok_or(Error::NotFound)?;
        if slots[index]
            .lease
            .as_ref()
            .is_some_and(|lease| !lease.live())
        {
            self.release(slots, index);
            return Err(Error::NotFound);
        }
        let stored = slots[index].owner.lifetime().clone();
        stored
            .while_live(|| {
                if slots[index]
                    .idle
                    .is_some_and(|deadline| Instant::now() < deadline)
                {
                    Ok(commit(slots, index))
                } else {
                    Err(Error::NotFound)
                }
            })
            .ok_or(Error::NotFound)?
    }

    /// Select a borrowed ordinal range for synchronous delivery. Do I/O first,
    /// and never re-enter the store or authority from the selector. Only the
    /// returned page may escape. Failed selection or delivery cannot renew.
    fn read(
        &self,
        generation: Generation,
        owner: &Credential,
        session: &Session,
        handle: Handle,
        select: impl FnOnce(&[u8]) -> Result<&[u8], Error>,
    ) -> Result<Page, Error> {
        self.access(generation, owner, session, handle, |slots, index| {
            let entry = &mut slots[index];
            let permit = self
                .pages
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Capacity)?;
            if entry.lease.is_some() {
                return Err(Error::Unavailable);
            }
            let selected = select(&entry.bytes[..entry.len])?;
            if selected.len() > self.limits.memory_threshold {
                return Err(Error::Capacity);
            }
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(selected.len())
                .map_err(|_| Error::Capacity)?;
            bytes.extend_from_slice(selected);
            entry.commit(
                owner,
                Page {
                    bytes,
                    _permit: permit,
                },
                None,
            )
        })?
    }

    fn release(&self, slots: &mut Vec<Entry>, index: usize) {
        slots.swap_remove(index);
        self.changed.send_replace(());
    }

    pub fn remove(
        &self,
        generation: Generation,
        owner: &Credential,
        session: &Session,
        handle: Handle,
    ) -> Result<(), Error> {
        self.access(generation, owner, session, handle, |slots, index| {
            self.release(slots, index);
        })
    }
}

impl Create<'_> {
    pub fn with_source(mut self, source: Option<leases::Qualified>) -> Self {
        self.source = source;
        self
    }
    #[cfg(test)]
    pub fn publish(self) -> Result<Handle, Error> {
        self.publish_with(100, Vec::new())
    }
    pub(super) fn publish_with(self, page_size: usize, tags: Vec<String>) -> Result<Handle, Error> {
        let mut state = self.store.lock(self.generation)?;
        state.retire_ended();
        let slots = &mut state.slots;
        let entry = slots
            .iter_mut()
            .find(|entry| entry.handle == self.handle)
            .ok_or(Error::NotFound)?;
        entry
            .owner
            .lifetime()
            .while_live(|| {
                entry.page_size = page_size;
                entry.tags = tags.into();
                entry.idle = Some(Instant::now() + IDLE);
                self.store.changed.send_replace(());
                self.handle
            })
            .ok_or(Error::NotFound)
    }
}

impl Drop for Create<'_> {
    fn drop(&mut self) {
        self.abort();
    }
}

impl Create<'_> {
    fn abort(&self) {
        let Ok(mut state) = self.store.lock(self.generation) else {
            return;
        };
        let slots = &mut state.slots;
        if let Some(i) = slots
            .iter()
            .position(|entry| entry.handle == self.handle && entry.idle.is_none())
        {
            self.store.release(slots, i);
        }
    }
}
