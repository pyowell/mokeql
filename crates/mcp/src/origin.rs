//! The `Origin` check: MCP 2026-07-28 says a server MUST answer `403` to a present,
//! invalid `Origin`. It runs before authentication.

use axum::response::Response;
use http::{HeaderMap, StatusCode, header::ORIGIN};

use crate::handle::error_response;
use crate::jsonrpc::{INVALID_REQUEST, RpcError};

/// Which `Origin` values may call `/mcp`. Built once from the engine's CORS origin list.
#[derive(Debug, Clone)]
pub struct OriginPolicy {
    /// The engine's `--cors-allow-origin` entries; empty means loopback origins only.
    allowed: Box<[String]>,
}

impl OriginPolicy {
    /// A request with no `Origin` (every non-browser agent) always passes. A present
    /// `Origin` must match an entry of `cors_allow_origin` when it has any (exactly,
    /// or as a leaf-subdomain wildcard such as `https://*.example.com`, as the CORS
    /// layer reads them), and otherwise must be a loopback origin: `localhost`,
    /// `127.0.0.1` or `[::1]`, on any port. With `--enable-cors` and no list, CORS
    /// allows every origin while `/mcp` still allows only loopback.
    pub fn new(cors_allow_origin: &[String]) -> Self {
        Self {
            allowed: cors_allow_origin
                .iter()
                .map(|origin| origin.trim())
                .filter(|origin| !origin.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    fn allows(&self, origin: &str) -> bool {
        if self.allowed.is_empty() {
            is_loopback(origin)
        } else {
            self.allowed
                .iter()
                .any(|pattern| matches_pattern(origin, pattern))
        }
    }
}

/// Runs first, before authentication: `Err` is the `403` response.
pub fn check_origin(policy: &OriginPolicy, headers: &HeaderMap) -> Result<(), Response> {
    let Some(origin) = headers.get(ORIGIN) else {
        return Ok(());
    };
    if origin.to_str().is_ok_and(|origin| policy.allows(origin)) {
        Ok(())
    } else {
        Err(error_response(
            StatusCode::FORBIDDEN,
            None,
            &RpcError::new(INVALID_REQUEST, "Origin not allowed"),
        ))
    }
}

/// `http://` or `https://`, a loopback host, and an optional port: nothing else.
fn is_loopback(origin: &str) -> bool {
    let Some(authority) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let (host, port) = match authority.strip_prefix('[') {
        Some(ipv6) => match ipv6.split_once(']') {
            Some((host, port)) => (host, port),
            None => return false,
        },
        None => match authority.find(':') {
            Some(colon) => authority.split_at(colon),
            None => (authority, ""),
        },
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    port_ok && (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1")
}

/// An exact match (ignoring ASCII case), or a leaf-subdomain wildcard
/// (`https://*.example.com` matches `https://api.example.com`, not
/// `https://a.b.example.com`).
fn matches_pattern(origin: &str, pattern: &str) -> bool {
    for scheme in ["https://", "http://"] {
        if let Some(suffix) = pattern
            .strip_prefix(scheme)
            .and_then(|rest| rest.strip_prefix("*."))
        {
            let Some(rest) = origin.strip_prefix(scheme) else {
                return false;
            };
            return rest.split_once('.').is_some_and(|(label, tail)| {
                !label.is_empty() && !label.contains(':') && tail.eq_ignore_ascii_case(suffix)
            });
        }
    }
    origin.eq_ignore_ascii_case(pattern)
}

#[cfg(test)]
mod tests {
    use super::{is_loopback, matches_pattern};

    #[test]
    fn loopback_origins() {
        for origin in [
            "http://localhost",
            "http://localhost:3000",
            "https://LOCALHOST:8443",
            "http://127.0.0.1",
            "http://127.0.0.1:5173",
            "http://[::1]",
            "http://[::1]:3000",
        ] {
            assert!(is_loopback(origin), "{origin}");
        }
        for origin in [
            "null",
            "http://example.com",
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "http://127.0.0.2",
            "http://localhost:",
            "http://localhost:80x",
            "http://localhost/",
            "file://localhost",
            "http://[::2]:3000",
            "localhost",
        ] {
            assert!(!is_loopback(origin), "{origin}");
        }
    }

    #[test]
    fn listed_origins() {
        assert!(matches_pattern(
            "https://app.example.com",
            "https://app.example.com"
        ));
        assert!(matches_pattern(
            "https://App.Example.com",
            "https://app.example.com"
        ));
        assert!(!matches_pattern(
            "http://app.example.com",
            "https://app.example.com"
        ));
        assert!(matches_pattern(
            "https://api.example.com",
            "https://*.example.com"
        ));
        assert!(!matches_pattern(
            "https://a.b.example.com",
            "https://*.example.com"
        ));
        assert!(!matches_pattern(
            "https://example.com",
            "https://*.example.com"
        ));
        assert!(!matches_pattern(
            "http://api.example.com",
            "https://*.example.com"
        ));
        assert!(!matches_pattern(
            "https://evil.com",
            "https://*.example.com"
        ));
    }
}
