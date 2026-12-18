//! Keep the create-new marker for existing writers. An OS lock on a stable
//! file distinguishes a slow writer from a dead one without trusting a PID.
use super::{Result, StoreError, io_op, now};
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GUARD: &str = "tasks.json.guard.lock";
const MARKER: &str = "tasks.json.lock";
const PREFIX: &str = "taskcraft-v2 ";
const WAIT: Duration = Duration::from_secs(5);
const STALE: Duration = Duration::from_secs(10);

pub(super) struct ProjectLock {
    marker: PathBuf,
    // Hold this handle through Drop. Never unlink the guard: a waiting
    // process may already have the file open.
    _guard: Option<File>,
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.marker);
    }
}

fn pause(dir: &Path, deadline: Instant) -> Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(StoreError::Busy(dir.display().to_string()));
    }
    std::thread::sleep(left.min(Duration::from_millis(20)));
    Ok(())
}

fn guard(dir: &Path, deadline: Instant) -> Result<Option<File>> {
    let path = dir.join(GUARD);
    let mut opts = File::options();
    opts.read(true).write(true);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(io_op("lock guard", &path, ErrorKind::InvalidData.into())),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Several processes may open this new project at once.
            opts.create(true).truncate(false);
        }
        Err(e) => return Err(io_op("lock guard", &path, e)),
    }
    let file = opts.open(&path).map_err(|e| io_op("lock open", &path, e))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => pause(dir, deadline)?,
            // Keep the previous create-new protocol on filesystems without
            // locking. A permission or I/O error never authorizes a fallback.
            Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Unsupported => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(io_op("lock guard", &path, e)),
        }
    }
}

fn reclaimable(marker: &Path, guarded: bool) -> bool {
    let Ok(meta) = fs::symlink_metadata(marker) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let mut head = [0; PREFIX.len()];
    if File::open(marker)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && head == PREFIX.as_bytes()
    {
        // A v2 writer creates the marker only after acquiring the guard.
        // Having that same guard now proves that writer is gone.
        return guarded;
    }
    meta.modified()
        .is_ok_and(|m| m.elapsed().is_ok_and(|age| age > STALE))
}

pub(super) fn acquire_lock(dir: &Path) -> Result<ProjectLock> {
    acquire_until(dir, Instant::now() + WAIT)
}

fn acquire_until(dir: &Path, deadline: Instant) -> Result<ProjectLock> {
    let guard = guard(dir, deadline)?;
    let marker = dir.join(MARKER);
    loop {
        match File::options().write(true).create_new(true).open(&marker) {
            Ok(mut file) => {
                let prefix = if guard.is_some() { PREFIX } else { "" };
                let lock = ProjectLock {
                    marker,
                    _guard: guard,
                };
                let line = format!("{prefix}pid={} time={}\n", std::process::id(), now());
                file.write_all(line.as_bytes())
                    .map_err(|e| io_op("lock write", &lock.marker, e))?;
                return Ok(lock);
            }
            // Windows may return permission denied until the previous file's
            // last scanner handle closes. Failed removals obey the deadline.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::AlreadyExists | ErrorKind::PermissionDenied
                ) =>
            {
                if Instant::now() < deadline
                    && reclaimable(&marker, guard.is_some())
                    && fs::remove_file(&marker).is_ok()
                {
                    continue;
                }
                pause(dir, deadline)?;
            }
            Err(e) => return Err(io_op("lock create", &marker, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::SystemTime;

    fn set_time(path: &Path, time: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    #[test]
    fn kernel_lock_outlives_old_mtime_but_not_writer_death() {
        const CHILD: &str = "TASKCRAFT_TEST_PROJECT_LOCK_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let _lock = acquire_lock(Path::new(".")).unwrap();
            fs::write("ready", []).unwrap();
            // The parent closes stdin on failure. Do not leave a sleeper.
            let _ = std::io::stdin().read(&mut [0]);
            return;
        }

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let marker = dir.join(MARKER);
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "store::lock::tests::kernel_lock_outlives_old_mtime_but_not_writer_death",
            ])
            .current_dir(dir)
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + WAIT;
        while !dir.join("ready").exists() {
            assert!(holder.try_wait().unwrap().is_none() && Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let first = fs::read(&marker).unwrap();
        assert!(first.starts_with(PREFIX.as_bytes()));
        set_time(&marker, SystemTime::now() - STALE * 3);
        assert!(matches!(
            acquire_until(dir, Instant::now() + Duration::from_millis(80)),
            Err(StoreError::Busy(_))
        ));
        assert_eq!(fs::read(&marker).unwrap(), first);
        set_time(&marker, SystemTime::now());
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert!(!reclaimable(&marker, false));
        let next = acquire_until(dir, Instant::now() + Duration::from_secs(1)).unwrap();
        assert_ne!(fs::read(&marker).unwrap(), first);
        drop(next);
        assert!(!marker.exists());
        assert_eq!(fs::metadata(dir.join(GUARD)).unwrap().len(), 0);
    }

    #[test]
    fn unidentified_locks_keep_the_legacy_timeout_and_failed_cleanup_is_bounded() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let marker = dir.join(MARKER);
        for old in ["pid=123 time=now", "", "taskcraft-v"] {
            fs::write(&marker, old).unwrap();
            assert!(!reclaimable(&marker, true));
            set_time(&marker, SystemTime::now() - STALE * 3);
            assert!(reclaimable(&marker, false));
            drop(acquire_lock(dir).unwrap());
            assert!(!marker.exists());
        }
        fs::create_dir(&marker).unwrap();
        assert!(matches!(
            acquire_until(dir, Instant::now() + Duration::from_millis(60)),
            Err(StoreError::Busy(_))
        ));
        assert!(marker.is_dir());
        fs::remove_dir(&marker).unwrap();
        drop(acquire_lock(dir).unwrap());
    }
}
