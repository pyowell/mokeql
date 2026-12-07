//! The key of an NDC `/query` flight: the request as the connector would receive it.
//!
//! Two requests share a flight only when everything the connector receives is the same: the
//! URL, every header but the trace-identity ones, and the body bytes, under the same write
//! epoch. Keys are exact: the map hashes them, then compares them in full on a match. A header
//! that need not be in the key costs only a miss, never a wrong answer, so every header is in
//! it unless it is listed in [`TRACE_IDENTITY_HEADERS`].

use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderMap, HeaderName};

use crate::Flights;

/// The headers that name the request's trace and span rather than say anything about the
/// request: W3C trace context (with Level 2's `traceresponse`, which the engine's propagators
/// also inject) and Zipkin's B3. They differ between every two requests, and a connector's
/// answer does not depend on them. `baggage` is not here: the engine can put session variables
/// into it, so it is in the key.
pub const TRACE_IDENTITY_HEADERS: [&str; 9] = [
    "traceparent",
    "tracestate",
    "traceresponse",
    "b3",
    "x-b3-traceid",
    "x-b3-spanid",
    "x-b3-parentspanid",
    "x-b3-sampled",
    "x-b3-flags",
];

/// Whether `name` names the trace rather than the request ([`TRACE_IDENTITY_HEADERS`]).
pub fn is_trace_identity(name: &HeaderName) -> bool {
    TRACE_IDENTITY_HEADERS.contains(&name.as_str())
}

/// An NDC `/query` request as the connector would receive it, under a write epoch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NdcKey {
    /// The write epoch when the flight started ([`Flights::epoch`]).
    epoch: u64,
    /// The endpoint as sent, such as `http://pg:8080/query`, then each header in the order
    /// sent, trace identity removed: every part as its length (4 bytes) and its bytes, so that
    /// no two requests encode the same. One buffer is one allocation and one copy per key.
    head: Box<[u8]>,
    /// The request body, exactly as sent.
    body: Bytes,
}

impl NdcKey {
    /// The key of a request to `url` with `headers` (those the engine sets), the propagator's
    /// `trace_headers` and `body`, under `epoch`.
    pub fn new(
        epoch: u64,
        url: &str,
        headers: &HeaderMap,
        trace_headers: &HeaderMap,
        body: Bytes,
    ) -> Self {
        let weak = weakened();
        let sent = || {
            headers
                .iter()
                .chain(
                    trace_headers
                        .iter()
                        .filter(|(name, _)| !is_trace_identity(name)),
                )
                .filter(|(name, _)| weak.keeps_header(name))
        };
        let url = if weak.keeps(KeyPart::Url) { url } else { "" };
        let len = 4
            + url.len()
            + sent()
                .map(|(name, value)| 8 + name.as_str().len() + value.len())
                .sum::<usize>();
        let mut head = Vec::with_capacity(len);
        let mut part = |bytes: &[u8]| {
            // A part longer than 4 GiB cannot be sent: hyper and the connector refuse it first.
            head.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
            head.extend_from_slice(bytes);
        };
        part(url.as_bytes());
        for (name, value) in sent() {
            part(name.as_str().as_bytes());
            part(value.as_bytes());
        }
        Self {
            epoch: if weak.keeps(KeyPart::Epoch) { epoch } else { 0 },
            head: head.into_boxed_slice(),
            body: if weak.keeps(KeyPart::Body) {
                body
            } else {
                Bytes::new()
            },
        }
    }
}

/// The parts of [`NdcKey`] the leak test can leave out.
#[cfg(feature = "leak-test")]
pub use leak_test::{KeyPart, weaken};

/// One part of the key, or one header of it, that the leak test can leave out.
#[cfg(not(feature = "leak-test"))]
#[derive(Clone, Copy)]
enum KeyPart {
    Epoch,
    Url,
    Body,
}

/// Without the leak test, every part is kept.
#[cfg(not(feature = "leak-test"))]
struct Full;

#[cfg(not(feature = "leak-test"))]
#[expect(
    clippy::unused_self,
    reason = "the same calls as the leak test's Weakened, which reads itself"
)]
impl Full {
    #[inline]
    fn keeps(&self, _: KeyPart) -> bool {
        true
    }

    #[inline]
    fn keeps_header(&self, _: &HeaderName) -> bool {
        true
    }
}

#[cfg(not(feature = "leak-test"))]
#[inline]
fn weakened() -> Full {
    Full
}

#[cfg(feature = "leak-test")]
use leak_test::weakened;

/// Why a flight failed, shared by every waiter: the connector client's own error, which each
/// waiter downcasts to rebuild its own.
#[derive(Debug, Clone)]
pub struct NdcFlightError(pub Arc<dyn std::error::Error + Send + Sync + 'static>);

impl std::fmt::Display for NdcFlightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for NdcFlightError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// What a flight gives every waiter.
#[derive(Debug, Clone)]
pub struct NdcFlightOutput {
    /// The response body, read within the size limit, or why there is none.
    pub body: Result<Bytes, NdcFlightError>,
    /// The trace id of the request that led the flight (0 when it was not traced), so a
    /// joined request's trace can point at the one with the connector's spans.
    pub leader_trace_id: u128,
}

/// The engine's NDC `/query` flights.
pub type NdcFlights = Flights<NdcKey, NdcFlightOutput>;

#[cfg(feature = "leak-test")]
mod leak_test {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use http::HeaderName;

    /// One part of the key, or one header of it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum KeyPart {
        Epoch,
        Url,
        Body,
        /// The header of this name (`baggage`, `x-mokeql-connector-name`, ...).
        Header(&'static str),
    }

    static WEAKENED: Mutex<Vec<KeyPart>> = Mutex::new(Vec::new());
    /// Whether any part is left out: one load on every key, so that builds with the feature on
    /// (the engine's benches and tests) measure about what release builds do.
    static ANY: AtomicBool = AtomicBool::new(false);

    /// Leaves `parts` out of every key built from now on; no parts restores the full key.
    pub fn weaken(parts: &[KeyPart]) {
        *WEAKENED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = parts.to_vec();
        ANY.store(!parts.is_empty(), Ordering::SeqCst);
    }

    /// The parts left out of the key being built.
    pub(super) struct Weakened(Option<Vec<KeyPart>>);

    impl Weakened {
        pub(super) fn keeps(&self, part: KeyPart) -> bool {
            self.0.as_ref().is_none_or(|parts| !parts.contains(&part))
        }

        pub(super) fn keeps_header(&self, name: &HeaderName) -> bool {
            self.0.as_ref().is_none_or(|parts| {
                !parts.iter().any(
                    |part| matches!(part, KeyPart::Header(left_out) if *left_out == name.as_str()),
                )
            })
        }
    }

    pub(super) fn weakened() -> Weakened {
        if !ANY.load(Ordering::Relaxed) {
            return Weakened(None);
        }
        Weakened(Some(
            WEAKENED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    fn key_with(
        epoch: u64,
        url: &str,
        sent: &[(&'static str, &'static str)],
        trace: &[(&'static str, &'static str)],
        body: &'static str,
    ) -> NdcKey {
        NdcKey::new(
            epoch,
            url,
            &headers(sent),
            &headers(trace),
            Bytes::from_static(body.as_bytes()),
        )
    }

    const URL: &str = "http://pg:8080/query";
    const SENT: &[(&str, &str)] = &[
        ("x-mokeql-connector-name", "app:pg"),
        ("x-example-version", "0.1.0"),
    ];
    const BODY: &str = r#"{"collection":"Album"}"#;

    #[test]
    fn trace_identity_is_left_out() {
        let a = key_with(
            0,
            URL,
            SENT,
            &[
                ("traceparent", "00-aaaa-01"),
                ("x-b3-traceid", "aaaa"),
                ("b3", "aaaa-1"),
            ],
            BODY,
        );
        let b = key_with(
            0,
            URL,
            SENT,
            &[
                ("traceparent", "00-bbbb-01"),
                ("x-b3-traceid", "bbbb"),
                ("tracestate", "x=y"),
                ("traceresponse", "00-bbbb-cccc-01"),
            ],
            BODY,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn every_other_part_tells_keys_apart() {
        let base = key_with(0, URL, SENT, &[("baggage", "user=1")], BODY);
        let others = [
            key_with(1, URL, SENT, &[("baggage", "user=1")], BODY),
            key_with(
                0,
                "http://pg:8081/query",
                SENT,
                &[("baggage", "user=1")],
                BODY,
            ),
            key_with(
                0,
                URL,
                &[
                    ("x-mokeql-connector-name", "app:other"),
                    ("x-example-version", "0.1.0"),
                ],
                &[("baggage", "user=1")],
                BODY,
            ),
            key_with(
                0,
                URL,
                &[
                    ("x-mokeql-connector-name", "app:pg"),
                    ("x-example-version", "0.2.0"),
                ],
                &[("baggage", "user=1")],
                BODY,
            ),
            key_with(0, URL, SENT, &[("baggage", "user=2")], BODY),
            key_with(0, URL, SENT, &[], BODY),
            key_with(
                0,
                URL,
                SENT,
                &[("baggage", "user=1")],
                r#"{"collection":"Artist"}"#,
            ),
        ];
        for other in others {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn parts_do_not_run_into_each_other() {
        let base = key_with(0, URL, &[("x-a", "12"), ("x-b", "3")], &[], BODY);
        let others = [
            // A byte moved from a value to the next name, or from a name to its value.
            key_with(0, URL, &[("x-a", "1"), ("2x-b", "3")], &[], BODY),
            key_with(0, URL, &[("x-a1", "2"), ("x-b", "3")], &[], BODY),
            // From the URL to the first name.
            key_with(
                0,
                "http://pg:8080/quer",
                &[("yx-a", "12"), ("x-b", "3")],
                &[],
                BODY,
            ),
            // Two headers against one whose value spells out the second.
            key_with(0, URL, &[("x-a", "12x-b3")], &[], BODY),
        ];
        for other in others {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn an_unknown_header_is_in_the_key() {
        let a = key_with(0, URL, SENT, &[("x-new-propagator", "1")], BODY);
        let b = key_with(0, URL, SENT, &[("x-new-propagator", "2")], BODY);
        assert_ne!(a, b);
    }
}
