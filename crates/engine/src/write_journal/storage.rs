//! One worker owns both file locks. A timeout abandons the worker and
//! irrevocably disables its sender, even if a stalled fsync later succeeds.
use super::{Error, Outcome, Record};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(super) const DEADLINE: Duration = Duration::from_secs(2);
pub(super) const MAX_LINE: usize = 16 * 1024;

pub(super) struct Writer {
    sender: Option<SyncSender<Vec<u8>>>,
    ack: Receiver<bool>,
    worker: Option<JoinHandle<()>>,
}

impl Writer {
    pub(super) fn open(log: &Path, checkpoint: &Path) -> Result<(Self, Option<Record>), Error> {
        let (log, checkpoint) = (log.to_owned(), checkpoint.to_owned());
        let (ready, startup) = sync_channel(1);
        let (sender, requests) = sync_channel::<Vec<u8>>(1);
        let (reply, ack) = sync_channel(1);
        let worker = thread::Builder::new()
            .spawn(move || {
                let Ok((mut files, pending)) = Files::open(&log, &checkpoint, Kind::Write) else {
                    return;
                };
                if ready.send(pending).is_err() {
                    return;
                }
                for line in requests {
                    let ok = files.append(&line).is_ok();
                    if !ok {
                        drop(files);
                        let _ = reply.send(false);
                        return;
                    }
                    if reply.send(true).is_err() {
                        return;
                    }
                }
            })
            .map_err(|_| Error::fault())?;
        let pending = startup
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| Error::fault())?;
        Ok((
            Self {
                sender: Some(sender),
                ack,
                worker: Some(worker),
            },
            pending,
        ))
    }

    pub(super) fn append(&mut self, record: &Record) -> Result<(), Error> {
        let mut line = serde_json::to_vec(record).map_err(|_| Error::fault())?;
        line.push(b'\n');
        if line.len() > MAX_LINE {
            return Err(Error::fault());
        }
        let sender = self.sender.take().ok_or_else(Error::fault)?;
        if sender.try_send(line).is_err() || self.ack.recv_timeout(DEADLINE) != Ok(true) {
            return Err(Error::fault());
        }
        self.sender = Some(sender);
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Only join an idle worker. A timed-out worker retains both locks
        // until its syscall completes.
        if self.sender.take().is_some()
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Write,
    Access,
}

pub(super) struct Files {
    log_path: PathBuf,
    checkpoint_path: PathBuf,
    log: File,
    checkpoint: File,
    bytes: u64,
    checkpoints: u64,
    torn: bool,
}

fn locked(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let file = OpenOptions::new().read(true).append(true).open(path)?;
    verify_file(path, &file, file.metadata()?.len())?;
    file.try_lock()?;
    Ok(file)
}

#[cfg(unix)]
fn verify_file(path: &Path, file: &File, length: u64) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let named = path.symlink_metadata()?;
    let locked = file.metadata()?;
    if !named.is_file()
        || named.dev() != locked.dev()
        || named.ino() != locked.ino()
        || locked.uid() != rustix::process::geteuid().as_raw()
        || locked.nlink() != 1
        || locked.mode() & 0o077 != 0
        || locked.len() != length
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_file(_: &Path, _: &File, _: u64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

impl Files {
    pub(super) fn open(
        log_path: &Path,
        checkpoint_path: &Path,
        kind: Kind,
    ) -> io::Result<(Self, Option<Record>)> {
        let log = locked(log_path)?;
        let checkpoint = locked(checkpoint_path)?;
        let (bytes, checkpoints, torn, pending) =
            Self::scan(&log, &checkpoint, checkpoint.metadata()?.len(), kind)?;
        Ok((
            Self {
                log_path: log_path.to_owned(),
                checkpoint_path: checkpoint_path.to_owned(),
                log,
                checkpoint,
                bytes,
                checkpoints,
                torn,
            },
            pending,
        ))
    }

    /// Freeze the committed prefix, not the writer. Independent read handles
    /// let a reload scan it without queuing appends behind the scan.
    pub(super) fn access_validation(
        &self,
    ) -> io::Result<impl FnOnce() -> io::Result<()> + Send + 'static> {
        self.verify()?;
        let log = File::open(&self.log_path)?;
        let checkpoint = File::open(&self.checkpoint_path)?;
        self.verify()?;
        let (bytes, checks) = (self.bytes, self.checkpoints);
        Ok(move || {
            let (seen, ..) = Self::scan(log.take(bytes), &checkpoint, checks, Kind::Access)?;
            if seen != bytes {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        })
    }

    fn scan(
        log: impl Read,
        checkpoint: &File,
        available: u64,
        kind: Kind,
    ) -> io::Result<(u64, u64, bool, Option<Record>)> {
        let mut checks = BufReader::new(checkpoint);
        let mut reader = BufReader::new(log);
        let mut line = Vec::new();
        let mut pending = None;
        let mut bytes = 0;
        let mut checkpoints = 0;
        let mut torn = false;
        loop {
            line.clear();
            let count = reader
                .by_ref()
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            if available < checkpoints + 32 && pending.is_some() {
                // A crash can leave part or all of the outcome without its
                // checkpoint. Expose only the last verified intent. Never
                // truncate, trust the tail, or append until operator repair.
                torn = true;
                Error::fault();
                break;
            }
            let mut digest = [0; 32];
            checks.read_exact(&mut digest)?;
            if count > MAX_LINE
                || !line.ends_with(b"\n")
                || blake3::hash(&line).as_bytes() != &digest
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            match kind {
                Kind::Write => {
                    let record: Record = serde_json::from_slice(&line)?;
                    if !matches!(record.outcome, Outcome::Denied) {
                        pending = record.still_open().then_some(record);
                    }
                }
                Kind::Access => {
                    serde_json::from_slice::<super::access::Record>(&line)?;
                }
            }
            bytes += count as u64;
            checkpoints += 32;
        }
        if !torn && available != checkpoints {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((bytes, checkpoints, torn, pending))
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        if self.torn {
            return Err(io::ErrorKind::InvalidData.into());
        }
        verify_file(&self.log_path, &self.log, self.bytes)?;
        verify_file(&self.checkpoint_path, &self.checkpoint, self.checkpoints)
    }

    pub(super) fn append(&mut self, line: &[u8]) -> io::Result<()> {
        self.verify()?;
        self.log.write_all(line)?;
        self.log.sync_all()?;
        self.checkpoint.write_all(blake3::hash(line).as_bytes())?;
        self.checkpoint.sync_all()?;
        self.bytes += line.len() as u64;
        self.checkpoints += 32;
        self.verify()
    }
}

#[cfg(all(test, unix))]
#[test]
fn access_reload_scans_only_the_committed_prefix() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let checkpoint = tempfile::NamedTempFile::new().unwrap();
    let (mut files, _) = Files::open(log.path(), checkpoint.path(), Kind::Access).unwrap();
    let validate = files.access_validation().unwrap();
    // A later invalid record is outside the snapshot but fails a new scan.
    files.append(b"{}\n").unwrap();
    validate().unwrap();
    assert!(files.access_validation().unwrap()().is_err());
}
