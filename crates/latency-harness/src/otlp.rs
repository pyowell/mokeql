//! A minimal OTLP/gRPC trace receiver: the engine exports its spans to it
//! (`--otlp-endpoint`), and it keeps the name, start and end of the spans of
//! the traces the client sampled, by trace id. Nothing else of OTLP is
//! implemented; spans of other traces are counted and dropped.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{
    TraceService, TraceServiceServer,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;

use crate::stages::{ROOT_SPANS, SpanRecord};

/// Batches of up to `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` spans; tonic's default
/// limit of 4 MiB is too small for a large batch.
const MAX_MESSAGE: usize = 256 * 1024 * 1024;

/// Which traces to keep: those whose id has these high 64 bits (the client
/// puts its own random prefix in every trace id it samples).
#[derive(Debug, Clone, Copy)]
pub struct Keep {
    pub prefix: u64,
}

impl Keep {
    fn wants(self, trace_id: u128) -> bool {
        u64::try_from(trace_id >> 64).is_ok_and(|high| high == self.prefix)
    }
}

#[derive(Debug)]
struct Collector {
    keep: Keep,
    traces: Mutex<HashMap<u128, Vec<SpanRecord>>>,
    kept: AtomicU64,
    dropped: AtomicU64,
    /// Roots received: a trace is whole once its root has arrived (the root
    /// ends last, after the response is written).
    roots: AtomicU64,
    last: Mutex<Instant>,
}

/// The gRPC service, around the shared collector.
struct Service(Arc<Collector>);

#[tonic::async_trait]
impl TraceService for Service {
    async fn export(
        &self,
        request: tonic::Request<ExportTraceServiceRequest>,
    ) -> Result<tonic::Response<ExportTraceServiceResponse>, tonic::Status> {
        self.0.add(request.into_inner());
        Ok(tonic::Response::new(ExportTraceServiceResponse::default()))
    }
}

impl Collector {
    fn add(&self, request: ExportTraceServiceRequest) {
        let mut kept = 0;
        let mut dropped = 0;
        let mut roots = 0;
        {
            let mut traces = self
                .traces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for span in request
                .resource_spans
                .into_iter()
                .flat_map(|r| r.scope_spans)
                .flat_map(|s| s.spans)
            {
                let Ok(id) = <[u8; 16]>::try_from(span.trace_id.as_slice()) else {
                    dropped += 1;
                    continue;
                };
                let trace_id = u128::from_be_bytes(id);
                if !self.keep.wants(trace_id) {
                    dropped += 1;
                    continue;
                }
                kept += 1;
                if ROOT_SPANS.contains(&span.name.as_str()) {
                    roots += 1;
                }
                traces.entry(trace_id).or_default().push(SpanRecord {
                    name: span.name,
                    start_ns: span.start_time_unix_nano,
                    end_ns: span.end_time_unix_nano,
                });
            }
        }
        self.kept.fetch_add(kept, Ordering::Relaxed);
        self.dropped.fetch_add(dropped, Ordering::Relaxed);
        self.roots.fetch_add(roots, Ordering::Relaxed);
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
    }
}

/// What the receiver got.
#[derive(Debug, Default)]
pub struct Received {
    pub traces: HashMap<u128, Vec<SpanRecord>>,
    /// Spans of the kept traces.
    pub spans: u64,
    /// Spans of other traces, and spans without a valid trace id.
    pub dropped: u64,
}

/// A running receiver; [`Receiver::finish`] stops it.
pub struct Receiver {
    collector: Arc<Collector>,
    addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<Result<(), tonic::transport::Error>>,
}

impl Receiver {
    /// Listens on `addr` (port 0 for any free port) and serves OTLP/gRPC
    /// trace exports on the current Tokio runtime.
    pub async fn start(addr: SocketAddr, keep: Keep) -> anyhow::Result<Self> {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("the OTLP receiver could not listen on {addr}"))?;
        let addr = listener.local_addr()?;
        let collector = Arc::new(Collector {
            keep,
            traces: Mutex::new(HashMap::new()),
            kept: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            roots: AtomicU64::new(0),
            last: Mutex::new(Instant::now()),
        });
        let service = TraceServiceServer::new(Service(collector.clone()))
            .max_decoding_message_size(MAX_MESSAGE);
        let (shutdown, signal) = oneshot::channel::<()>();
        let task = tokio::spawn(Server::builder().serve_with_incoming_shutdown(
            service,
            TcpIncoming::from(listener),
            async {
                let _ = signal.await;
            },
        ));
        Ok(Self {
            collector,
            addr,
            shutdown,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Waits until `roots` root spans have arrived, or no span has arrived
    /// for `quiet`, or `max` has passed, whichever comes first.
    pub async fn wait_for_roots(&self, roots: u64, quiet: Duration, max: Duration) {
        let started = Instant::now();
        loop {
            if self.collector.roots.load(Ordering::Relaxed) >= roots {
                return;
            }
            let last = *self
                .collector
                .last
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            if now.duration_since(started) >= max
                || (now.duration_since(last) >= quiet && now.duration_since(started) >= quiet)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stops the receiver and returns what it got.
    pub async fn finish(self) -> Received {
        let _ = self.shutdown.send(());
        let _ = self.task.await;
        let traces = std::mem::take(
            &mut *self
                .collector
                .traces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        Received {
            traces,
            spans: self.collector.kept.load(Ordering::Relaxed),
            dropped: self.collector.dropped.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
    use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};

    fn span(trace_id: u128, name: &str, start: u64, end: u64) -> Span {
        Span {
            trace_id: trace_id.to_be_bytes().to_vec(),
            span_id: vec![1; 8],
            name: name.into(),
            start_time_unix_nano: start,
            end_time_unix_nano: end,
            ..Span::default()
        }
    }

    /// An exporter's request reaches the receiver over gRPC; spans of the
    /// sampled traces are kept by trace id, the rest dropped.
    #[tokio::test]
    async fn exported_spans_are_kept_by_trace() {
        let prefix = 0xfeed_u64;
        let ours = (u128::from(prefix) << 64) | 7;
        let theirs = (1_u128 << 64) | 7;
        let receiver = Receiver::start("127.0.0.1:0".parse().unwrap(), Keep { prefix })
            .await
            .unwrap();
        let mut client = TraceServiceClient::connect(format!("http://{}", receiver.local_addr()))
            .await
            .unwrap();
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![ScopeSpans {
                    spans: vec![
                        span(ours, "parse", 10, 25),
                        span(theirs, "parse", 10, 25),
                        span(ours, "/graphql", 0, 100),
                        Span {
                            trace_id: vec![1, 2, 3],
                            ..Span::default()
                        },
                    ],
                    ..ScopeSpans::default()
                }],
                ..ResourceSpans::default()
            }],
        };
        client.export(request).await.unwrap();
        // The root has arrived, so this returns at once.
        receiver
            .wait_for_roots(1, Duration::from_secs(5), Duration::from_secs(5))
            .await;
        let received = receiver.finish().await;
        assert_eq!((received.spans, received.dropped), (2, 2));
        assert_eq!(received.traces.len(), 1);
        assert_eq!(
            received.traces[&ours],
            [
                SpanRecord {
                    name: "parse".into(),
                    start_ns: 10,
                    end_ns: 25
                },
                SpanRecord {
                    name: "/graphql".into(),
                    start_ns: 0,
                    end_ns: 100
                }
            ]
        );
    }

    #[tokio::test]
    async fn waiting_ends_when_nothing_arrives() {
        let receiver = Receiver::start("127.0.0.1:0".parse().unwrap(), Keep { prefix: 1 })
            .await
            .unwrap();
        let started = Instant::now();
        receiver
            .wait_for_roots(1, Duration::from_millis(300), Duration::from_secs(10))
            .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(receiver.finish().await.traces.is_empty());
    }
}
