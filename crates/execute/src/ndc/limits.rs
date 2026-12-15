//! One semaphore per live connector base URL on this node (ADR 0020 §6).
//! A replacement engine state can overlap its predecessor, even with a different
//! HTTP client or coalescing disabled. Neither client nor flight owns the registry.

use engine_types::ConnectorLimits;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

static LIVE: Mutex<BTreeMap<Arc<str>, Weak<Connector>>> = Mutex::new(BTreeMap::new());

struct Connector {
    url: Arc<str>,
    slots: Arc<Semaphore>,
}

// append_path pops one final empty segment. Keep the configured query
// verbatim (including any trailing slash in it). Fragments never go on wire.
fn connector_key(base: &reqwest::Url) -> Cow<'_, str> {
    let mut url = base.as_str();
    if base.fragment().is_some()
        && let Some((head, _)) = url.split_once('#')
    {
        url = head;
    }
    if !base.path().ends_with('/') {
        return Cow::Borrowed(url);
    }
    if base.query().is_some()
        && let Some((path, query)) = url.split_once('?')
    {
        let path = path.strip_suffix('/').unwrap_or(path);
        return Cow::Owned(format!("{path}?{query}"));
    }
    Cow::Borrowed(url.strip_suffix('/').unwrap_or(url))
}

impl Connector {
    fn for_url(base: &reqwest::Url) -> Arc<Self> {
        let key = connector_key(base);
        let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(connector) = live.get(key.as_ref()).and_then(Weak::upgrade) {
            return connector;
        }
        let connector = Arc::new(Self {
            url: Arc::from(key),
            slots: Arc::new(Semaphore::new(ConnectorLimits::DEFAULT.max_concurrency)),
        });
        live.insert(connector.url.clone(), Arc::downgrade(&connector));
        connector
    }
}

impl Drop for Connector {
    fn drop(&mut self) {
        let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
        // The last reference can disappear before we get the lock. A new send
        // may already have replaced our expired weak reference.
        if live
            .get(&self.url)
            .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
        {
            live.remove(&self.url);
        }
    }
}

pub(super) struct Permit {
    _slot: OwnedSemaphorePermit,
    _connector: Arc<Connector>,
}

pub(super) async fn acquire(base: &reqwest::Url) -> Permit {
    let connector = Connector::for_url(base);
    let slot = connector
        .slots
        .clone()
        .acquire_owned()
        .await
        .expect("connector semaphores are never closed");
    Permit {
        _slot: slot,
        _connector: connector,
    }
}

/// Preview cannot queue between its authority check and request handoff.
#[cfg(feature = "private-preview")]
pub fn try_preview_permit(base: &reqwest::Url) -> Option<impl Send + use<>> {
    let connector = Connector::for_url(base);
    let slot = connector.slots.clone().try_acquire_owned().ok()?;
    Some(Permit {
        _slot: slot,
        _connector: connector,
    })
}

impl Permit {
    /// Release at EOF even if the caller keeps the exhausted stream alive.
    pub(super) fn until_eof<S: futures::Stream + Unpin>(
        self,
        mut body: S,
    ) -> impl futures::Stream<Item = S::Item> {
        let mut permit = Some(self);
        futures::stream::poll_fn(move |cx| {
            let item = futures::StreamExt::poll_next_unpin(&mut body, cx);
            if matches!(item, std::task::Poll::Ready(None)) {
                permit.take();
            }
            item
        })
    }
}
