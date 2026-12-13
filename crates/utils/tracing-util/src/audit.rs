//! Request-local facts, independent of spans and sampling. Only this request's
//! route poll can report into it, even when a task moves between workers.
use std::cell::RefCell;

#[derive(Clone, Copy)]
pub enum Operation {
    Query,
    Mutation,
    Subscription,
}

#[derive(Clone, Copy)]
pub enum Failure {
    Disconnected,
    InvalidUpgrade,
    Graphql,
    PersistedQueryMiss,
    JsonRpc,
    Tool,
}

/// A route can observe an early reply at the session seam, before HTTP
/// compression. No body or callback is kept in the report.
#[derive(Clone)]
pub struct BeforeCompression<F>(pub F);

pub fn unclassified() -> bool {
    CURRENT.with_borrow(|current| current.as_ref().is_some_and(Report::unclassified))
}

#[derive(Default)]
pub struct Report {
    role: Option<Role>,
    pub authorized: bool,
    pub operation: Option<Operation>,
    pub failure: Option<Failure>,
}

struct Role {
    bytes: [u8; 64],
    len: u8,
}

thread_local! {
    static CURRENT: RefCell<Option<Report>> = const { RefCell::new(None) };
}

impl Report {
    pub fn unclassified(&self) -> bool {
        self.operation.is_none() && self.failure.is_none()
    }

    /// Restore both reports on return, suspension or unwind. Never hold a
    /// thread-local borrow while the route is running.
    pub fn scope<T>(&mut self, poll: impl FnOnce() -> T) -> T {
        struct Restore<'a> {
            report: &'a mut Report,
            previous: Option<Report>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                *self.report = CURRENT
                    .replace(self.previous.take())
                    .expect("installed report");
            }
        }
        let previous = CURRENT.replace(Some(std::mem::take(self)));
        let _restore = Restore {
            report: self,
            previous,
        };
        poll()
    }

    pub fn role(&self) -> Option<&str> {
        let role = self.role.as_ref()?;
        std::str::from_utf8(&role.bytes[..usize::from(role.len)]).ok()
    }
}

/// A synchronous plugin may replace the executed response. Keep its typed
/// outcome on the original response until the session layer sees it again.
#[derive(Clone)]
pub struct GraphqlOutcome {
    operation: Option<Operation>,
    failure: Option<Failure>,
}

impl GraphqlOutcome {
    pub fn defer() -> Option<Self> {
        CURRENT.with_borrow_mut(|current| {
            let report = current.as_mut()?;
            Some(Self {
                operation: report.operation.take(),
                failure: report.failure.take(),
            })
        })
    }

    pub fn restore(self) {
        if let Some(kind) = self.operation {
            operation(kind);
        }
        if let Some(kind) = self.failure {
            failure(kind);
        }
    }
}

pub fn resolved_session(role: Option<&str>) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(report) = current {
            report.authorized = true;
            let Some(name) = role else { return };
            let mut bytes = [0; 64];
            if !name.is_empty() && name.len() <= bytes.len() && !name.contains(char::is_control) {
                bytes[..name.len()].copy_from_slice(name.as_bytes());
                report.role = Some(Role {
                    bytes,
                    len: u8::try_from(name.len()).expect("at most 64 bytes"),
                });
            }
        }
    });
}

pub fn operation(kind: Operation) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(report) = current {
            report.operation = Some(kind);
        }
    });
}

pub fn failure(kind: Failure) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(report) = current {
            // A body read error can itself be converted into a protocol error.
            report.failure.get_or_insert(kind);
        }
    });
}
