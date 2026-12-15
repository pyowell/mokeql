//! Optional working-set extension to the NDC query client (ADR 0029).
//! Inspect the raw capability response only at source qualification. The
//! standard NDC models discard extension fields during deserialization.

#[cfg(all(unix, feature = "postgres-leases"))]
mod postgres;

use super::{Configuration, NdcVersion};
use futures::future::BoxFuture;
use serde_json::Value;
use std::ops::Range;
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;

pub fn advertised(version: NdcVersion, response: &Value) -> bool {
    if version != NdcVersion::V02
        || !response["version"].as_str().is_some_and(|v| {
            v.strip_prefix("0.2.")
                .is_some_and(|patch| patch.parse::<u32>().is_ok())
        })
    {
        return false;
    }
    let operations = &response["capabilities"]["query"]["working_sets"];
    ["create", "ordered_page", "renew", "drop"]
        .iter()
        .all(|&op| {
            operations[op]
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
        })
}

/// Only a client with all operations and a qualified connector may supply this.
pub struct Qualified(Arc<dyn Connector>);

/// No connector details may cross this interface. Uncertain lease state
/// counts as loss. Never send these operations through query coalescing.
pub struct Failure;

pub type Reply<'a, T> = BoxFuture<'a, Result<T, Failure>>;

/// A prepared renewal. Invoke once under the owner fence, without I/O or
/// blocking. Dropping it must leave the original timeout unchanged.
pub type Renewal<'a> = Box<dyn FnOnce() -> Result<(), Failure> + Send + 'a>;

pub trait Connector: Send + Sync {
    /// Transfer the lease reservation to the client until cleanup finishes,
    /// including cancellation before an acknowledgement arrives.
    fn create<'a>(
        &'a self,
        prefix: &'a [u8],
        permit: OwnedSemaphorePermit,
    ) -> Reply<'a, Arc<dyn Lease>>;
}

/// One private snapshot. All I/O needs separate, short-lived send permits.
/// Append is part of streamed create. Ordinals are zero-based, end exclusive.
pub trait Lease: Send + Sync {
    /// Local fence against known loss or timeout. Never block or do I/O.
    fn live(&self) -> bool;
    fn append<'a>(&'a self, ordinal: usize, row: &'a [u8]) -> Reply<'a, ()>;
    fn ordered_page<'a>(&'a self, range: Range<usize>, output: &'a mut [u8]) -> Reply<'a, usize>;
    fn prepare_renewal(&self) -> Reply<'_, Renewal<'_>>;
    /// Fence immediately and arrange bounded cleanup without blocking or
    /// re-entering the store. Racing operations must never revive a lease.
    fn release(&self);
}

pub enum Client<'a> {
    Query(&'a Configuration<'a>),
    /// Operator-paired local endpoint, never a path from source metadata.
    #[cfg(all(unix, feature = "postgres-leases"))]
    Postgres {
        base: &'a reqwest::Url,
        directory: &'a std::path::Path,
    },
    #[cfg(feature = "test-leases")]
    Test(Arc<dyn Connector>),
}

/// Supply the distinct source clients for the entire selection, including
/// relationships. An unknown or mixed selection is memory-only.
pub fn qualify(sources: &[Client<'_>], version: NdcVersion, response: &Value) -> Option<Qualified> {
    if !advertised(version, response) {
        return None;
    }
    match sources {
        // The ordinary query transport alone never qualifies.
        #[cfg(all(unix, feature = "postgres-leases"))]
        [Client::Postgres { base, directory }] if directory.is_absolute() => {
            Some(Qualified(Arc::new(postgres::Local::new(base, directory))))
        }
        [Client::Query(_)] => None,
        #[cfg(feature = "test-leases")]
        [Client::Test(connector)] => Some(Qualified(connector.clone())),
        _ => None,
    }
}

impl Qualified {
    pub fn connector(&self) -> &dyn Connector {
        self.0.as_ref()
    }
}

/// Exercise the same per-URL limit as ordinary NDC sends in the fake client.
#[cfg(feature = "test-leases")]
pub async fn test_send(base: &reqwest::Url) -> impl Send + use<> {
    super::limits::acquire(base).await
}
