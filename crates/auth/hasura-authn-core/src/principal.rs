//! An authentication result, never deserialized from a request or Session.
use std::{fmt, sync::Arc};

pub use open_dds::session_variables::PRINCIPAL_FIELD;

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
    pub fn valid_part(part: &str) -> bool {
        part.len() <= 512 && !part.trim().is_empty() && !part.chars().any(char::is_control)
    }

    /// Only authentication adapters may supply these verified values.
    pub fn from_verified(issuer: &str, subject: &str) -> Option<Self> {
        [issuer, subject]
            .into_iter()
            .all(Self::valid_part)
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
