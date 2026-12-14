//! The verified decision precedes plugins. Defer the append until we know
//! the effective operation, before starting the poller or returning data.
use crate::{metrics::WebSocketMetrics, websocket::types as ws};
use axum::http::HeaderMap;
use futures_util::future::BoxFuture;
use lang_graphql::http::RawRequest;
use std::cell::RefCell;

#[derive(Clone, Copy)]
pub(crate) enum Recheck {
    Disabled,
    Ordinary,
    Audited,
}

impl Recheck {
    pub(crate) fn new(config: &super::ResolvedAuthConfig) -> Self {
        if config.audits_access() {
            Self::Audited
        } else if config.has_entitlements() {
            Self::Ordinary
        } else {
            Self::Disabled
        }
    }
}

pub struct Operation<'a> {
    pub schema: &'a lang_graphql::schema::Schema<graphql_schema::GDS>,
    pub metadata: &'a metadata_resolve::Metadata,
    pub session: &'a super::Session,
    pub headers: &'a HeaderMap,
    pub request: &'a RawRequest,
}

type Append = Box<dyn FnOnce(Option<Operation<'_>>) -> BoxFuture<'static, bool> + Send>;
tokio::task_local! {
    static PENDING: RefCell<Option<Append>>;
}

/// Outside a recheck (including initialization), the caller appends immediately.
pub fn defer(append: Append) -> Result<(), Append> {
    let mut pending = Some(append);
    let _ = PENDING.try_with(|slot| {
        slot.replace(pending.take());
    });
    pending.map_or(Ok(()), Err)
}

pub(crate) struct Permit(pub(crate) Option<Append>);

impl Permit {
    pub(crate) async fn check(check: impl Future<Output = bool>) -> Option<Self> {
        PENDING
            .scope(RefCell::default(), async {
                let allowed = check.await;
                let append = PENDING.with(RefCell::take);
                if !allowed {
                    if let Some(append) = append {
                        append(None).await;
                    }
                    return None;
                }
                append.map(|append| Self(Some(append)))
            })
            .await
    }

    pub(crate) async fn finish<M: WebSocketMetrics>(
        self,
        connection: &ws::Connection<M>,
        operation: Option<(&super::Session, &HeaderMap, &RawRequest)>,
    ) -> bool {
        if let Some(append) = self.0 {
            let operation = operation.map(|(session, headers, request)| Operation {
                schema: &connection.context.schema,
                metadata: &connection.context.metadata,
                session,
                headers,
                request,
            });
            if !append(operation).await {
                connection.send(ws::Message::forbidden()).await;
                return false;
            }
        }
        true
    }
}
