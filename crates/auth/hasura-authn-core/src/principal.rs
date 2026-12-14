//! An authentication result, never deserialized from a request or Session.
use std::{fmt, sync::Arc};

pub const PRINCIPAL_FIELD: &str = "x-mokeql-principal";

/// Both parts participate in equality. One shared allocation on cache hits
/// keeps the subject independent of the number of allowed roles.
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct Principal(Arc<VerifiedSubject>);

#[derive(Eq, PartialEq, Hash)]
struct VerifiedSubject {
    issuer: String,
    subject: String,
}

impl Principal {
    /// Only authentication adapters may supply these verified values.
    pub fn from_verified(issuer: &str, subject: &str) -> Option<Self> {
        [issuer, subject]
            .into_iter()
            .all(|part| {
                part.len() <= 512 && !part.trim().is_empty() && !part.chars().any(char::is_control)
            })
            .then(|| {
                Self(Arc::new(VerifiedSubject {
                    issuer: issuer.to_owned(),
                    subject: subject.to_owned(),
                }))
            })
    }

    pub fn issuer(&self) -> &str {
        &self.0.issuer
    }

    pub fn subject(&self) -> &str {
        &self.0.subject
    }
}

impl fmt::Debug for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Principal([redacted])")
    }
}
