//! A private, short-lived delivery slot. The child only receives the adapter
//! path. A second hard link pins its original file across a parent crash.
use super::*;
use std::fs::{File, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};

// The lock file starts with the 64-byte binding, then a spawn acknowledgement
// and an optional cleaned stream report. Raw tool output never goes to disk.
const HEADER: u64 = 65;

fn private_file(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.create_new(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn regular(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    File::open(path)
}

pub(super) fn remove_slot(dir: &Path) {
    // No recursive removal, including when an adapter has left extra files.
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    for file in ["report.json", "pinned", "owner"] {
        let _ = fs::remove_file(dir.join(file));
    }
    let _ = fs::remove_dir(dir);
}

pub(crate) struct Journal {
    dir: PathBuf,
    owner: File,
    adapter: File,
    pub(crate) call: PendingCall,
    keep: bool,
    has_tail: bool,
}

impl Journal {
    pub(crate) fn create(
        store: &Store,
        project: &str,
        id: u64,
        worker: &Worker,
        event_id: String,
        model: &str,
    ) -> Result<Self> {
        let call = PendingCall {
            event_id,
            model: if valid_model(model) {
                model.to_owned()
            } else {
                String::new()
            },
            nonce: uuid::Uuid::new_v4().to_string(),
        };
        let key = call.key(id, worker);
        let parent = store.local_dir(project)?.join("inflight");
        let dir = parent.join(&key);
        let unavailable = |_| conflict("cannot prepare local stream recovery storage");
        fs::create_dir_all(parent).map_err(unavailable)?;
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder.create(&dir).map_err(unavailable)?;
        let create = || -> io::Result<_> {
            let mut owner = private_file(&dir.join("owner"))?;
            owner.try_lock()?;
            owner.write_all(key.as_bytes())?;
            owner.sync_data()?;
            let adapter = private_file(&dir.join("pinned"))?;
            fs::hard_link(dir.join("pinned"), dir.join("report.json"))?;
            Ok((owner, adapter))
        };
        let (owner, adapter) = create().map_err(|_| {
            remove_slot(&dir);
            conflict("local stream recovery needs file locks and hard links")
        })?;
        Ok(Self {
            dir,
            owner,
            adapter,
            call,
            keep: false,
            has_tail: false,
        })
    }

    pub(crate) fn adapter_path(&self) -> PathBuf {
        self.dir.join("report.json")
    }

    pub(crate) fn adapter(&self) -> &File {
        &self.adapter
    }

    // Leave the slot for recovery on an ambiguous store write. Clean it up
    // only after the project has durably stopped referring to this call.
    pub(crate) fn admitted(&mut self) {
        self.keep = true;
    }

    pub(crate) fn committed(&mut self) {
        self.keep = false;
    }

    pub(crate) fn started(&mut self) -> io::Result<()> {
        self.owner.write_all(b"+")?;
        self.owner.sync_data()
    }

    pub(crate) fn snapshot(&mut self, evidence: Evidence<'_>) -> io::Result<()> {
        if !self.has_tail && matches!(evidence, Evidence::Adapter) {
            return Ok(());
        }
        self.owner.seek(SeekFrom::Start(HEADER))?;
        // A partial write must not expose an older, now invalid, answer.
        self.owner.write_all(b"!")?;
        self.owner.set_len(HEADER + 1)?;
        self.has_tail = true;
        match evidence {
            Evidence::Report(report) if report.recoverable() => {
                serde_json::to_writer(&mut self.owner, report)?;
                self.owner.seek(SeekFrom::Start(HEADER))?;
                self.owner.write_all(b"=")?;
            }
            Evidence::Adapter => {
                self.owner.set_len(HEADER)?;
                self.has_tail = false;
            }
            _ => {}
        }
        self.owner.sync_data()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if !self.keep {
            remove_slot(&self.dir);
        }
    }
}

pub(crate) enum Evidence<'a> {
    Adapter,
    Report(&'a RunReport),
    Reject,
}

pub(super) enum Probe {
    Busy,
    // The file was locked successfully, but its identity is no longer
    // verifiable. Never read a report or remove files in this case.
    Damaged,
    Closed {
        started: bool,
        draft: Option<(ReportSource, RunReport)>,
    },
}

/// Called only under the project lock. The writer has the OS lock from
/// before admission to after delivery, including the interval after usage.
pub(super) fn inspect(dir: &Path, key: &str) -> io::Result<Probe> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut file = regular(&dir.join("owner"))?;
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => return Ok(Probe::Busy),
        Err(TryLockError::Error(e)) => return Err(e),
        Ok(()) => {}
    }
    let mut binding = [0; 64];
    if let Err(e) = file.read_exact(&mut binding) {
        return match e.kind() {
            io::ErrorKind::UnexpectedEof => Ok(Probe::Damaged),
            _ => Err(e),
        };
    }
    if binding != key.as_bytes() {
        return Ok(Probe::Damaged);
    }
    let mut marker = [0];
    let started = file.read(&mut marker)? == 1;
    if started && marker != *b"+" {
        return Ok(Probe::Damaged);
    }
    let draft = if !started {
        None
    } else if file.read(&mut marker)? == 0 {
        // Never reopen the path the child was given. It may now refer to
        // another file, or even be a symlink.
        regular(&dir.join("pinned"))
            .ok()
            .and_then(|f| RunReport::read_saved(f).ok())
            .map(|r| (ReportSource::RecoveredAdapter, r))
    } else if marker == *b"=" {
        RunReport::read_saved(file)
            .ok()
            .map(|r| (ReportSource::RecoveredStream, r))
    } else {
        None
    };
    Ok(Probe::Closed { started, draft })
}
