//! A private connection is the lease. One task owns all I/O so cancellation
//! cannot leave a partial frame for a later reader. The owner fence only
//! publishes a decision into a prepared channel, never waits on the socket.
use super::{Connector, Failure, Lease, Renewal, Reply};
use crate::ndc::limits;
use std::{
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{OwnedSemaphorePermit, mpsc, oneshot},
    time::{Instant, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;

const IO: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(super) struct Local {
    base: reqwest::Url,
    path: PathBuf,
}

impl Local {
    pub(super) fn new(base: &reqwest::Url, directory: &Path) -> Self {
        Self {
            base: base.clone(),
            path: directory.join("leases.sock"),
        }
    }
}

struct Fence {
    start: Instant,
    deadline: AtomicU64,
    ended: CancellationToken,
}

impl Fence {
    fn set(&self, expires: Instant) {
        self.deadline.store(
            u64::try_from((expires - self.start).as_millis()).unwrap_or(0),
            Ordering::Release,
        );
    }

    fn expires(&self) -> Instant {
        self.start + Duration::from_millis(self.deadline.load(Ordering::Acquire))
    }

    fn live(&self) -> bool {
        !self.ended.is_cancelled() && Instant::now() < self.expires()
    }
}

struct Session {
    fence: Arc<Fence>,
    requests: mpsc::Sender<Request>,
}

enum Request {
    Append(u32, Vec<u8>, oneshot::Sender<()>),
    Page {
        range: Range<u32>,
        capacity: usize,
        reply: oneshot::Sender<Vec<u8>>,
    },
    Prepare(oneshot::Sender<(oneshot::Sender<()>, Instant)>),
}

impl Connector for Local {
    fn create<'a>(
        &'a self,
        prefix: &'a [u8],
        permit: OwnedSemaphorePermit,
    ) -> Reply<'a, Arc<dyn Lease>> {
        Box::pin(async move {
            let (requests, receiver) = mpsc::channel(1);
            let (ready, created) = oneshot::channel();
            let fence = Arc::new(Fence {
                start: Instant::now(),
                deadline: AtomicU64::new(0),
                ended: CancellationToken::new(),
            });
            let session = Session {
                fence: fence.clone(),
                requests,
            };
            let local = self.clone();
            let prefix = prefix.to_vec();
            tokio::spawn(async move {
                let _permit = permit;
                let mut stream = None;
                tokio::select! {
                    biased;
                    () = fence.ended.cancelled() => (),
                    _ = local.run(&mut stream, &fence, prefix, ready, receiver) => (),
                }
                fence.ended.cancel();
                // EOF acknowledges disposal. Never pool or reconnect a lost stream.
                if let Some(mut socket) = stream {
                    let _ = timeout(IO, async {
                        let _ = socket.shutdown().await;
                        let _ = tokio::io::copy(&mut socket, &mut tokio::io::sink()).await;
                    })
                    .await;
                }
            });
            created.await.map_err(|_| Failure)?;
            Ok(Arc::new(session) as Arc<dyn Lease>)
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.release();
    }
}

impl Lease for Session {
    fn live(&self) -> bool {
        self.fence.live()
    }

    fn release(&self) {
        self.fence.ended.cancel();
    }

    fn append<'a>(&'a self, ordinal: usize, row: &'a [u8]) -> Reply<'a, ()> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.requests
                .send(Request::Append(number(ordinal)?, row.to_vec(), tx))
                .await
                .map_err(|_| Failure)?;
            rx.await.map_err(|_| Failure)
        })
    }

    fn ordered_page<'a>(&'a self, range: Range<usize>, output: &'a mut [u8]) -> Reply<'a, usize> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.requests
                .send(Request::Page {
                    range: number(range.start)?..number(range.end)?,
                    capacity: output.len(),
                    reply: tx,
                })
                .await
                .map_err(|_| Failure)?;
            let bytes = rx.await.map_err(|_| Failure)?;
            output
                .get_mut(..bytes.len())
                .ok_or(Failure)?
                .copy_from_slice(&bytes);
            Ok(bytes.len())
        })
    }

    fn prepare_renewal(&self) -> Reply<'_, Renewal<'_>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.requests
                .send(Request::Prepare(tx))
                .await
                .map_err(|_| Failure)?;
            let (commit, until) = rx.await.map_err(|_| Failure)?;
            let renew: Renewal<'_> = Box::new(move || {
                if !self.live() || Instant::now() >= until {
                    return Err(Failure);
                }
                commit.send(()).map_err(|()| Failure)
            });
            Ok(renew)
        })
    }
}

fn number(n: usize) -> Result<u32, Failure> {
    u32::try_from(n).map_err(|_| Failure)
}

impl Local {
    async fn run(
        &self,
        stream: &mut Option<UnixStream>,
        fence: &Fence,
        prefix: Vec<u8>,
        ready: oneshot::Sender<()>,
        mut requests: mpsc::Receiver<Request>,
    ) -> Option<()> {
        let ttl = timeout(IO, async {
            let _send = limits::acquire(&self.base).await;
            // Refuse a public directory, symlink or different socket owner
            // before handing the connector any authorized row bytes.
            let dir = tokio::fs::symlink_metadata(self.path.parent()?)
                .await
                .ok()?;
            if !dir.is_dir() || dir.mode() & 0o777 != 0o700 {
                return None;
            }
            let socket = stream.insert(UnixStream::connect(&self.path).await.ok()?);
            if socket.peer_cred().ok()?.uid() != dir.uid() {
                return None;
            }
            write_frame(socket, &prefix).await?;
            let seconds = socket.read_u32().await.ok()?;
            (1..=86400)
                .contains(&seconds)
                .then(|| Duration::from_secs(u64::from(seconds)))
        })
        .await
        .ok()??;
        drop(prefix);
        fence.set(fence.start + ttl);
        if !fence.live() {
            return None;
        }
        ready.send(()).ok()?;
        let socket = stream.as_mut()?;
        loop {
            let request = tokio::select! {
                biased;
                () = tokio::time::sleep_until(fence.expires()) => return None,
                // EOF or an unsolicited byte permanently loses the lease.
                _ = socket.read_u8() => return None,
                next = requests.recv() => next?,
            };
            let until = fence.expires().min(Instant::now() + IO);
            timeout_at(until, async {
                let _send = limits::acquire(&self.base).await;
                match request {
                    Request::Append(ordinal, row, tx) => {
                        socket.write_u8(b'A').await.ok()?;
                        socket.write_u32(ordinal).await.ok()?;
                        write_frame(socket, &row).await?;
                        ack(socket).await?;
                        tx.send(()).ok()?;
                    }
                    Request::Page {
                        range,
                        capacity,
                        reply,
                    } => {
                        socket.write_u8(b'P').await.ok()?;
                        socket.write_u32(range.start).await.ok()?;
                        socket.write_u32(range.end).await.ok()?;
                        let len = socket.read_u32().await.ok()? as usize;
                        if len > capacity {
                            return None;
                        }
                        let mut bytes = vec![0; len];
                        socket.read_exact(&mut bytes).await.ok()?;
                        let _ = reply.send(bytes);
                    }
                    Request::Prepare(tx) => {
                        socket.write_u8(b'R').await.ok()?;
                        ack(socket).await?;
                        let (commit, decision) = oneshot::channel();
                        let _ = tx.send((commit, until));
                        let committed = tokio::select! {
                            biased;
                            _ = socket.read_u8() => return None,
                            result = decision => result.is_ok(),
                        };
                        if committed {
                            let now = Instant::now();
                            socket.write_u8(b'C').await.ok()?;
                            ack(socket).await?;
                            fence.set(now + ttl);
                        } else {
                            socket.write_u8(b'-').await.ok()?;
                        }
                    }
                }
                Some(())
            })
            .await
            .ok()??;
        }
    }
}

async fn write_frame(socket: &mut UnixStream, bytes: &[u8]) -> Option<()> {
    socket.write_u32(number(bytes.len()).ok()?).await.ok()?;
    socket.write_all(bytes).await.ok()
}

async fn ack(socket: &mut UnixStream) -> Option<()> {
    (socket.read_u8().await.ok()? == b'+').then_some(())
}
