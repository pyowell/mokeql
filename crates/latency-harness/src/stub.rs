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
        let stalled = Arc::new(AtomicBool::new(false));
        let flag = stalled.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (count, flag) = (count.clone(), flag.clone());
                tokio::spawn(serve(stream, mode, count, flag));
            }
        });
        Self { url, stalled }
    }

    /// Whether the stall happened.
    pub fn stalled(&self) -> bool {
        self.stalled.load(Ordering::Relaxed)
    }
}

async fn serve(mut stream: TcpStream, mode: Mode, count: Arc<AtomicU64>, stalled: Arc<AtomicBool>) {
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
