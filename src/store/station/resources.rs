//! Host counters. A missing measurement is different from zero available bytes.
use serde::Serialize;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Default, Serialize, Clone, Copy)]
pub(super) struct Resources {
    pub cpu_percent: Option<u64>,
    pub ram_mib: Option<u64>,
    pub commit_mib: Option<u64>,
    pub work_mib: Option<u64>,
    pub temp_mib: Option<u64>,
    pub system_mib: Option<u64>,
}

#[cfg(windows)]
fn cpu() -> Option<(u64, u64)> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: all three pointers refer to writable, distinct FILETIME values.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let ticks = |v: FILETIME| ((v.dwHighDateTime as u64) << 32) | v.dwLowDateTime as u64;
    Some((ticks(idle), ticks(kernel).saturating_add(ticks(user))))
}

#[cfg(windows)]
fn memory() -> (Option<u64>, Option<u64>) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the initialized size matches the writable structure.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return (None, None);
    }
    (Some(m.ullAvailPhys >> 20), Some(m.ullAvailPageFile >> 20))
}

#[cfg(windows)]
fn disk(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    // SAFETY: wide is NUL terminated, bytes is writable, other results are optional.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(bytes >> 20)
}

#[cfg(target_os = "linux")]
fn cpu() -> Option<(u64, u64)> {
    let source = std::fs::read_to_string("/proc/stat").ok()?;
    let fields = source
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .take(8)
        .map(|s| s.parse::<u64>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some((fields.get(3)? + fields.get(4)?, fields.iter().sum()))
}

#[cfg(target_os = "linux")]
fn memory() -> (Option<u64>, Option<u64>) {
    let source = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let value = |key| -> Option<u64> {
        let line = source.lines().find(|line| line.starts_with(key))?;
        Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? >> 10)
    };
    // Committed_AS is not a hard limit on an overcommitting host.
    let commit = if std::fs::read_to_string("/proc/sys/vm/overcommit_memory")
        .is_ok_and(|s| s.trim() == "2")
    {
        value("CommitLimit:")
            .zip(value("Committed_AS:"))
            .map(|(a, b)| a.saturating_sub(b))
    } else {
        None
    };
    (value("MemAvailable:"), commit)
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn cpu() -> Option<(u64, u64)> {
    None
}
#[cfg(all(not(windows), not(target_os = "linux")))]
fn memory() -> (Option<u64>, Option<u64>) {
    (None, None)
}

#[cfg(unix)]
fn disk(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is a valid C string. Only read the structure after success.
    if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned success.
    let info = unsafe { info.assume_init() };
    Some(((info.f_bavail as u128 * info.f_frsize as u128) >> 20) as u64)
}

fn load() -> Option<u64> {
    // Reuse a recent sample across requests in the board process. The first
    // launch needs a short baseline. No project or station locks held here.
    use std::sync::Mutex;
    struct Sample {
        at: Instant,
        ticks: (u64, u64),
        pct: Option<u64>,
    }
    static LAST: Mutex<Option<Sample>> = Mutex::new(None);
    let mut cache = LAST.lock().ok()?;
    let (idle, total) = match cache.as_ref() {
        Some(s) if s.at.elapsed() < Duration::from_millis(150) => return s.pct,
        Some(s) if s.at.elapsed() < Duration::from_secs(8) => s.ticks,
        _ => {
            let previous = cpu()?;
            std::thread::sleep(Duration::from_millis(80));
            previous
        }
    };
    let ticks = cpu()?;
    let elapsed = ticks.1.checked_sub(total)?;
    let busy = elapsed.saturating_sub(ticks.0.checked_sub(idle)?);
    let pct = busy.saturating_mul(100).checked_div(elapsed);
    *cache = Some(Sample {
        at: Instant::now(),
        ticks,
        pct,
    });
    pct
}

pub(super) fn read(workdir: &Path) -> Resources {
    let (ram_mib, commit_mib) = memory();
    #[cfg(windows)]
    let system_mib = std::env::var_os("SystemRoot").and_then(|p| disk(Path::new(&p)));
    #[cfg(not(windows))]
    let system_mib = disk(Path::new("/"));
    Resources {
        cpu_percent: load(),
        ram_mib,
        commit_mib,
        work_mib: disk(workdir),
        temp_mib: disk(&std::env::temp_dir()),
        system_mib,
    }
}
