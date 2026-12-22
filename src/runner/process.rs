//! Own the complete client process tree, including npm launchers and MCP servers.
//! An unresponsive adapter must not hold either pipe open after cancellation.
use std::io;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub(super) const TICK: Duration = Duration::from_millis(100);

pub(crate) struct Limit<'a> {
    deadline: Option<Instant>,
    cancelled: &'a dyn Fn() -> bool,
    next_poll: Instant,
    pub terminal: Option<Arc<OnceLock<Instant>>>,
}

impl<'a> Limit<'a> {
    pub fn new(timeout: Option<Duration>, cancelled: &'a dyn Fn() -> bool) -> Self {
        let now = Instant::now();
        Self {
            deadline: timeout.map(|d| now + d),
            cancelled,
            next_poll: now,
            terminal: timeout.map(|_| Arc::new(OnceLock::new())),
        }
    }

    pub fn stop(&mut self) -> Option<&'static str> {
        let now = Instant::now();
        if self.deadline.is_some_and(|end| now >= end) {
            return Some("client deadline exceeded");
        }
        if now >= self.next_poll {
            self.next_poll = now + Duration::from_millis(300);
            if (self.cancelled)() {
                return Some("dispatch cancelled or authority lost");
            }
        }
        None
    }
}

pub(crate) struct Process {
    pub child: Child,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(unix)]
    group: Option<libc::pid_t>,
}

impl Process {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Create suspended so the launcher cannot spawn a grandchild that
            // escapes the job before AssignProcessToJobObject runs.
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
        }
        #[cfg(windows)]
        let job = new_job()?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
            // Both handles are live. Attach before any thread runs, then resume.
            let ok = unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
            if ok == 0 {
                let error = io::Error::last_os_error();
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            if let Err(error) = resume_primary_thread(child.id()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        Ok(Self {
            #[cfg(unix)]
            group: Some(child.id() as libc::pid_t),
            #[cfg(windows)]
            job: Some(job),
            child,
        })
    }

    pub fn wait(&mut self, limit: &mut Limit<'_>) -> io::Result<Result<ExitStatus, &'static str>> {
        loop {
            if let Some(reason) = limit.stop() {
                self.terminate();
                return Ok(Err(reason));
            }
            if let Some(status) = self.child.try_wait()? {
                self.terminate();
                return Ok(Ok(status));
            }
            // Some Node launchers keep their MCP connection alive after a
            // terminal stream result. Drain the tail before forcing teardown.
            // The decoder still checks every frame for competing verdicts.
            if limit
                .terminal
                .as_ref()
                .and_then(|t| t.get())
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
            {
                self.terminate();
                return self.child.wait().map(Ok);
            }
            std::thread::sleep(TICK);
        }
    }

    pub fn terminate(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            // The child is leader of a fresh process group, never our group.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        // Bounded reap: a failed kill must not hang the runner forever.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() >= deadline => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(windows)]
fn new_job() -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    // A private, non-inheritable job. The sole handle closes even if the runner dies.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW returned a new valid handle owned by this scope.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: class, structure and length match, and both arguments outlive the call.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(job)
    }
}

/// Resume the primary thread of a CREATE_SUSPENDED child after it is bound to
/// the job. A freshly created suspended process has exactly one thread.
#[cfg(windows)]
fn resume_primary_thread(pid: u32) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    // SAFETY: the snapshot handle is owned here and closed on every path.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut thread_id = None;
    // SAFETY: entry is sized and the snapshot is valid for the iteration.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) };
    while more != FALSE {
        if entry.th32OwnerProcessID == pid {
            thread_id = Some(entry.th32ThreadID);
            break;
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) };
    }
    unsafe { CloseHandle(snapshot) };
    let tid = thread_id
        .ok_or_else(|| io::Error::other("suspended child has no primary thread"))?;
    // SAFETY: tid names a live thread of our own child; the handle is closed.
    let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, FALSE, tid) };
    if thread.is_null() {
        return Err(io::Error::last_os_error());
    }
    let previous = unsafe { ResumeThread(thread) };
    unsafe { CloseHandle(thread) };
    if previous == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_returns_even_when_a_background_child_holds_stdout() {
        let dir = tempfile::tempdir().unwrap();
        // The launcher exits immediately but leaves a long-lived child that
        // inherited stdout. wait must not hang on that pipe, and terminate must
        // reap the background child together with the launcher.
        #[cfg(unix)]
        let mut command = {
            let mut c = Command::new("sh");
            c.arg("-c").arg("sleep 60 & exit 0");
            c
        };
        #[cfg(windows)]
        let mut command = {
            let launcher = dir.path().join("bg.cmd");
            std::fs::write(
                &launcher,
                "@echo off\r\nstart \"\" /b ping -n 60 127.0.0.1 >nul\r\nexit /b 0\r\n",
            )
            .unwrap();
            super::super::command_for_binary(&launcher)
        };
        let _ = &dir;
        let mut process = Process::spawn(&mut command).unwrap();
        let start = Instant::now();
        let mut limit = Limit::new(Some(Duration::from_secs(10)), &|| false);
        let result = process.wait(&mut limit).unwrap();
        assert!(result.is_ok(), "wait should report the launcher exit: {result:?}");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "wait hung on inherited stdout"
        );
    }

    #[cfg(windows)]
    fn process_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, FALSE, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a query-only handle on an arbitrary pid, closed immediately.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe { CloseHandle(handle) };
        ok != FALSE && code == STILL_ACTIVE as u32
    }

    #[cfg(windows)]
    #[test]
    fn terminate_kills_grandchildren_spawned_by_the_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let script = dir.path().join("grandchild.py");
        std::fs::write(
            &script,
            format!(
                "import os, time\nwith open(r'{}', 'w') as f:\n    f.write(str(os.getpid()))\ntime.sleep(120)\n",
                pidfile.display()
            ),
        )
        .unwrap();
        let launcher = dir.path().join("launcher.cmd");
        // The launcher immediately spawns a grandchild, then stays alive itself.
        std::fs::write(
            &launcher,
            format!(
                "@echo off\r\nstart \"\" /b python \"{}\"\r\nping -n 120 127.0.0.1 >nul\r\n",
                script.display()
            ),
        )
        .unwrap();
        let mut command = super::super::command_for_binary(&launcher);
        let mut process = Process::spawn(&mut command).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        // #115: the pidfile is created empty before the pid is written; poll
        // for a nonempty valid pid instead of racing the first write.
        let pid: u32 = loop {
            assert!(Instant::now() < deadline, "grandchild never started");
            if let Ok(text) = std::fs::read_to_string(&pidfile)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break pid;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(process_alive(pid), "grandchild should run before terminate");
        process.terminate();
        // CREATE_SUSPENDED + job assignment guarantees the grandchild is in the
        // job, so kill-on-job-close reaps it together with the launcher.
        let deadline = Instant::now() + Duration::from_secs(10);
        while process_alive(pid) {
            assert!(Instant::now() < deadline, "grandchild {pid} survived terminate");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
