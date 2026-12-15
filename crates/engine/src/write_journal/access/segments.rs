//! One writer owns the open pair throughout rotation. The protected head
//! records the next safe action before either open file can be reused.
use super::super::storage::{Files, Kind, locked, verify_file};
use super::{Failure, Health, SEGMENT_BYTES};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

type Digest = [u8; 32];
const HEADER: usize = size_of::<u64>() + size_of::<Digest>();
const MAX_HEAD: u64 = 2048;

fn require(valid: bool) -> io::Result<()> {
    if valid {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options
        .create_new(true)
        .read(true)
        .append(true)
        .open(path)?;
    verify_file(path, &file, 0)?;
    Ok(file)
}

fn sync_parent(path: &Path) -> io::Result<()> {
    File::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    ino: u64,
    len: u64,
    changed: (i64, i64),
}

#[cfg(unix)]
fn stamp(path: &Path, file: &File) -> io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt as _;
    let m = file.metadata()?;
    verify_file(path, file, m.len())?;
    let changed = (m.ctime(), m.ctime_nsec());
    #[cfg(test)]
    let changed = TEST_CTIME.get().unwrap_or(changed);
    Ok(Stamp {
        ino: m.ino(),
        len: m.len(),
        changed,
    })
}

#[cfg(not(unix))]
fn stamp(_: &Path, _: &File) -> io::Result<Stamp> {
    Err(io::ErrorKind::Unsupported.into())
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Tip {
    file: Stamp,
    start: u64,
    digest: Digest,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Head {
    Copy {
        previous: Option<Tip>,
        digest: Digest,
    },
    Clear(Tip),
    Ready(Tip),
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum Interrupt {
    Copy,
    Clear,
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_CTIME: std::cell::Cell<Option<(i64, i64)>> = const { std::cell::Cell::new(None) };
    // Count the writer's reads independently of any background pass.
    pub(super) static FRAME_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // Armed by the access worker's existing fault injector.
    pub(super) static INTERRUPT: std::cell::Cell<Option<Interrupt>> = const { std::cell::Cell::new(None) };
}

impl Head {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => require(result?.is_file())?,
        }
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        require((33..=MAX_HEAD).contains(&len))?;
        verify_file(path, &file, len)?;
        let mut bytes = vec![0; usize::try_from(len).unwrap()];
        (&file).read_exact(&mut bytes)?;
        let (sum, json) = bytes.split_at(32);
        require(blake3::hash(json).as_bytes() == sum)?;
        Ok(Some(serde_json::from_slice(json)?))
    }
}

fn frame(previous: Option<Tip>, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER + data.len());
    bytes.extend_from_slice(&(data.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&previous.map_or([0; 32], |t| t.digest));
    bytes.extend_from_slice(data);
    bytes
}

fn read_frame(file: &mut File, remaining: u64) -> io::Result<Vec<u8>> {
    #[cfg(test)]
    FRAME_READS.set(FRAME_READS.get() + 1);
    let mut length = [0; 8];
    file.read_exact(&mut length)?;
    let len = u64::from_le_bytes(length);
    require((1..=SEGMENT_BYTES).contains(&len) && len + HEADER as u64 <= remaining)?;
    let mut bytes = vec![0; usize::try_from(len).unwrap() + HEADER];
    bytes[..8].copy_from_slice(&length);
    file.read_exact(&mut bytes[8..])?;
    Ok(bytes)
}

fn latest(file: &mut File, tip: Tip) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(tip.start))?;
    let remaining = tip
        .file
        .len
        .checked_sub(tip.start)
        .ok_or(io::ErrorKind::InvalidData)?;
    let bytes = read_frame(file, remaining)?;
    require(bytes.len() as u64 == remaining && blake3::hash(&bytes).as_bytes() == &tip.digest)?;
    Ok(bytes)
}

fn verify_chain(mut file: File, tip: Tip, owner: &std::sync::Weak<Mutex<Scrub>>) -> io::Result<()> {
    file.rewind()?;
    let mut previous = [0; 32];
    let mut remaining = tip.file.len;
    while remaining > 0 {
        // Retiring the last generation also retires its background scan.
        if owner.strong_count() == 0 {
            return Ok(());
        }
        let bytes = read_frame(&mut file, remaining)?;
        require(bytes[8..HEADER] == previous)?;
        previous = *blake3::hash(&bytes).as_bytes();
        remaining -= bytes.len() as u64;
    }
    require(previous == tip.digest)
}

#[derive(Default)]
struct Scrub {
    running: bool,
    failed: bool,
    verified: Option<Tip>,
}

#[derive(Debug, thiserror::Error)]
#[error("access archive verification pending")]
struct PendingVerification;

enum Check {
    History,
    Copy,
    Clear,
}

pub(super) struct Segments {
    // Retire the cleanup task before releasing the pair's locks.
    temp: Arc<Mutex<PathBuf>>,
    active: Files,
    kind: Kind,
    archive: PathBuf,
    anchor: PathBuf,
    head: Option<Head>,
    scrub: Arc<Mutex<Scrub>>,
    health: Arc<Mutex<Health>>,
}

impl Segments {
    pub(super) fn open(
        log: &Path,
        checkpoint: &Path,
        kind: Kind,
        health: &Arc<Mutex<Health>>,
    ) -> io::Result<Self> {
        let active = Files::lock(log, checkpoint, kind)?;
        let anchor = sibling(checkpoint, ".head");
        let mut segments = Self {
            temp: Arc::default(),
            active,
            kind,
            archive: sibling(log, ".sealed"),
            head: Head::read(&anchor)?,
            anchor,
            scrub: Arc::default(),
            health: health.clone(),
        };
        if let Err(error) = segments.recover() {
            // Keep both locks and the verifier alive. Only this specific
            // condition can defer startup validation to a recovery trial.
            if !error
                .get_ref()
                .is_some_and(|e| e.is::<PendingVerification>())
            {
                return Err(error);
            }
            health.lock().unwrap().fail(Failure::Validation);
        }
        segments.clean_abandoned_heads();
        Ok(segments)
    }

    // Directory size must not affect foreground recovery. Only the
    // reserved, canonical UUID names of prior writers are candidates.
    fn clean_abandoned_heads(&self) {
        let current = Arc::downgrade(&self.temp);
        let prefix = sibling(&self.anchor, ".");
        let _ = std::thread::Builder::new().spawn(move || {
            let Ok(entries) = std::fs::read_dir(prefix.parent().unwrap()) else {
                return;
            };
            let name = prefix.file_name().unwrap().as_encoded_bytes();
            for entry in entries.flatten() {
                if current.strong_count() == 0 {
                    return;
                }
                let filename = entry.file_name();
                let Some(suffix) = filename.as_encoded_bytes().strip_prefix(name) else {
                    continue;
                };
                let Ok(id) = uuid::Uuid::try_parse_ascii(suffix) else {
                    continue;
                };
                let path = entry.path();
                if id.get_version_num() != 4
                    || id.to_string().as_bytes() != suffix
                    || current
                        .upgrade()
                        .is_none_or(|temp| *temp.lock().unwrap() == path)
                {
                    continue;
                }
                if let Ok(file) = locked(&path)
                    && file.metadata().is_ok_and(|m| m.len() <= MAX_HEAD)
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        });
    }

    fn publish(&mut self, head: Head) -> io::Result<()> {
        // A failed unlink must not prevent the next recovery attempt.
        let temp = sibling(&self.anchor, &format!(".{}", uuid::Uuid::new_v4()));
        self.temp.lock().unwrap().clone_from(&temp);
        let mut file = create(&temp)?;
        let result = (|| {
            let json = serde_json::to_vec(&head)?;
            file.write_all(blake3::hash(&json).as_bytes())?;
            file.write_all(&json)?;
            file.sync_all()?;
            std::fs::rename(&temp, &self.anchor)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result?;
        self.head = Some(head);
        sync_parent(&self.anchor)?;
        #[cfg(test)]
        if matches!(
            (head, INTERRUPT.get()),
            (Head::Copy { .. }, Some(Interrupt::Copy)) | (Head::Clear(_), Some(Interrupt::Clear))
        ) {
            INTERRUPT.set(None);
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    fn check_head(&self) -> io::Result<Option<Tip>> {
        require(Head::read(&self.anchor)? == self.head)?;
        match self.head {
            None => {
                require(
                    matches!(self.archive.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
                )?;
                Ok(None)
            }
            Some(Head::Ready(tip)) => Ok(Some(tip)),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    fn history(&mut self) -> io::Result<()> {
        let Some(tip) = self.check_head()? else {
            return Ok(());
        };
        let mut file = locked(&self.archive)?;
        let current = stamp(&self.archive, &file)?;
        // Even an empty open pair has a schema once it has rotated.
        let frame = latest(&mut file, tip)?;
        self.kind
            .validate(frame[HEADER..].split(|b| *b == b'\n').next().unwrap())?;
        let verified = self.validate_stamp(tip, current, Check::History)?;
        if verified != tip {
            self.publish(Head::Ready(verified))?;
        }
        Ok(())
    }

    fn validate_stamp(&self, tip: Tip, current: Stamp, check: Check) -> io::Result<Tip> {
        // Only Copy may have an uncommitted suffix. Its caller bounds
        // that suffix against the durable intent before reaching here.
        require(current.ino == tip.file.ino)?;
        require(matches!(check, Check::Copy) || current.len == tip.file.len)?;
        let candidate = Tip {
            file: current,
            ..tip
        };
        // Restoring permissions also changes ctime. Only a full pass on
        // this exact inode, length and change time can authorize a refresh.
        if candidate != tip && self.scrub.lock().unwrap().verified == Some(candidate) {
            require(stamp(&self.archive, &File::open(&self.archive)?)? == current)?;
            return Ok(candidate);
        }
        // Use an independent descriptor so the scan neither shares the
        // append cursor nor holds the archive lock across rotations.
        let mut scrub = self.scrub.lock().unwrap();
        let history = matches!(check, Check::History) && tip.start != 0;
        if !scrub.running && (history || candidate != tip || scrub.failed) {
            let reader = File::open(&self.archive)?;
            require(stamp(&self.archive, &reader)? == current)?;
            let status = Arc::downgrade(&self.scrub);
            let health = self.health.clone();
            std::thread::Builder::new().spawn(move || {
                // Authenticate the committed prefix only. Bind that result
                // to the stamp of the entire file, including a partial copy.
                let failed = verify_chain(reader, tip, &status).is_err();
                let Some(status) = status.upgrade() else {
                    return;
                };
                let mut state = status.lock().unwrap();
                state.running = false;
                state.failed = failed;
                state.verified = (!failed).then_some(candidate);
                #[cfg(test)]
                {
                    health.lock().unwrap().chain_valid = Some(!failed);
                }
                if failed {
                    health.lock().unwrap().fail(Failure::Validation);
                }
            })?;
            scrub.running = true;
        }
        if candidate != tip {
            return Err(io::Error::other(PendingVerification));
        }
        require(!scrub.failed)?;
        Ok(tip)
    }

    pub(super) fn recover(&mut self) -> io::Result<()> {
        require(Head::read(&self.anchor)? == self.head)?;
        // A live retry can follow a failed directory sync after rename.
        if self.head.is_some() {
            sync_parent(&self.anchor)?;
        }
        self.resume(None)?;
        self.history()?;
        if self.active.recover_access()? {
            self.health.lock().unwrap().tail_repairs += 1;
        }
        if self.active.bytes() == SEGMENT_BYTES {
            self.rotate()?;
        }
        Ok(())
    }

    pub(super) fn access_validation(
        &mut self,
    ) -> io::Result<impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static> {
        self.history()?;
        self.active.access_validation()
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        if let Some(tip) = self.check_head()? {
            require(stamp(&self.archive, &File::open(&self.archive)?)? == tip.file)?;
        }
        require(!self.scrub.lock().unwrap().failed)?;
        self.active.verify()
    }

    pub(super) fn append(&mut self, line: &[u8]) -> io::Result<()> {
        if self.active.bytes() + line.len() as u64 > SEGMENT_BYTES {
            self.rotate()?;
        }
        if self.head.is_some() {
            self.verify()?;
        }
        self.active.append(line)
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.verify()?;
        let previous = self.check_head()?;
        let payload = self.active.access_validation()?()?;
        let bytes = frame(previous, &payload);
        self.publish(Head::Copy {
            previous,
            digest: *blake3::hash(&bytes).as_bytes(),
        })?;
        self.resume(Some(bytes))
    }

    fn resume(&mut self, prepared: Option<Vec<u8>>) -> io::Result<()> {
        if let Some(Head::Copy { previous, digest }) = self.head {
            let bytes = if let Some(bytes) = prepared {
                bytes
            } else {
                self.active.resume_seal()?;
                let bytes = frame(previous, &self.active.access_validation()?()?);
                require(*blake3::hash(&bytes).as_bytes() == digest)?;
                bytes
            };
            let mut file = match locked(&self.archive) {
                Err(e) if previous.is_none() && e.kind() == io::ErrorKind::NotFound => {
                    let file = create(&self.archive)?;
                    file.try_lock()?;
                    file
                }
                result => result?,
            };
            let current = stamp(&self.archive, &file)?;
            let start = previous.map_or(0, |t| t.file.len);
            require((start..=start + bytes.len() as u64).contains(&current.len))?;
            if let Some(old) = previous {
                latest(&mut file, old)?;
                self.validate_stamp(old, current, Check::Copy)?;
            }
            file.seek(SeekFrom::Start(start))?;
            let mut partial = vec![0; usize::try_from(current.len - start).unwrap()];
            file.read_exact(&mut partial)?;
            if !bytes.starts_with(&partial) {
                // The intent and the still-locked source agree. Replace
                // only a torn, uncommitted suffix, never a complete frame.
                require(partial.len() < bytes.len())?;
                require(stamp(&self.archive, &file)? == current)?;
                file.set_len(start)?;
                partial.clear();
            }
            file.write_all(&bytes[partial.len()..])?;
            file.sync_all()?;
            sync_parent(&self.archive)?;
            let tip = Tip {
                start,
                digest,
                file: stamp(&self.archive, &file)?,
            };
            latest(&mut file, tip)?;
            self.publish(Head::Clear(tip))?;
        }
        if let Some(Head::Clear(tip)) = self.head {
            let mut file = locked(&self.archive)?;
            let tip = self.validate_stamp(tip, stamp(&self.archive, &file)?, Check::Clear)?;
            let bytes = latest(&mut file, tip)?;
            self.active.clear_sealed(&bytes[HEADER..])?;
            self.publish(Head::Ready(tip))?;
        }
        Ok(())
    }
}
