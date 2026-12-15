//! Streaming spill and ordered reads. No store or authority guard crosses I/O.
use super::*;
use std::ops::Range;
use tokio::sync::OwnedSemaphorePermit;

pub(super) struct Held(Arc<dyn leases::Lease>);

impl Held {
    pub(super) fn live(&self) -> bool {
        self.0.live()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn buffer(len: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| Error::Capacity)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

enum Upload {
    Start(Vec<u8>, OwnedSemaphorePermit),
    Continue(Arc<dyn leases::Lease>),
}

struct Staged {
    fence: Fence,
    upload: Upload,
    ordinal: usize,
    row: Vec<u8>,
    permit: OwnedSemaphorePermit,
}

struct Fence {
    owner: super::super::Lifetime,
    retired: watch::Receiver<()>,
}

impl Fence {
    async fn run<T>(
        &mut self,
        reply: leases::Reply<'_, T>,
    ) -> Result<Result<T, leases::Failure>, Error> {
        tokio::select! {
            biased;
            _ = self.retired.changed() => Err(Error::NotFound),
            () = self.owner.ended() => Err(Error::NotFound),
            result = reply => Ok(result),
        }
    }
}

impl Entry {
    fn fence(&self) -> Fence {
        Fence {
            owner: self.owner.lifetime().clone(),
            retired: self.retirement.subscribe(),
        }
    }

    fn stage(
        &mut self,
        row: &(impl serde::Serialize + ?Sized),
        used: &Usage,
        store: &Store,
    ) -> Result<Staged, Error> {
        // An in-flight append can still own its buffer after a concurrent
        // retirement has released the connector's lease.
        let permit = store
            .staging
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Capacity)?;
        let upload = if let Some(lease) = &self.lease {
            Upload::Continue(lease.0.clone())
        } else {
            let permit = store
                .leases
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Capacity)?;
            // The bounded memory writer may have overwritten the closing bracket.
            let mut prefix = std::mem::take(&mut self.bytes);
            prefix.truncate(self.len);
            prefix[self.len - 1] = b']';
            Upload::Start(prefix, permit)
        };
        let set = store.limits.set_bytes - self.len;
        let principal = store.limits.principal_bytes - used.bytes;
        let overflow = if set <= principal {
            Error::TooLarge
        } else {
            Error::Quota
        };
        let comma = usize::from(self.rows != 0);
        let mut bytes = buffer(set.min(principal).saturating_sub(comma))?;
        let mut free = bytes.as_mut_slice();
        serde_json::to_writer(&mut free, row).map_err(|_| overflow)?;
        let remaining = free.len();
        bytes.truncate(bytes.len() - remaining);
        let ordinal = self.rows;
        self.len += comma + bytes.len();
        self.rows += 1;
        Ok(Staged {
            fence: self.fence(),
            upload,
            ordinal,
            row: bytes,
            permit,
        })
    }

    pub(super) fn commit(
        &mut self,
        owner: &Credential,
        page: Page,
        renewal: Option<leases::Renewal<'_>>,
    ) -> Result<Page, Error> {
        let now = Instant::now();
        if self.idle.is_none_or(|at| now >= at)
            || !self.owner.lifetime().unexpired(now)
            || !owner.lifetime().unexpired(now)
        {
            return Err(Error::NotFound);
        }
        if let Some(renew) = renewal {
            renew().map_err(|_| Error::NotFound)?;
        }
        self.idle = Some(now + IDLE);
        Ok(page)
    }
}

// Dropping an in-flight push must abort the entire create even when the
// caller keeps the builder and attempts to publish it.
struct Pending<'a>(Option<&'a Create<'a>>);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(create) = self.0 {
            create.abort();
        }
    }
}

impl Create<'_> {
    fn pending<T>(
        &self,
        f: impl FnOnce(&mut Entry, &Usage) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut state = self.store.lock(self.generation)?;
        state.retire_ended();
        let slots = &mut state.slots;
        let index = slots
            .iter()
            .position(|entry| entry.handle == self.handle)
            .ok_or(Error::NotFound)?;
        let used = usage(slots, &slots[index].owner);
        f(&mut slots[index], &used)
    }

    pub async fn push(&mut self, row: &(impl serde::Serialize + ?Sized)) -> Result<(), Error> {
        let mut pending = Pending(Some(self));
        let staged = self.pending(|entry, used| {
            match entry.append_memory(row, used, &self.store.limits)? {
                Append::Stored => Ok(None),
                Append::Spill if self.source.is_some() => {
                    entry.stage(row, used, self.store).map(Some)
                }
                Append::Spill => Err(Error::TempUnsupported),
            }
        })?;
        if let Some(Staged {
            mut fence,
            upload,
            ordinal,
            row,
            permit: _staging,
        }) = staged
        {
            let lease = match upload {
                Upload::Start(prefix, permit) => {
                    let source = self.source.as_ref().ok_or(Error::TempUnsupported)?;
                    let held = Held(
                        fence
                            .run(source.connector().create(&prefix, permit))
                            .await?
                            .map_err(|_| Error::Capacity)?,
                    );
                    let lease = held.0.clone();
                    self.pending(|entry, _| {
                        entry.lease = Some(held);
                        Ok(())
                    })?;
                    lease
                }
                Upload::Continue(lease) => lease,
            };
            fence
                .run(lease.append(ordinal, &row))
                .await?
                .map_err(|_| Error::Capacity)?;
        }
        pending.0 = None;
        Ok(())
    }
}

// Locate the exact compact row bytes without decoding objects, reordering
// fields or building a per-row index. Only the selected page is copied.
fn memory_page(bytes: &[u8], range: Range<usize>) -> Result<&[u8], Error> {
    if !matches!(bytes, [b'[', .., b']']) {
        return Err(Error::Unavailable);
    }
    let mut at = 1;
    let mut start = 1;
    for i in 0..range.end {
        if i > 0 {
            if bytes.get(at) != Some(&b',') {
                return Err(Error::Unavailable);
            }
            at += 1;
        }
        if i == range.start {
            start = at;
        }
        let mut rows = serde_json::Deserializer::from_slice(&bytes[at..])
            .into_iter::<&serde_json::value::RawValue>();
        rows.next()
            .ok_or(Error::Unavailable)?
            .map_err(|_| Error::Unavailable)?;
        at += rows.byte_offset();
    }
    // Include both delimiters. Interior commas become brackets in the copy.
    bytes.get(start - 1..=at).ok_or(Error::Unavailable)
}

impl Store {
    pub async fn read_page(
        &self,
        generation: Generation,
        owner: &Credential,
        session: &Session,
        handle: Handle,
        range: Range<usize>,
    ) -> Result<Page, Error> {
        let lease = self.access(generation, owner, session, handle, |slots, index| {
            let entry = &slots[index];
            if range.end > entry.rows
                || range.len() > 1000
                || (range.is_empty() && (entry.rows != 0 || range.start != 0))
            {
                return Err(Error::NotFound);
            }
            Ok(entry
                .lease
                .as_ref()
                .map(|lease| (lease.0.clone(), entry.len, entry.fence())))
        })??;
        let Some((lease, len, mut fence)) = lease else {
            let mut page = self.read(generation, owner, session, handle, |bytes| {
                memory_page(bytes, range)
            })?;
            let end = page.bytes.len() - 1;
            page.bytes[0] = b'[';
            page.bytes[end] = b']';
            return Ok(page);
        };
        let mut page = Page {
            _permit: self
                .pages
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Capacity)?,
            bytes: buffer(len)?,
        };
        let count = range.len();
        let result = fence
            .run(lease.ordered_page(range, &mut page.bytes))
            .await?;
        let Some(size) = result.ok().filter(|&len| len <= page.bytes.len()) else {
            return self.lost(generation, handle);
        };
        page.bytes.truncate(size);
        // Reject malformed, partial and overlong arrays before renewal.
        if memory_page(&page.bytes, 0..count) != Ok(page.bytes.as_slice()) {
            return self.lost(generation, handle);
        }
        self.access(generation, owner, session, handle, |_, _| ())?;
        let Ok(renewal) = fence.run(lease.prepare_renewal()).await? else {
            return self.lost(generation, handle);
        };
        self.access(generation, owner, session, handle, |slots, index| {
            let committed = slots[index].commit(owner, page, Some(renewal));
            if committed.is_err() {
                self.release(slots, index);
            }
            committed
        })?
    }

    fn lost(&self, generation: Generation, handle: Handle) -> Result<Page, Error> {
        let mut state = self.lock(generation)?;
        if let Some(index) = state.slots.iter().position(|entry| entry.handle == handle) {
            self.release(&mut state.slots, index);
        }
        Err(Error::NotFound)
    }
}
