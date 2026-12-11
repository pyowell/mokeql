//! A stub engine for the offline tests: HTTP/1.1 keep-alive on a local
//! port, answering every POST at once with `{"data":{"ok":true}}`, except
//! as its [`Mode`] says.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone, Copy)]
pub enum Mode {
    /// Every request answered at once.
    Ok,
    /// Request number `at` (from 1, over all connections) waits `ms` first.
    StallOnce { at: u64, ms: u64 },
    /// Every `n`th request is answered `503`.
    ShedEvery(u64),
    /// At most this many connections open at once, as the engine's
    /// connection bound (ADR 0020 section 4): a connection past it gets its
    /// first request answered `503` with the reason `connection_bound`, and
    /// is closed.
    Bound(u64),
}

pub struct Stub {
    pub url: String,
    stalled: Arc<AtomicBool>,
}

impl Stub {
    pub async fn start(mode: Mode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicU64::new(0));
        let open = Arc::new(AtomicU64::new(0));
        let stalled = Arc::new(AtomicBool::new(false));
        let flag = stalled.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (count, flag, open) = (count.clone(), flag.clone(), open.clone());
                let refuse =
                    matches!(mode, Mode::Bound(bound) if open.load(Ordering::Relaxed) >= bound);
                open.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    serve(stream, mode, refuse, count, flag).await;
                    open.fetch_sub(1, Ordering::Relaxed);
                });
            }
        });
        Self { url, stalled }
    }

    /// Whether the stall happened.
    pub fn stalled(&self) -> bool {
        self.stalled.load(Ordering::Relaxed)
    }
}

async fn serve(
    mut stream: TcpStream,
    mode: Mode,
    refuse: bool,
    count: Arc<AtomicU64>,
    stalled: Arc<AtomicBool>,
) {
    let _ = stream.set_nodelay(true);
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        // The head.
        let head_end = loop {
            if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]).to_ascii_lowercase();
        let length: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        while buffer.len() < head_end + length {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            }
        }
        buffer.drain(..head_end + length);
        if refuse {
            let body = r#"{"errors":[{"message":"connection bound"}]}"#;
            let response = format!(
                "HTTP/1.1 503 Service Unavailable\r\nretry-after: 1\r\n{}: {}\r\n\
                 connection: close\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\n\r\n{body}",
                mokeql_brand::OVERLOAD_REASON_HEADER,
                crate::open_loop::CONNECTION_BOUND,
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
            return;
        }
        let n = count.fetch_add(1, Ordering::Relaxed) + 1;
        let (status, body) = match mode {
            Mode::ShedEvery(every) if n.is_multiple_of(every) => (
                "503 Service Unavailable\r\nretry-after: 1",
                r#"{"errors":[{"message":"overloaded"}]}"#,
            ),
            Mode::StallOnce { at, ms } if n == at => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                stalled.store(true, Ordering::Relaxed);
                ("200 OK", r#"{"data":{"ok":true}}"#)
            }
            _ => ("200 OK", r#"{"data":{"ok":true}}"#),
        };
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(response.as_bytes()).await.is_err() {
            return;
        }
    }
}
