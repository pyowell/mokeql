//! An operation can outlive both its cache entry and its metadata version.

use std::sync::Arc;

use graphql_schema::GDS;
use lang_graphql::normalized_ast::Operation;
use lang_graphql::schema::Schema;
use yoke::{Yoke, Yokeable};

use crate::Tier1Caches;

/// A hit shares the whole operation, including the reference to its schema.
pub type CachedOperation = Arc<OwnedOperation>;

/// Only Yoke sees the erased lifetime. Its derive checks that the operation's
/// schema borrow can be shortened to the lifetime of a reader.
#[derive(Yokeable)]
struct BorrowedOperation<'s>(Operation<'s, GDS>);

pub struct OwnedOperation(Yoke<BorrowedOperation<'static>, Arc<Schema<GDS>>>);

impl OwnedOperation {
    pub fn operation(&self) -> &Operation<'_, GDS> {
        &self.0.get().0
    }

    pub(super) fn belongs_to(&self, schema: &Arc<Schema<GDS>>) -> bool {
        Arc::ptr_eq(self.0.backing_cart(), schema)
    }
}

impl Tier1Caches {
    /// Normalize a miss against this metadata version. The operation can
    /// borrow the schema but cannot borrow the request or the cache.
    pub fn normalize<E>(
        &self,
        normalize: impl for<'s> FnOnce(&'s Schema<GDS>) -> Result<Operation<'s, GDS>, E>,
    ) -> Result<CachedOperation, E> {
        let bound = Yoke::try_attach_to_cart(Arc::clone(&self.schema), |schema| {
            normalize(schema).map(BorrowedOperation)
        })?;
        Ok(Arc::new(OwnedOperation(bound)))
    }
}
